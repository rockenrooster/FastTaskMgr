//! Processor time per program while somebody is at the PC, to find out which programs are worth
//! moving to the background cores. Work done while nobody is there bothers nobody.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION};

use super::engine::Id;
use super::rules::{Rules, program_for};
use super::suggest::{Kind, can_be_listed, responsible};
use super::tree::{Node, Tree};
use crate::proc::image_path;
use crate::proc::snapshot::Snapshot;
use crate::settings::Program;
use crate::win::privilege::ServiceAccess;
use crate::win::{eq_ignore_case, open_process};

/// Ticks of 100 ns, as Windows counts processor time.
const TICKS_PER_MS: f64 = 10_000.0;
/// Less than this between two looks is not worth finding out whose it is.
const NOISE: u64 = 10 * 10_000;
/// Measured for less than this, the totals since the programs started say more.
const ENOUGH: f64 = 1800.0;
/// Beyond this, older figures count half, so that they follow what is used now.
const MEMORY: f64 = 40.0 * 3600.0;
const MOST_PROGRAMS: usize = 100;
/// Programs that are only seen without a window must use this much (ms per second) to be suggested.
const WORTH_SUGGESTING: f64 = 5.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Entry {
    program: Program,
    kind: Kind,
    ms: f64,
}

/// Processor time by program, over the time somebody was at the PC.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Usage {
    seconds: f64,
    programs: Vec<Entry>,
}

/// A program that could go on the background cores.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub program: Program,
    /// Unknown for a listed program that has not been seen running.
    pub kind: Option<Kind>,
    /// Processor time in ms per second, including what it has started.
    pub ms_per_second: f64,
    pub listed: bool,
}

impl Candidate {
    /// Known for work that can wait, rather than only seen without a window.
    pub fn is_recommended(&self) -> bool {
        self.kind.is_some_and(Kind::is_known)
    }
}

impl Usage {
    /// What was saved earlier; nothing when there is no usable file.
    pub fn load(file: &Path) -> Usage {
        let usage: Option<Usage> = std::fs::read_to_string(file).ok().and_then(|text| serde_json::from_str(&text).ok());
        usage.filter(|usage| usage.seconds.is_finite() && usage.seconds >= 0.0 && usage.programs.iter().all(|entry| entry.ms.is_finite() && entry.ms >= 0.0)).unwrap_or_default()
    }

    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        let mut usage = self.clone();
        usage.programs.sort_by(|a, b| b.ms.total_cmp(&a.ms));
        usage.programs.truncate(MOST_PROGRAMS);
        let temp = file.with_extension("json.tmp");
        std::fs::write(&temp, serde_json::to_string_pretty(&usage)?)?;
        std::fs::rename(temp, file)
    }

    /// How long it was measured, if that is long enough to go by.
    pub fn measured(&self) -> Option<Duration> {
        (self.seconds >= ENOUGH).then(|| Duration::from_secs_f64(self.seconds))
    }

    fn add(&mut self, program: Program, kind: Kind, ms: f64) {
        match self.programs.iter_mut().find(|entry| same(&entry.program, &program)) {
            Some(entry) => {
                entry.kind = kind;
                entry.ms += ms;
            }
            None => self.programs.push(Entry { program, kind, ms }),
        }
    }

    fn fade(&mut self) {
        if self.seconds > MEMORY {
            self.seconds /= 2.0;
            self.programs.iter_mut().for_each(|entry| entry.ms /= 2.0);
            self.programs.retain(|entry| entry.ms >= 100.0);
        }
    }
}

fn same(a: &Program, b: &Program) -> bool {
    eq_ignore_case(&a.exe, &b.exe) && eq_ignore_case(&a.folder, &b.folder)
}

/// Adds up the usage from one look to the next.
#[derive(Default)]
pub(super) struct Meter {
    pub usage: Usage,
    last_look: Option<Instant>,
    was_there: bool,
    cpu_times: HashMap<Id, u64>,
    /// Program files already looked up; `None` when the process cannot be opened.
    paths: HashMap<Id, Option<String>>,
}

impl Meter {
    /// Counts what was used since the last look, if somebody is `there` and was so then.
    pub fn look(&mut self, tree: &Tree, rules: &Rules, there: bool) {
        let now = Instant::now();
        let elapsed = self.last_look.replace(now).map(|last| now - last);
        let stayed = std::mem::replace(&mut self.was_there, there) && there;
        self.count(tree, rules, elapsed.filter(|_| stayed), &mut |node| image_path(node.id.0));
    }

