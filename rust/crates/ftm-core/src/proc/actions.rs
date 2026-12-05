//! Things done to processes: ending them, priority and affinity.

use std::collections::{HashMap, HashSet, VecDeque};

use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, FILETIME};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetExitCodeProcess, GetProcessAffinityMask, GetProcessTimes, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS,
    NORMAL_PRIORITY_CLASS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_TERMINATE, REALTIME_PRIORITY_CLASS, SetPriorityClass,
    SetProcessAffinityMask, TerminateProcess,
};

use super::sampler::ProcRow;
use crate::win::shell::shell_execute;
use crate::win::{eq_ignore_case, last_error, open_process};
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

/// Ends the process only if it is still the one that was sampled. PIDs are recycled
/// quickly, so a row that is a second old can name an unrelated process. A target that has
/// already exited counts as ended.
pub fn terminate(pid: u32, expected_create_time: i64) -> bool {
    if pid == 0 {
        return false;
    }

    let process = open_process(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, pid);
    if !process.is_valid() {
        return last_error() == ERROR_INVALID_PARAMETER; // no such process any more
    }

    if expected_create_time != 0 {
        let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
        let [creation, exit, kernel, user] = &mut times;
        if unsafe { GetProcessTimes(process.raw(), creation, exit, kernel, user) } != 0 {
            let create_time = ((creation.dwHighDateTime as i64) << 32) | creation.dwLowDateTime as i64;
            if create_time != expected_create_time {
                return true; // the sampled process is gone and its PID now belongs to another one
            }
        }
    }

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
pub fn end_process_tree(target: &ProcRow, all_rows: &[ProcRow]) -> Vec<u32> {
    let mut children_by_parent: HashMap<u32, Vec<&ProcRow>> = HashMap::new();
    for row in all_rows {
        if row.pid != 0 && row.parent_pid != row.pid {
            children_by_parent.entry(row.parent_pid).or_default().push(row);
        }
    }

    let mut failed = Vec::new();
    let mut visited = HashSet::new();
    let mut pending = VecDeque::from([target]);
    while let Some(process) = pending.pop_front() {
        if process.pid == 0 || !visited.insert(process.pid) {
            continue;
        }

        for child in children_by_parent.get(&process.pid).into_iter().flatten() {
            // Parent PIDs are never cleared when a parent exits, so a "child" created before
            // this process belongs to an earlier owner of the recycled PID.
            if child.create_time >= process.create_time {
                pending.push_back(child);
            }
        }

        if !terminate(process.pid, process.create_time) {
            failed.push(process.pid);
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

pub fn set_priority(pid: u32, priority_class: u32) -> Result<()> {
    let process = open_process(PROCESS_SET_INFORMATION, pid);
    if !process.is_valid() || unsafe { SetPriorityClass(process.raw(), priority_class) } == 0 {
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

pub fn set_affinity(pid: u32, mask: u64) -> Result<()> {
    let process = open_process(PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION, pid);
    if !process.is_valid() || unsafe { SetProcessAffinityMask(process.raw(), mask as usize) } == 0 {
        return Err(Error::last());
    }
    Ok(())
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
        std::thread::sleep(std::time::Duration::from_millis(300));
        let rows = sample();
        let row = rows.iter().find(|row| row.pid == parent.id()).expect("parent listed");
        let children: Vec<u32> = rows.iter().filter(|candidate| candidate.parent_pid == row.pid).map(|candidate| candidate.pid).collect();
        assert!(!children.is_empty(), "the nested cmd should be running");

        assert!(end_process_tree(row, &rows).is_empty());
        assert!(parent.wait().is_ok());
        std::thread::sleep(std::time::Duration::from_millis(200));
        let after = sample();
        assert!(children.iter().all(|pid| !after.iter().any(|candidate| candidate.pid == *pid && candidate.parent_pid == row.pid)));
    }

    #[test]
    fn affinity_and_priority_round_trip_on_a_child() {
        let mut child = Command::new("cmd.exe").args(["/c", "pause"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().expect("spawn");
        let (process_mask, system_mask) = query_affinity_masks(child.id()).expect("masks");
        assert!(process_mask != 0 && system_mask != 0);
        let one_cpu = 1u64 << system_mask.trailing_zeros();
        set_affinity(child.id(), one_cpu).expect("set affinity");
        assert_eq!(query_affinity_masks(child.id()).map(|masks| masks.0), Some(one_cpu));
        set_priority(child.id(), priority_class("Below normal")).expect("set priority");
        assert!(set_affinity(child.id(), 0).is_err());
        let _ = child.kill();
        let _ = child.wait();
    }
}
