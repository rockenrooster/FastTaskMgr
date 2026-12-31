//! Limits programs by their affinity mask, and finds them again by it.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use super::rules::{Rules, is_refused};
use super::topology::Halves;
use super::tree::Tree;
use super::usage::{Meter, Usage};
use crate::proc::actions::{query_affinity_masks, swap_affinity};
use crate::proc::{image_path, own_session_id};
use crate::proc::snapshot::{RawProcess, Snapshot};
use crate::settings::Program;
use crate::win::from_wide;
use crate::win::privilege::ServiceAccess;

/// Processes go on starting others while their masks are changed, so look again until nothing
/// new turns up, but not forever.
const ROUNDS: u32 = 8;

/// Windows gives a new process its mask some time before it shows up in any list, on a busy PC a
/// long time. So after a switch look again, until this many looks in a row have found nothing.
const LOOKS: u32 = 2;
/// Between two such looks when there is no next pass to wait for.
const PAUSE: Duration = Duration::from_millis(40);

/// A process, told apart from later owners of its PID by when it was created.
pub(super) type Id = (u32, i64);

pub struct Engine {
    halves: Halves,
    rules: Rules,
    /// The marker mask limited programs have now.
    current: u64,
    snapshot: Snapshot,
    /// What earlier passes have looked at.
    seen: HashSet<Id>,
    /// Programs that refused their last change, usually because they run as administrator.
    denied: HashSet<Id>,
    /// Looks still to come for processes that were just being created during the last switch.
    looks: u32,
    session: u32,
    meter: Meter,
}

impl Engine {
    pub fn new(halves: Halves) -> Engine {
        let own_pid = std::process::id();
        // Started by a limited program, this app would pass the limit on to what it starts.
        if let Some(mask) = read_mask(own_pid).filter(|mask| halves.is_marker(*mask)) {
            let _ = swap_affinity(own_pid, 0, mask, halves.all);
        }
        Engine {
            halves,
            rules: Rules::default(),
            current: halves.background,
            snapshot: Snapshot::new(),
            seen: HashSet::new(),
            denied: HashSet::new(),
            looks: 0,
            session: own_session_id(),
            meter: Meter::default(),
        }
    }

    /// Processor time by program while somebody was at the PC. Set it to go on from earlier figures.
    pub fn usage(&self) -> &Usage {
        &self.meter.usage
    }

    pub fn set_usage(&mut self, usage: Usage) {
        self.meter.usage = usage;
    }

    /// Takes a new list of programs; the next pass limits them. Which rule a program was limited
    /// by is not recorded, so when one is gone everything gets all cores back first.
    pub fn set_programs(&mut self, programs: &[Program]) {
        let rules = Rules::new(programs);
        if rules == self.rules {
            return;
        }
        if !self.rules.all_in(&rules) {
            self.release();
        }
        self.rules = rules;
        self.seen.clear();
    }

    /// Moves every limited program to all cores but the marker thread, or back to the background
    /// half. Also takes over what a copy of this app that crashed has left behind.
    pub fn set_away(&mut self, away: bool) -> usize {
        self.current = if away { self.halves.away } else { self.halves.background };
        self.looks = LOOKS;
        self.swap_all(self.current)
    }

    /// Gives all cores back to every limited program.
    pub fn release(&mut self) -> usize {
        let mut changed = self.swap_all(self.halves.all);
        let mut looks = 0;
        for _ in 0..ROUNDS {
            std::thread::sleep(PAUSE);
            let found = self.swap_all(self.halves.all);
            changed += found;
            looks = if found == 0 { looks + 1 } else { 0 };
            if looks == LOOKS {
                break;
            }
        }
        changed
    }

