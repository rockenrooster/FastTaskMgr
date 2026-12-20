//! Things done to processes: ending them, priority and affinity.

use std::collections::{HashMap, HashSet, VecDeque};

use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, FILETIME};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetExitCodeProcess, GetProcessAffinityMask, GetProcessTimes, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS,
    NORMAL_PRIORITY_CLASS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_TERMINATE, REALTIME_PRIORITY_CLASS, SetPriorityClass,
    SetProcessAffinityMask, TerminateProcess,
};

use super::sampler::ProcRow;
use super::snapshot::Snapshot;
use crate::win::shell::shell_execute;
use crate::win::{Handle, eq_ignore_case, open_process};
use crate::{Error, Result};

/// Ending one of these takes the session or the system down, so the UI always confirms.
pub const CRITICAL_PROCESS_NAMES: [&str; 9] = ["System", "Idle", "Registry", "smss", "csrss", "wininit", "winlogon", "services", "lsass"];

pub const PRIORITY_NAMES: [&str; 6] = ["Idle", "Below normal", "Normal", "Above normal", "High", "Realtime"];

pub fn is_critical(name: &str) -> bool {
    CRITICAL_PROCESS_NAMES.iter().any(|critical| eq_ignore_case(critical, name))
}

pub fn end_process(row: &ProcRow) -> bool {
    terminate(row.pid, row.create_time)
}

/// Opens a process only if it is still the one that was sampled. PIDs are recycled quickly,
/// so a row can name an unrelated process by the time the user acts on it. A process that is
/// gone fails with ERROR_INVALID_PARAMETER, whether or not its PID has a new owner.
fn open_sampled(access: u32, pid: u32, expected_create_time: i64) -> Result<Handle> {
    let gone = || Error { code: ERROR_INVALID_PARAMETER, message: "The process has ended.".into() };
    let process = open_process(access | PROCESS_QUERY_LIMITED_INFORMATION, pid);
    if !process.is_valid() {
        let error = Error::last();
        return Err(if error.code == ERROR_INVALID_PARAMETER { gone() } else { error });
    }

    let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [creation, exit, kernel, user] = &mut times;
    if expected_create_time != 0 && unsafe { GetProcessTimes(process.raw(), creation, exit, kernel, user) } != 0 {
        let create_time = ((creation.dwHighDateTime as i64) << 32) | creation.dwLowDateTime as i64;
        if create_time != expected_create_time {
            return Err(gone());
        }
    }
    Ok(process)
}

/// Ends the process only if it is still the one that was sampled. A target that has already
/// exited counts as ended.
pub fn terminate(pid: u32, expected_create_time: i64) -> bool {
    end_and_hold(pid, expected_create_time).0
}

/// As [`terminate`]; also returns the open process, if it was still there.
fn end_and_hold(pid: u32, expected_create_time: i64) -> (bool, Option<Handle>) {
    if pid == 0 {
        return (false, None);
    }
    match open_sampled(PROCESS_TERMINATE, pid, expected_create_time) {
        Ok(process) => (end_open_process(&process), Some(process)),
        Err(error) => (error.code == ERROR_INVALID_PARAMETER, None),
    }
}

fn end_open_process(process: &Handle) -> bool {
    if unsafe { TerminateProcess(process.raw(), 1) } != 0 {
        return true;
    }

    // A process that has exited but is still referenced (a handle held by its parent, say)
    // can be opened yet not terminated. It is gone as far as the user is concerned.
    const STILL_ACTIVE: u32 = 259;
    let mut exit_code = STILL_ACTIVE;
    unsafe { GetExitCodeProcess(process.raw(), &mut exit_code) != 0 && exit_code != STILL_ACTIVE }
}