    fn count(&mut self, tree: &Tree, rules: &Rules, elapsed: Option<Duration>, find_path: &mut dyn FnMut(&Node) -> Option<String>) {
        // After a minute without a look, the PC has slept or this app was held up.
        let elapsed = elapsed.filter(|elapsed| *elapsed < Duration::from_secs(60));
        let before = std::mem::replace(&mut self.cpu_times, tree.nodes().iter().map(|node| (node.id, node.cpu_time)).collect());
        self.paths.retain(|id, _| self.cpu_times.contains_key(id));
        let Some(elapsed) = elapsed else {
            return;
        };

        self.usage.seconds += elapsed.as_secs_f64();
        let Meter { usage, paths, .. } = self;
        let mut path = |node: &Node| paths.entry(node.id).or_insert_with(|| find_path(node)).clone();
        for (index, node) in tree.nodes().iter().enumerate() {
            // A process that was not there at the last look has done all its work since.
            let used = node.cpu_time.saturating_sub(before.get(&node.id).copied().unwrap_or(0));
            if used < NOISE {
                continue;
            }
            if let Some((index, kind)) = responsible(tree, index, rules, &mut path)
                && let Some(program) = path(tree.node(index)).as_deref().and_then(program_for)
            {
                usage.add(program, kind, used as f64 / TICKS_PER_MS);
            }
        }
        usage.fade();
    }
}

/// The listed programs with what they use, then suggestions: known ones first, then the others,
/// each with the busiest first. Goes by `measured` usage, or without enough of that by the
/// totals since the programs started.
pub fn candidates(programs: &[Program], measured: Option<&Usage>) -> Vec<Candidate> {
    let _services = ServiceAccess::for_this_thread();
    let mut snapshot = Snapshot::new();
    if !snapshot.read() {
        return rank(programs, &Usage::default());
    }
    let tree = Tree::read(&snapshot);
    let mut time = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    unsafe { GetSystemTimeAsFileTime(&mut time) };
    let now = ((time.dwHighDateTime as i64) << 32) | time.dwLowDateTime as i64;
    let running = since_start(&tree, &Rules::new(programs), now, &mut |node| image_path(node.id.0).filter(|_| can_change(node.id.0)));
    rank(programs, &combine(running, measured))
}

/// Asks for what limiting a program takes: protected ones, and without administrator rights
/// those that have them, refuse.
fn can_change(pid: u32) -> bool {
    open_process(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION, pid).is_valid()
}

/// The running programs, with their average processor time per second since they started.
fn since_start(tree: &Tree, rules: &Rules, now: i64, find_path: &mut dyn FnMut(&Node) -> Option<String>) -> Usage {
    let mut usage = Usage { seconds: 1.0, programs: Vec::new() };
    let mut paths: HashMap<Id, Option<String>> = HashMap::new();
    let mut path = |node: &Node| paths.entry(node.id).or_insert_with(|| find_path(node)).clone();
    for (index, node) in tree.nodes().iter().enumerate() {
        let Some((index, kind)) = responsible(tree, index, rules, &mut path) else {
            continue;
        };
        if let Some(program) = path(tree.node(index)).filter(|path| can_be_listed(path)).as_deref().and_then(program_for) {
            // Starting up keeps any program busy; that says nothing about it in its first minutes.
            let age = ((now - node.id.1) as f64 / TICKS_PER_MS / 1000.0).max(300.0);
            usage.add(program, kind, node.cpu_time as f64 / TICKS_PER_MS / age);
        }
    }
    usage
}

/// Measured figures where there are any; what runs now comes from the look at the PC.
fn combine(running: Usage, measured: Option<&Usage>) -> Usage {
    let Some(measured) = measured.filter(|usage| usage.measured().is_some()) else {
        return running;
    };
    let mut usage = Usage { seconds: 1.0, programs: Vec::new() };
    for entry in measured.programs.iter().filter(|entry| entry.ms / measured.seconds >= 0.1) {
        usage.add(entry.program.clone(), entry.kind, entry.ms / measured.seconds);
    }
    for entry in running.programs {
        usage.add(entry.program, entry.kind, 0.0);
    }
    usage
}