    /// Limits the listed programs that started since the last pass. What they start later
    /// inherits the mask from them. Also adds up who uses the processor while somebody is `there`.
    pub fn pass(&mut self, there: bool) {
        if self.looks > 0 {
            self.looks = if self.swap_all(self.current) > 0 { LOOKS } else { self.looks - 1 };
        }
        if !self.snapshot.read() {
            return;
        }
        self.meter.look(&Tree::read(&self.snapshot), &self.rules, there);
        if self.rules.is_empty() {
            self.snapshot.release();
            return;
        }

        let (mut listed, mut refused) = (Vec::new(), Vec::new());
        let mut seen = HashSet::with_capacity(self.seen.len() + 64);
        for process in self.snapshot.processes().filter(|process| self.may_change(process)) {
            let id = (process.pid, process.create_time);
            seen.insert(id);
            if self.seen.contains(&id) {
                continue;
            }
            let name = from_wide(process.name);
            if is_refused(&name) {
                refused.push(id);
            } else if self.rules.has_name(&name) {
                listed.push(id);
            }
        }
        self.denied.retain(|id| seen.contains(id));
        self.seen = seen;

        // Explorer restarted by a limited program would limit all that is started from it.
        for id in refused {
            if self.is_marked(id.0) {
                self.move_tree(id, false);
            }
        }
        for id in listed {
            if read_mask(id.0) == Some(self.halves.all) && self.has_listed_path(id.0) {
                self.move_tree(id, true);
            }
        }
        self.snapshot.release();
    }

    /// False while a pass still looks for processes that missed the last switch.
    pub fn is_settled(&self) -> bool {
        self.looks == 0
    }

    /// The window in front belongs to this process. A program that is only limited because a
    /// limited one opened it gets all cores back for good, with everything it has started.
    pub fn in_front(&mut self, pid: u32) {
        if pid == std::process::id() || !self.is_marked(pid) || !self.snapshot.read() {
            return;
        }
        let process = self.snapshot.processes().find(|process| process.pid == pid).filter(|process| self.may_change(process) && !self.is_listed(process));
        if let Some(id) = process.map(|process| (process.pid, process.create_time)) {
            self.move_tree(id, false);
        }
        self.snapshot.release();
    }

    /// How many processes are limited (or marked, while nobody is at the PC).
    pub fn count(&mut self) -> usize {
        if !self.snapshot.read() {
            return 0;
        }
        let count = self.snapshot.processes().filter(|process| self.may_change(process) && self.is_marked(process.pid)).count();
        self.snapshot.release();
        count
    }

    /// How many running programs refused their last change.
    pub fn denied(&self) -> usize {
        self.denied.len()
    }

    /// Session 0 holds the services, such as those of backup programs, which only administrators
    /// can change. The others belong to other people. A process without threads has ended and is
    /// only held open by somebody.
    fn may_change(&self, process: &RawProcess<'_>) -> bool {
        (process.session_id == self.session || process.session_id == 0) && process.pid > 4 && process.thread_count > 0 && process.pid != std::process::id()
    }

    fn is_marked(&self, pid: u32) -> bool {
        read_mask(pid).is_some_and(|mask| self.halves.is_marker(mask))
    }

    fn is_listed(&self, process: &RawProcess<'_>) -> bool {
        self.rules.has_name(&from_wide(process.name)) && self.has_listed_path(process.pid)
    }

    fn has_listed_path(&self, pid: u32) -> bool {
        image_path(pid).is_some_and(|path| self.rules.matches(&path))
    }

    /// Gives every process that has a marker mask the mask `to`. Returns how many changed.
    fn swap_all(&mut self, to: u64) -> usize {
        let mut changed = 0;
        // Asked again below. The others were listed but could never be limited.
        let halves = self.halves;
        self.denied.retain(|id| read_mask(id.0).is_some_and(|mask| !halves.is_marker(mask)));
        let mut denied = HashSet::new();
        for _ in 0..ROUNDS {
            if !self.snapshot.read() {
                break;
            }
            let mut found = 0;
            denied.clear();
            for process in self.snapshot.processes().filter(|process| self.may_change(process)) {
                let Some(mask) = read_mask(process.pid).filter(|mask| *mask != to && self.halves.is_marker(*mask)) else {
                    continue;
                };
                match swap_affinity(process.pid, process.create_time, mask, to) {
                    Ok(true) => found += 1,
                    // Runs as administrator, or is just ending. Not counted as found: asking
                    // again would not change the answer.
                    Err(error) if error.is_access_denied() => {
                        denied.insert((process.pid, process.create_time));
                    }
                    Ok(false) | Err(_) => {}
                }
            }
            changed += found;
            if found == 0 {
                break;
            }
        }
        self.denied.extend(denied);
        self.snapshot.release();
        changed
    }