/// Terminates the process and every live descendant. Returns the PIDs that could not be ended.
///
/// `all_rows` is as old as the question the user answered, and processes go on starting others
/// until they end. So once everything listed has ended, look again until nothing new turns up.
pub fn end_process_tree(target: &ProcRow, all_rows: &[ProcRow]) -> Vec<u32> {
    let mut children_by_parent: HashMap<u32, Vec<&ProcRow>> = HashMap::new();
    for row in all_rows {
        if row.pid != 0 && row.parent_pid != row.pid {
            children_by_parent.entry(row.parent_pid).or_default().push(row);
        }
    }

    let mut failed = Vec::new();
    // Never this app itself (started from the tree, say): it would be gone half way through.
    let own_pid = std::process::id();
    let mut visited = HashSet::new();
    // The ended processes, kept open: that reserves their PIDs, so a process that names one of
    // them as its parent was started by it and not by a later owner of the PID.
    let mut ended: HashMap<u32, (i64, Handle)> = HashMap::new();
    let mut end = |pid: u32, create_time: i64, ended: &mut HashMap<u32, (i64, Handle)>| {
        let (done, process) = end_and_hold(pid, create_time);
        if let Some(process) = process {
            ended.insert(pid, (create_time, process));
        }
        if !done {
            failed.push(pid);
        }
    };
    let mut pending = VecDeque::from([target]);
    while let Some(process) = pending.pop_front() {
        if process.pid == 0 || process.pid == own_pid || !visited.insert((process.pid, process.create_time)) {
            continue;
        }

        for child in children_by_parent.get(&process.pid).into_iter().flatten() {
            // Parent PIDs are never cleared when a parent exits, so a "child" created before
            // this process belongs to an earlier owner of the recycled PID.
            if child.create_time >= process.create_time {
                pending.push_back(child);
            }
        }

        end(process.pid, process.create_time, &mut ended);
    }

    let mut snapshot = Snapshot::new();
    for _ in 0..8 {
        if !snapshot.read() {
            break;
        }
        let started: Vec<(u32, i64)> = snapshot
            .processes()
            .filter(|process| ended.get(&process.parent_pid).is_some_and(|(parent_created, _)| process.create_time >= *parent_created))
            .map(|process| (process.pid, process.create_time))
            .filter(|process| process.0 != 0 && process.0 != own_pid && visited.insert(*process))
            .collect();
        if started.is_empty() {
            break;
        }
        for (pid, create_time) in started {
            end(pid, create_time, &mut ended);
        }
    }

    failed
}

/// Ends every Explorer process and starts a fresh one.
pub fn restart_explorer(all_rows: &[ProcRow]) -> Result<()> {
    for row in all_rows.iter().filter(|row| eq_ignore_case(row.name(), "explorer")) {
        let _ = terminate(row.pid, row.create_time);
    }
    shell_execute("explorer.exe", None, None)
}

pub fn priority_class(name: &str) -> u32 {
    match name {
        "Idle" => IDLE_PRIORITY_CLASS,
        "Below normal" => BELOW_NORMAL_PRIORITY_CLASS,
        "Above normal" => ABOVE_NORMAL_PRIORITY_CLASS,
        "High" => HIGH_PRIORITY_CLASS,
        "Realtime" => REALTIME_PRIORITY_CLASS,
        _ => NORMAL_PRIORITY_CLASS,
    }
}

pub fn set_priority(pid: u32, create_time: i64, priority_class: u32) -> Result<()> {
    let process = open_sampled(PROCESS_SET_INFORMATION, pid, create_time)?;
    if unsafe { SetPriorityClass(process.raw(), priority_class) } == 0 {
        return Err(Error::last());
    }
    Ok(())
}

/// The process's affinity mask and the system's, or `None` when access is denied.
pub fn query_affinity_masks(pid: u32) -> Option<(u64, u64)> {
    let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid);
    let mut process_mask = 0usize;
    let mut system_mask = 0usize;
    (process.is_valid() && unsafe { GetProcessAffinityMask(process.raw(), &mut process_mask, &mut system_mask) } != 0)
        .then_some((process_mask as u64, system_mask as u64))
}

pub fn set_affinity(pid: u32, create_time: i64, mask: u64) -> Result<()> {
    let process = open_sampled(PROCESS_SET_INFORMATION, pid, create_time)?;
    if unsafe { SetProcessAffinityMask(process.raw(), mask as usize) } == 0 {
        return Err(Error::last());
    }
    Ok(())
}