fn rank(programs: &[Program], usage: &Usage) -> Vec<Candidate> {
    let mut listed: Vec<Candidate> = Vec::new();
    for program in programs {
        let entry = usage.programs.iter().find(|entry| same(&entry.program, program));
        listed.push(Candidate { program: program.clone(), kind: entry.map(|entry| entry.kind), ms_per_second: entry.map_or(0.0, |entry| entry.ms), listed: true });
    }
    let mut others: Vec<Candidate> = usage
        .programs
        .iter()
        .filter(|entry| !programs.iter().any(|program| same(program, &entry.program)) && (entry.kind.is_known() || entry.ms >= WORTH_SUGGESTING))
        .map(|entry| Candidate { program: entry.program.clone(), kind: Some(entry.kind), ms_per_second: entry.ms, listed: false })
        .collect();
    others.sort_by(|a, b| b.is_recommended().cmp(&a.is_recommended()).then(b.ms_per_second.total_cmp(&a.ms_per_second)));
    listed.extend(others);
    listed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cores::tree::Window;

    const MS: u64 = 10_000;
    const TEN_SECONDS: Option<Duration> = Some(Duration::from_secs(10));

    fn path_of(node: &Node) -> Option<String> {
        Some(format!(r"C:\Apps\{}\{}", node.name.trim_end_matches(".exe"), node.name))
    }

    fn program(name: &str) -> Program {
        Program { folder: format!(r"C:\Apps\{}", name.trim_end_matches(".exe")), exe: name.into() }
    }

    fn tree() -> Tree {
        let process = |name: &str, parent, window| (name.to_string(), parent, window, 1);
        Tree::made_of(vec![
            process("editor.exe", None, Window::Visible),
            process("kopia.exe", None, Window::None),
            process("sync.exe", None, Window::Hidden),
            process("claude.exe", None, Window::None),
            process("cargo.exe", Some(3), Window::None),
        ])
    }

    #[test]
    fn time_is_counted_for_the_program_behind_it_while_somebody_is_there() {
        let (mut tree, mut meter) = (tree(), Meter::default());
        for index in 0..5 {
            tree.set_cpu_time(index, 1_000_000 * MS); // from before the first look
        }
        let mut look = |tree: &Tree, elapsed| meter.count(tree, &Rules::default(), elapsed, &mut path_of);
        look(&tree, None);
        for (index, ms) in [(0, 5000), (1, 250), (2, 5), (3, 100), (4, 2000)] {
            tree.set_cpu_time(index, (1_000_000 + ms) * MS);
        }
        look(&tree, TEN_SECONDS);
        // Nobody there, and after the PC has slept: not counted, but the totals are followed.
        for (elapsed, ms) in [(None, 50_000), (Some(Duration::from_secs(3600)), 90_000)] {
            tree.set_cpu_time(1, (1_000_000 + ms) * MS);
            look(&tree, elapsed);
        }
        tree.set_cpu_time(1, (1_000_000 + 90_050) * MS);
        look(&tree, TEN_SECONDS);

        let usage = meter.usage;
        assert_eq!(usage.seconds, 20.0);
        let found: Vec<(&str, f64)> = usage.programs.iter().map(|entry| (entry.program.exe.as_str(), entry.ms)).collect();
        assert_eq!(found, [("kopia.exe", 300.0), ("claude.exe", 2100.0)], "the editor has a window, and 5 ms are noise");
    }

    #[test]
    fn time_before_somebody_came_back_is_not_counted() {
        let mut meter = Meter::default();
        let mut seconds = |there: bool| {
            meter.look(&Tree::default(), &Rules::default(), there);
            std::thread::sleep(Duration::from_millis(5));
            meter.usage.seconds
        };
        assert_eq!((seconds(false), seconds(true)), (0.0, 0.0), "was away until now");
        let stayed = seconds(true);
        assert!(stayed > 0.0);
        assert_eq!(seconds(false), stayed, "has left since");
    }

    #[test]
    fn a_program_that_comes_and_goes_between_looks_counts_from_its_start() {
        let mut meter = Meter::default();
        meter.count(&Tree::default(), &Rules::default(), None, &mut path_of);
        let mut tree = tree();
        tree.set_cpu_time(4, 700 * MS);
        meter.count(&tree, &Rules::default(), TEN_SECONDS, &mut path_of);
        assert_eq!(meter.usage.programs.len(), 1);
        assert_eq!(meter.usage.programs[0].ms, 700.0);
    }

    #[test]
    fn averages_since_the_start_stand_in_until_enough_is_measured() {
        let hour = 3600 * 1000 * MS as i64;
        let mut tree = tree();
        tree.set_cpu_time(1, 72_000 * MS); // 20 ms per second over an hour
        tree.set_cpu_time(2, 36_000 * MS); // 10
        tree.set_cpu_time(4, 3_600 * MS); // 1
        let running = since_start(&tree, &Rules::default(), hour, &mut path_of);
        let names = |list: &[Candidate]| list.iter().map(|candidate| (candidate.program.exe.clone(), candidate.ms_per_second.round())).collect::<Vec<_>>();
        let expected = [("kopia.exe".to_string(), 20.0), ("claude.exe".to_string(), 1.0), ("sync.exe".to_string(), 10.0)];
        assert_eq!(names(&rank(&[], &running)), expected, "known programs come first");

        let mut measured = Usage { seconds: 600.0, programs: vec![Entry { program: program("sync.exe"), kind: Kind::Hidden, ms: 600.0 * 50.0 }] };
        assert_eq!(combine(running.clone(), Some(&measured)), running, "ten minutes are too few");
        measured.seconds = 3600.0;
        let combined = rank(&[], &combine(running, Some(&measured)));
        assert_eq!(names(&combined), [("kopia.exe".to_string(), 0.0), ("claude.exe".to_string(), 0.0), ("sync.exe".to_string(), 8.0)]);
    }

    #[test]
    fn listed_programs_stay_on_top_also_when_they_are_not_running() {
        let mut usage = Usage { seconds: 1.0, programs: Vec::new() };
        usage.add(program("kopia.exe"), Kind::Backup, 20.0);
        usage.add(program("quiet.exe"), Kind::Windowless, 4.9);
        usage.add(program("busy.exe"), Kind::Service, 5.0);
        let list = rank(&[program("gone.exe"), program("KOPIA.exe")], &usage);
        let shown: Vec<(&str, bool, f64)> = list.iter().map(|candidate| (candidate.program.exe.as_str(), candidate.listed, candidate.ms_per_second)).collect();
        assert_eq!(shown, [("gone.exe", true, 0.0), ("KOPIA.exe", true, 20.0), ("busy.exe", false, 5.0)]);
        assert_eq!((list[0].kind, list[1].kind), (None, Some(Kind::Backup)));
    }

    #[test]
    fn old_figures_fade() {
        let mut usage = Usage { seconds: MEMORY + 1.0, programs: vec![Entry { program: program("a.exe"), kind: Kind::Job, ms: 1000.0 }] };
        usage.fade();
        usage.fade();
        assert_eq!((usage.seconds, usage.programs[0].ms), ((MEMORY + 1.0) / 2.0, 500.0));
    }

    #[test]
    fn usage_survives_a_restart_and_a_broken_file() {
        let file = std::env::current_exe().expect("exe").with_file_name(format!("usage-{}.json", std::process::id()));
        let mut usage = Usage { seconds: 7200.0, programs: Vec::new() };
        for index in 0..MOST_PROGRAMS + 5 {
            usage.add(program(&format!("p{index}.exe")), Kind::Service, index as f64);
        }
        usage.save(&file).expect("save");
        let loaded = Usage::load(&file);
        assert_eq!((loaded.measured(), loaded.programs.len()), (Some(Duration::from_secs(7200)), MOST_PROGRAMS));
        assert!(loaded.programs.iter().all(|entry| entry.ms >= 5.0), "the smallest are dropped");
        for text in ["", "{", r#"{ "Seconds": -1 }"#, r#"{ "Seconds": 5, "Programs": [{ "Program": {}, "Kind": "Nonsense", "Ms": 1 }] }"#] {
            std::fs::write(&file, text).expect("write");
            assert_eq!(Usage::load(&file), Usage::default(), "{text}");
        }
        let _ = std::fs::remove_file(&file);
        assert_eq!(Usage::load(&file), Usage::default());
    }

    #[test]
    fn this_pc_can_be_looked_at() {
        let list = candidates(&[program("nothing.exe")], None);
        assert!(list[0].listed && list[1..].iter().all(|candidate| !candidate.listed));
        for candidate in &list[1..] {
            assert!(candidate.is_recommended() || candidate.ms_per_second >= WORTH_SUGGESTING, "{candidate:?}");
            assert!(candidate.program.exe.to_lowercase().ends_with(".exe") && !candidate.program.folder.is_empty());
        }
    }
}