    /// Moves a program and everything it has started so far: from all cores to the current mask
    /// (`limit`), or from a marker mask back to all cores.
    fn move_tree(&mut self, root: Id, limit: bool) {
        let mut members = vec![root];
        let mut moved = HashSet::new();
        for _ in 0..ROUNDS {
            if !self.snapshot.read() {
                break;
            }
            self.add_descendants(&mut members, limit);
            let new: Vec<Id> = members.iter().copied().filter(|id| moved.insert(*id)).collect();
            if new.is_empty() {
                break;
            }
            for id in new {
                let masks = if limit { Some((self.halves.all, self.current)) } else { read_mask(id.0).filter(|mask| self.halves.is_marker(*mask)).map(|mask| (mask, self.halves.all)) };
                if masks.is_some_and(|(from, to)| swap_affinity(id.0, id.1, from, to).is_err_and(|error| error.is_access_denied())) {
                    self.denied.insert(id);
                }
            }
        }
    }

    /// Adds the children, grandchildren and so on of `members` that are in the snapshot.
    fn add_descendants(&self, members: &mut Vec<Id>, limit: bool) {
        let mut created: HashMap<u32, i64> = HashMap::new();
        let mut children: HashMap<u32, Vec<RawProcess<'_>>> = HashMap::new();
        for process in self.snapshot.processes() {
            created.insert(process.pid, process.create_time);
            children.entry(process.parent_pid).or_default().push(process);
        }

        let mut known: HashSet<Id> = members.iter().copied().collect();
        let mut index = 0;
        while let Some((pid, born)) = members.get(index).copied() {
            index += 1;
            // A parent PID stays noted after the parent has ended and may have a new owner:
            // children older than the parent, or younger than the new owner, are not its own.
            let next_owner = created.get(&pid).copied().filter(|other| *other != born).unwrap_or(i64::MAX);
            for child in children.get(&pid).into_iter().flatten() {
                let id = (child.pid, child.create_time);
                let is_child = child.create_time >= born && child.create_time < next_owner && !known.contains(&id);
                if !is_child || !self.may_change(child) {
                    continue;
                }
                // Windows' own programs are never limited, and a listed program stays limited
                // whoever started it.
                let left_alone = if limit { is_refused(&from_wide(child.name)) } else { self.is_listed(child) };
                if !left_alone {
                    known.insert(id);
                    members.push(id);
                }
            }
        }
    }
}

/// Gives all cores back to everything that is limited. It needs no list, only the masks, so it
/// also works for an app that is about to crash.
pub fn release_all(halves: &Halves) -> usize {
    let _services = ServiceAccess::for_this_thread();
    Engine::new(*halves).release()
}