/// Changes the affinity mask from `expected` to `mask`. Returns false, and changes nothing, when
/// the process has another mask by now: somebody else has set it.
pub fn swap_affinity(pid: u32, create_time: i64, expected: u64, mask: u64) -> Result<bool> {
    let process = open_sampled(PROCESS_SET_INFORMATION, pid, create_time)?;
    let (mut current, mut system) = (0usize, 0usize);
    if unsafe { GetProcessAffinityMask(process.raw(), &mut current, &mut system) } == 0 {
        return Err(Error::last());
    }
    if current as u64 != expected {
        return Ok(false);
    }
    if unsafe { SetProcessAffinityMask(process.raw(), mask as usize) } == 0 {
        return Err(Error::last());
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc::{ProcessSampler, SampleOptions};
    use std::process::{Command, Stdio};

    fn sample() -> Vec<ProcRow> {
        let mut sampler = ProcessSampler::new();
        let mut rows = Vec::new();
        sampler.sample(SampleOptions::default(), &mut rows);
        rows
    }

    fn sample_until(expected: &str, reached: impl Fn(&[ProcRow]) -> bool) -> Vec<ProcRow> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let rows = sample();
            if reached(&rows) {
                return rows;
            }
            assert!(std::time::Instant::now() < deadline, "{expected}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// The command prompts this one started. The parent's PID alone does not tell: a process
    /// whose parent has ended goes on naming a PID that this one may have got since.
    fn cmds_started_by(parent: u32, rows: &[ProcRow]) -> Vec<(u32, i64)> {
        let created = rows.iter().find(|row| row.pid == parent).expect("parent listed").create_time;
        rows.iter().filter(|row| row.parent_pid == parent && row.create_time >= created && row.name().eq_ignore_ascii_case("cmd")).map(|row| (row.pid, row.create_time)).collect()
    }

    #[test]
    fn critical_names_ignore_case() {
        assert!(is_critical("LSASS"));
        assert!(is_critical("csrss"));
        assert!(!is_critical("notepad"));
    }

    #[test]
    fn terminate_refuses_a_recycled_pid_and_ends_the_real_one() {
        let mut child = Command::new("cmd.exe").args(["/c", "pause"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().expect("spawn");
        let rows = sample();
        let row = rows.iter().find(|row| row.pid == child.id()).expect("child listed");

        // A stale create time means "that process is gone": report success, leave this one alone.
        assert!(terminate(row.pid, row.create_time - 1));
        assert!(child.try_wait().expect("wait").is_none(), "child must still be running");

        assert!(end_process(row));
        assert!(child.wait().is_ok());
        // Ending a process that no longer exists counts as ended.
        assert!(terminate(row.pid, row.create_time));
    }

    #[test]
    fn end_process_tree_ends_descendants() {
        // cmd starts a second cmd that waits on stdin; ending the tree must end both.
        let mut parent = Command::new("cmd.exe").args(["/c", "cmd.exe /c pause"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().expect("spawn");
        let rows = sample_until("the second cmd should have started", |rows| !cmds_started_by(parent.id(), rows).is_empty());
        let row = rows.iter().find(|row| row.pid == parent.id()).expect("parent listed");
        let started = cmds_started_by(row.pid, &rows);

        assert!(end_process_tree(row, &rows).is_empty());
        assert!(parent.wait().is_ok());
        sample_until("the second cmd should have ended", |rows| !rows.iter().any(|row| started.contains(&(row.pid, row.create_time))));
    }

    #[test]
    fn end_process_tree_ends_children_started_since_the_rows_were_read() {
        use std::io::Write;
        // The first cmd starts the second one only after a line arrives on its stdin.
        let mut parent = Command::new("cmd.exe").args(["/c", "set /p line= & cmd.exe /c pause"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().expect("spawn");
        let rows = sample();
        let row = rows.iter().find(|row| row.pid == parent.id()).expect("parent listed");
        assert!(cmds_started_by(row.pid, &rows).is_empty());

        parent.stdin.as_mut().expect("stdin").write_all(b"go\r\n").expect("write");
        let started = cmds_started_by(row.pid, &sample_until("the second cmd should have started", |rows| !cmds_started_by(row.pid, rows).is_empty()));

        // As in the app: the question was asked about the old rows.
        assert!(end_process_tree(row, &rows).is_empty());
        assert!(parent.wait().is_ok());
        sample_until("the second cmd should have ended", |rows| !rows.iter().any(|row| started.contains(&(row.pid, row.create_time))));
    }

    #[test]
    fn affinity_and_priority_round_trip_on_a_child() {
        let mut child = Command::new("cmd.exe").args(["/c", "pause"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().expect("spawn");
        let created = sample().iter().find(|row| row.pid == child.id()).expect("child listed").create_time;
        let (process_mask, system_mask) = query_affinity_masks(child.id()).expect("masks");
        assert!(process_mask != 0 && system_mask != 0);
        let one_cpu = 1u64 << system_mask.trailing_zeros();
        set_affinity(child.id(), created, one_cpu).expect("set affinity");
        assert_eq!(query_affinity_masks(child.id()).map(|masks| masks.0), Some(one_cpu));
        set_priority(child.id(), created, priority_class("Below normal")).expect("set priority");
        assert!(set_affinity(child.id(), created, 0).is_err());
        // A row of an earlier owner of the PID changes nothing.
        assert!(set_affinity(child.id(), created - 1, system_mask).is_err());
        assert!(set_priority(child.id(), created - 1, priority_class("Normal")).is_err());
        assert!(swap_affinity(child.id(), created - 1, one_cpu, system_mask).is_err());
        assert_eq!(query_affinity_masks(child.id()).map(|masks| masks.0), Some(one_cpu));
        // A mask somebody else has set since stays.
        assert_eq!(swap_affinity(child.id(), created, system_mask, one_cpu), Ok(one_cpu == system_mask));
        assert_eq!(query_affinity_masks(child.id()).map(|masks| masks.0), Some(one_cpu));
        assert_eq!(swap_affinity(child.id(), created, one_cpu, system_mask), Ok(true));
        assert_eq!(query_affinity_masks(child.id()).map(|masks| masks.0), Some(system_mask));
        let _ = child.kill();
        let _ = child.wait();
    }
}