fn read_mask(pid: u32) -> Option<u64> {
    query_affinity_masks(pid).map(|(process, _)| process)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cores::program_for;
    use crate::proc::actions::set_affinity;
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Condvar, Mutex, PoisonError};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    };

    const NO_WINDOW: u32 = 0x0800_0000;

    /// The engine changes everything that carries its masks, so tests that run side by side each need
    /// their own. They come with a place, which stands for two processors; a set bit is one that is
    /// taken. A PC with few processors, such as GitHub's, has one place: one test at a time.
    static TAKEN: Mutex<u32> = Mutex::new(0);
    static LEFT: Condvar = Condvar::new();

    fn take_place(places: usize) -> usize {
        let mut taken = TAKEN.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(place) = (0..places).find(|place| *taken >> place & 1 == 0) {
                *taken |= 1 << place;
                return place;
            }
            taken = LEFT.wait(taken).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn leave_place(place: usize) {
        *TAKEN.lock().unwrap_or_else(PoisonError::into_inner) &= !(1 << place);
        LEFT.notify_one();
    }

    /// The masks for a place: every other processor, and all of them, without the place's own.
    fn masks_for(all: u64, processors: &[u64], places: usize, place: usize) -> Halves {
        let every_other = processors.iter().step_by(2).sum::<u64>();
        if places == 1 {
            return Halves { all, background: every_other, away: all & !processors[0] };
        }
        let own = processors[2 * place] | processors[2 * place + 1];
        Halves { all, background: every_other & !own, away: all & !own }
    }

    /// A folder with a copy of cmd.exe to write rules about, and masks no other engine uses, so
    /// a copy of the app that is limiting programs on this PC is not disturbed.
    struct Lab {
        halves: Halves,
        folder: PathBuf,
        place: usize,
    }

    impl Lab {
        fn open(name: &str) -> Lab {
            let (_, all) = query_affinity_masks(std::process::id()).expect("own masks");
            // The tests may themselves run from a limited program.
            set_affinity(std::process::id(), 0, all).expect("all cores for the tests");
            let processors: Vec<u64> = (0..64).map(|index| 1 << index).filter(|processor| all & processor != 0).collect();
            let places = if processors.len() < 16 { 1 } else { processors.len() / 2 };
            let place = take_place(places);
            let folder = std::env::current_exe().expect("exe").with_file_name(format!("cores-{name}-{}", std::process::id()));
            let lab = Lab { halves: masks_for(all, &processors, places, place), folder, place };
            std::fs::create_dir_all(&lab.folder).expect("folder");
            lab.copy_cmd("agent.exe");
            lab
        }

        /// A program that waits for a minute. Only one can wait for the same signal.
        fn waitfor(&self) -> String {
            format!("waitfor /t 60 FastTaskMgrCores{}x{}", std::process::id(), self.place)
        }

        fn copy_cmd(&self, name: &str) -> String {
            let target = self.folder.join(name);
            let system = std::env::var("SystemRoot").expect("SystemRoot");
            std::fs::copy(format!(r"{system}\System32\cmd.exe"), &target).expect("copy of cmd");
            target.to_string_lossy().into_owned()
        }

        fn agent(&self) -> Agent {
            Agent::start(&self.folder.join("agent.exe").to_string_lossy())
        }

        fn engine(&self) -> Engine {
            let mut engine = Engine::new(self.halves);
            engine.set_programs(&[program_for(&self.folder.join("agent.exe").to_string_lossy()).expect("rule")]);
            engine
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            release_all(&self.halves);
            for _ in 0..40 {
                if std::fs::remove_dir_all(&self.folder).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50)); // its programs are still ending
            }
            leave_place(self.place);
        }
    }

    /// A command prompt that runs the lines it is sent, in a job that ends all it started.
    struct Agent {
        shell: Child,
        output: BufReader<std::process::ChildStdout>,
        job: crate::win::Handle,
    }

    impl Agent {
        fn start(path: &str) -> Agent {
            let mut shell = Command::new(path).args(["/q", "/d", "/k", "prompt $s"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(NO_WINDOW).spawn().expect("agent");
            let job = crate::win::Handle::new(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) });
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            unsafe {
                assert_ne!(SetInformationJobObject(job.raw(), JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32), 0);
                assert_ne!(AssignProcessToJobObject(job.raw(), shell.as_raw_handle()), 0);
            }
            let output = BufReader::new(shell.stdout.take().expect("output"));
            Agent { shell, output, job }
        }

        fn pid(&self) -> u32 {
            self.shell.id()
        }

        /// Runs a line and returns once it is done.
        fn run(&mut self, line: &str) {
            let input = self.shell.stdin.as_mut().expect("input");
            write!(input, "{line}\r\necho done\r\n").expect("send");
            let mut text = String::new();
            while !text.trim_end().ends_with("done") {
                text.clear();
                assert!(self.output.read_line(&mut text).expect("read") > 0, "the agent ended");
            }
        }

        /// Everything in the tree, also what no longer has a living parent.
        fn tree(&self) -> Vec<u32> {
            let mut list = [0usize; 4096];
            unsafe { QueryInformationJobObject(self.job.raw(), JobObjectBasicProcessIdList, list.as_mut_ptr().cast(), size_of_val(&list) as u32, std::ptr::null_mut()) };
            // Two 32-bit counts, then the PIDs.
            list[1..1 + (list[0] >> 32)].iter().map(|pid| *pid as u32).collect()
        }

        /// Waits for a process of this name in the tree.
        fn wait_for(&self, name: &str) -> u32 {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let found = self.tree().into_iter().find(|pid| image_path(*pid).is_some_and(|path| path.to_ascii_lowercase().ends_with(&format!("\\{}", name.to_ascii_lowercase()))));
                if let Some(pid) = found {
                    return pid;
                }
                assert!(Instant::now() < deadline, "{name} should have started");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for Agent {
        fn drop(&mut self) {
            self.job = crate::win::Handle::invalid(); // ends the whole tree
            let _ = self.shell.wait();
        }
    }

    const LASTING: &str = "ping -n 60 127.0.0.1";

    #[test]
    fn tests_side_by_side_share_no_mask() {
        for count in [4, 16, 24, 32, 64] {
            let processors: Vec<u64> = (0..count).map(|index| 1 << index).collect();
            let all = processors.iter().sum();
            let places = if count < 16 { 1 } else { count / 2 };
            let masks: Vec<u64> = (0..places).map(|place| masks_for(all, &processors, places, place)).flat_map(|halves| [halves.background, halves.away]).collect();
            assert_eq!(masks.iter().collect::<HashSet<_>>().len(), 2 * places, "{count} processors");
            // Nor one with the app: it limits programs to half the processors in a row, or to all but one.
            let half = (1 << (count / 2)) - 1;
            assert!(!masks.iter().any(|mask| [0, all, half, all & !half].contains(mask)), "{count} processors");
            assert!(places == 1 || !masks.iter().any(|mask| mask.count_ones() + 1 == count as u32), "{count} processors");
        }
    }

    #[test]
    fn a_limit_reaches_what_was_started_before_and_after_it() {
        let lab = Lab::open("reach");
        let mut agent = lab.agent();
        agent.run(&format!("start \"\" /b {LASTING} >nul"));
        let before = agent.wait_for("ping.exe");

        let mut engine = lab.engine();
        engine.pass(true);
        assert_eq!(read_mask(agent.pid()), Some(lab.halves.background));
        assert_eq!(read_mask(before), Some(lab.halves.background));
        agent.run(&format!("start \"\" /b {} >nul 2>nul", lab.waitfor()));
        let after = agent.wait_for("waitfor.exe");
        assert_eq!(read_mask(after), Some(lab.halves.background));
        assert!(engine.count() >= 3);

        // Away and back again, then off.
        assert!(engine.is_settled());
        assert!(engine.set_away(true) >= 3);
        assert!(!engine.is_settled());
        assert!([agent.pid(), before, after].iter().all(|pid| read_mask(*pid) == Some(lab.halves.away)));
        engine.set_away(false);
        assert!([agent.pid(), before, after].iter().all(|pid| read_mask(*pid) == Some(lab.halves.background)));
        assert!(engine.release() >= 3);
        assert!([agent.pid(), before, after].iter().all(|pid| read_mask(*pid) == Some(lab.halves.all)));
        assert_eq!((engine.count(), engine.denied()), (0, 0));
    }

    #[test]
    fn children_without_a_living_parent_are_not_lost() {
        let lab = Lab::open("orphans");
        let mut agent = lab.agent();
        let mut engine = lab.engine();
        engine.pass(true);
        // Here: started by a shell that ended at once.
        agent.run(&format!("cmd /d /c start \"\" /b {LASTING} ^>nul"));
        let here = agent.wait_for("ping.exe");
        assert_eq!(read_mask(here), Some(lab.halves.background));
        engine.set_away(true);
        assert_eq!(read_mask(here), Some(lab.halves.away));
        // And away.
        agent.run(&format!("cmd /d /c start \"\" /b {} ^>nul", lab.waitfor()));
        let away = agent.wait_for("waitfor.exe");
        assert_eq!(read_mask(away), Some(lab.halves.away));
        engine.set_away(false);
        assert_eq!((read_mask(here), read_mask(away)), (Some(lab.halves.background), Some(lab.halves.background)));
        engine.release();
        assert_eq!((read_mask(here), read_mask(away)), (Some(lab.halves.all), Some(lab.halves.all)));
    }

    #[test]
    fn masks_set_by_someone_else_stay() {
        let lab = Lab::open("others");
        let mut agent = lab.agent();
        let mut engine = lab.engine();
        engine.pass(true);
        agent.run(&format!("start \"\" /b {LASTING} >nul"));
        agent.run(&format!("start \"\" /b {} >nul 2>nul", lab.waitfor()));
        let (chosen, freed) = (agent.wait_for("ping.exe"), agent.wait_for("waitfor.exe"));
        let one_cpu = 1 << lab.halves.all.trailing_zeros();
        set_affinity(chosen, 0, one_cpu).expect("set by hand");
        set_affinity(freed, 0, lab.halves.all).expect("a benchmark takes all cores");
        engine.set_away(true);
        engine.pass(true);
        engine.set_away(false);
        engine.pass(true);
        assert_eq!((read_mask(chosen), read_mask(freed)), (Some(one_cpu), Some(lab.halves.all)));
        assert_eq!(read_mask(agent.pid()), Some(lab.halves.background));
        engine.release();
        assert_eq!(read_mask(chosen), Some(one_cpu));
    }

    #[test]
    fn programs_windows_starts_everything_from_do_not_stay_limited() {
        let lab = Lab::open("refused");
        let explorer = lab.copy_cmd("explorer.exe");
        let mut agent = lab.agent();
        let mut engine = lab.engine();
        engine.pass(true);
        agent.run(&format!("start \"\" /b \"{explorer}\" /d /c {LASTING} ^>nul"));
        let (explorer, started_by_it) = (agent.wait_for("explorer.exe"), agent.wait_for("ping.exe"));
        assert_eq!(read_mask(explorer), Some(lab.halves.background));
        engine.pass(true);
        assert_eq!((read_mask(explorer), read_mask(started_by_it)), (Some(lab.halves.all), Some(lab.halves.all)));
        assert_eq!(read_mask(agent.pid()), Some(lab.halves.background));
    }

    #[test]
    fn a_program_whose_window_comes_to_the_front_is_released() {
        let lab = Lab::open("front");
        let browser = lab.copy_cmd("browser.exe");
        let mut agent = lab.agent();
        let mut engine = lab.engine();
        engine.pass(true);
        // The program opened from the agent has a child, and an agent of its own.
        let inner = lab.folder.join("agent.exe");
        agent.run(&format!("start \"\" /b \"{browser}\" /d /c \"start \"\" /b {LASTING} & \"{}\" /d /c {}\" ^>nul 2^>nul", inner.display(), lab.waitfor()));
        let (browser, child, inner_child) = (agent.wait_for("browser.exe"), agent.wait_for("ping.exe"), agent.wait_for("waitfor.exe"));
        engine.in_front(agent.pid());
        assert_eq!(read_mask(agent.pid()), Some(lab.halves.background), "a listed program stays limited");
        engine.in_front(browser);
        assert_eq!((read_mask(browser), read_mask(child)), (Some(lab.halves.all), Some(lab.halves.all)));
        assert_eq!(read_mask(inner_child), Some(lab.halves.background), "a listed program below it stays limited");
        engine.set_away(true);
        engine.set_away(false);
        engine.pass(true);
        assert_eq!((read_mask(browser), read_mask(child)), (Some(lab.halves.all), Some(lab.halves.all)), "for good");
    }

    #[test]
    fn a_rule_that_is_gone_releases_its_programs() {
        let lab = Lab::open("rules");
        let other = lab.copy_cmd("other.exe");
        let (agent, other) = (lab.agent(), Agent::start(&other));
        let rule = |name: &str| program_for(&lab.folder.join(name).to_string_lossy()).expect("rule");
        let mut engine = lab.engine();
        engine.pass(true);
        assert_eq!((read_mask(agent.pid()), read_mask(other.pid())), (Some(lab.halves.background), Some(lab.halves.all)));
        engine.set_programs(&[rule("agent.exe"), rule("other.exe")]);
        engine.pass(true);
        assert_eq!((read_mask(agent.pid()), read_mask(other.pid())), (Some(lab.halves.background), Some(lab.halves.background)));
        engine.set_programs(&[rule("other.exe")]);
        engine.pass(true);
        assert_eq!((read_mask(agent.pid()), read_mask(other.pid())), (Some(lab.halves.all), Some(lab.halves.background)));
    }

    #[test]
    fn the_next_start_takes_over_after_a_crash() {
        let lab = Lab::open("crash");
        let agent = lab.agent();
        let mut crashed = lab.engine();
        crashed.pass(true);
        crashed.set_away(true);
        drop(crashed);
        assert_eq!(read_mask(agent.pid()), Some(lab.halves.away));
        let mut engine = lab.engine();
        engine.set_away(false);
        assert_eq!(read_mask(agent.pid()), Some(lab.halves.background));
        // An app that is crashing has no engine at hand.
        release_all(&lab.halves);
        assert_eq!(read_mask(agent.pid()), Some(lab.halves.all));
    }

    /// Backup programs run as services of the system account. A scheduled task starts a program
    /// the same way. Only an administrator can do this; without those rights there is nothing to
    /// test.
    #[test]
    fn an_administrator_can_limit_what_runs_as_the_system() {
        if !crate::win::shell::is_administrator() {
            return;
        }
        let lab = Lab::open("system");
        let service = lab.copy_cmd("kopia.exe");
        let name = format!("FastTaskMgrRust system test {}", std::process::id());
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Principals><Principal id="Author"><UserId>S-1-5-18</UserId><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries></Settings>
  <Actions Context="Author"><Exec><Command>{service}</Command><Arguments>/d /c ping -n 40 127.0.0.1</Arguments></Exec></Actions>
</Task>"#
        );
        crate::win::tasks::register_as_system(&name, &xml).expect("task");
        let started = Command::new("schtasks.exe").args(["/run", "/tn", &name]).creation_flags(NO_WINDOW).output().expect("schtasks");
        assert!(started.status.success(), "{started:?}");

        let find = |exe: &str, parent: Option<(u32, i64)>| {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                let mut snapshot = Snapshot::new();
                assert!(snapshot.read());
                let found = snapshot.processes().find(|process| from_wide(process.name).eq_ignore_ascii_case(exe) && parent.is_none_or(|(pid, created)| process.parent_pid == pid && process.create_time >= created)).map(|process| (process.pid, process.create_time, process.session_id));
                if let Some(found) = found.filter(|found| parent.is_some() || image_path(found.0).is_some_and(|path| path.eq_ignore_ascii_case(&service))) {
                    return found;
                }
                assert!(Instant::now() < deadline, "{exe} should have started");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let (pid, created, session) = find("kopia.exe", None);
        let (child, ..) = find("ping.exe", Some((pid, created)));
        assert_eq!(session, 0, "runs where the services are");

        crate::win::privilege::turn_off_for_tests();
        let without = swap_affinity(pid, 0, lab.halves.all, lab.halves.all);
        assert!(without.is_err_and(|error| error.is_access_denied()), "being an administrator is not enough");
        let rule = program_for(&service).expect("rule");
        let offered = crate::cores::candidates(&[], None).into_iter().find(|candidate| candidate.program == rule);
        assert!(offered.is_some_and(|candidate| candidate.is_recommended()), "offered in the list");

        let _services = ServiceAccess::for_this_thread().expect("an administrator has it");
        let mut engine = Engine::new(lab.halves);
        engine.set_programs(&[rule]);
        engine.pass(true);
        let masks = || (read_mask(pid), read_mask(child));
        assert_eq!(masks(), (Some(lab.halves.background), Some(lab.halves.background)));
        engine.set_away(true);
        assert_eq!(masks(), (Some(lab.halves.away), Some(lab.halves.away)));
        engine.release();
        assert_eq!(masks(), (Some(lab.halves.all), Some(lab.halves.all)));
        assert_eq!(engine.denied(), 0);

        crate::proc::actions::terminate(child, 0);
        crate::proc::actions::terminate(pid, 0);
        crate::win::tasks::delete(&name).expect("delete");
    }

    #[test]
    fn nothing_is_left_behind_in_a_busy_tree() {
        let lab = Lab::open("busy");
        let mut agent = lab.agent();
        let mut engine = lab.engine();
        engine.pass(true);
        // Shells that start others without a pause, some leaving a child without a parent.
        for _ in 0..6 {
            agent.run("start \"\" /b cmd /d /c \"for /l %i in (1,1,400) do @cmd /d /c start \"\" /b cmd /d /c ping -n 2 127.0.0.1 ^>nul\"");
        }
        let (mut away, mut checked, mut late) = (false, 0, 0);
        let end = Instant::now() + Duration::from_secs(4);
        while Instant::now() < end {
            away = !away;
            engine.set_away(away);
            let old = if away { lab.halves.background } else { lab.halves.away };
            // The job knows everything in the tree, whoever started it. A process that was just
            // being created can be late, and one that is ending refuses; the next passes settle it.
            let mut missed = Vec::new();
            for look in 0..LOOKS + 2 {
                missed.clear();
                for pid in agent.tree() {
                    let mask = read_mask(pid);
                    checked += mask.is_some() as u32;
                    if mask == Some(old) {
                        missed.push(pid);
                    }
                }
                if missed.is_empty() {
                    break;
                }
                late += (look == 0) as u32;
                std::thread::sleep(PAUSE);
                engine.pass(true);
            }
            assert!(missed.is_empty(), "{missed:?} missed a switch");
        }
        println!("{checked} looks at a process; after {late} switches some were late");
        assert!(checked > 500, "only {checked} processes checked");
        engine.release();
        let left: Vec<u32> = agent.tree().into_iter().filter(|pid| read_mask(*pid).is_some_and(|mask| lab.halves.is_marker(mask))).collect();
        assert!(left.is_empty(), "{left:?}");
    }
}
