//! Which programs are limited: a program name anywhere below a folder. A full path would stop
//! matching at the next update of any program that installs into a version folder.

use crate::settings::Program;
use crate::win::{eq_ignore_case, fold_case};

/// Never limited. Almost everything a user starts descends from one of these, so limiting it
/// would limit the whole PC.
const REFUSED: [&str; 14] = [
    "csrss.exe",
    "dwm.exe",
    "explorer.exe",
    "FastTaskMgr.exe",
    "FastTaskMgrRust.exe",
    "lsass.exe",
    "services.exe",
    "sihost.exe",
    "smss.exe",
    "svchost.exe",
    "taskmgr.exe",
    "userinit.exe",
    "wininit.exe",
    "winlogon.exe",
];

pub fn is_refused(exe: &str) -> bool {
    REFUSED.iter().any(|refused| eq_ignore_case(refused, exe))
}

/// The programs to limit, ready for matching.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    /// Folder (with its trailing backslash) and program name, both folded.
    programs: Vec<(String, String)>,
}

impl Rules {
    /// Leaves out what cannot or must not be matched; a hand-edited file can hold anything.
    pub fn new(programs: &[Program]) -> Rules {
        let usable = programs.iter().filter_map(|program| {
            let folder = program.folder.trim().trim_matches('"').replace('/', "\\");
            let folder = folder.trim_end_matches('\\');
            let exe = program.exe.trim();
            let absolute = folder.starts_with(r"\\") || folder.as_bytes().get(1) == Some(&b':');
            (absolute && !exe.is_empty() && !exe.contains('\\') && !is_refused(exe)).then(|| (fold_case(folder) + "\\", fold_case(exe)))
        });
        Rules { programs: usable.collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.programs.is_empty()
    }

    /// Whether any rule is about a program of this name. Most processes are ruled out here,
    /// without being opened.
    pub fn has_name(&self, exe: &str) -> bool {
        let exe = fold_case(exe);
        self.programs.iter().any(|(_, name)| *name == exe)
    }

    pub fn matches(&self, path: &str) -> bool {
        let path = fold_case(path);
        self.programs.iter().any(|(folder, exe)| path.strip_prefix(folder.as_str()).is_some_and(|rest| rest.rsplit('\\').next() == Some(exe)))
    }

    /// Whether every one of these rules is also among `others`.
    pub fn all_in(&self, others: &Rules) -> bool {
        self.programs.iter().all(|program| others.programs.contains(program))
    }
}

/// The rule for a program file. Its folder leaves out version folders and what is below them:
/// `claude-code\2.1.353\f5626b3f\claude.exe` is `claude.exe` below `claude-code`.
pub fn program_for(path: &str) -> Option<Program> {
    let (folder, exe) = path.rsplit_once('\\')?;
    if folder.is_empty() || !exe.to_ascii_lowercase().ends_with(".exe") {
        return None;
    }
    let mut kept = folder.len();
    let mut start = 0;
    for part in folder.split('\\') {
        // Never the drive itself, or the first two parts of a share.
        if start > 0 && is_version_folder(part) && !folder[..start - 1].trim_start_matches('\\').is_empty() && !folder[..start - 1].ends_with(':') {
            kept = start - 1;
            break;
        }
        start += part.len() + 1;
    }
    Some(Program { folder: folder[..kept].to_string(), exe: exe.to_string() })
}

/// "2.1.353", "v18.2.0-x64", "app-1.0.9", or a Store package's "Name_1.2.3.0_x64__publisher".
fn is_version_folder(name: &str) -> bool {
    let starts_with_version = |text: &str| {
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        digits > 0 && text.as_bytes().get(digits) == Some(&b'.') && text.as_bytes().get(digits + 1).is_some_and(u8::is_ascii_digit)
    };
    let lower = name.to_ascii_lowercase();
    let plain = lower.strip_prefix("app-").or_else(|| lower.strip_prefix('v')).unwrap_or(&lower);
    starts_with_version(plain) || (lower.contains("__") && lower.split('_').nth(1).is_some_and(starts_with_version))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(folder: &str, exe: &str) -> Program {
        Program { folder: folder.into(), exe: exe.into() }
    }

    #[test]
    fn a_rule_matches_the_program_anywhere_below_its_folder() {
        let rules = Rules::new(&[program(r"C:\Users\me\AppData\Roaming\Claude\claude-code", "claude.exe")]);
        assert!(rules.matches(r"C:\Users\me\AppData\Roaming\Claude\claude-code\2.1.353\f5626b3f7bde\claude.exe"));
        assert!(rules.matches(r"c:\users\ME\appdata\roaming\claude\CLAUDE-CODE\Claude.EXE"));
        // A folder that only starts with the same name, another program, and a longer name.
        assert!(!rules.matches(r"C:\Users\me\AppData\Roaming\Claude\claude-code-old\claude.exe"));
        assert!(!rules.matches(r"C:\Users\me\AppData\Roaming\Claude\claude-code\node.exe"));
        assert!(!rules.matches(r"C:\Users\me\AppData\Roaming\Claude\claude-code\notclaude.exe"));
        assert!(!rules.matches(r"C:\Program Files\WindowsApps\Claude_1.0_x64__abc\app\Claude.exe"));
        assert!(rules.has_name("CLAUDE.exe") && !rules.has_name("claude"));
    }

    #[test]
    fn folders_are_read_however_they_are_written() {
        for folder in [r"D:\Tools\", r"D:/Tools", r#""D:\Tools""#, r" D:\Tools "] {
            assert!(Rules::new(&[program(folder, " make.exe ")]).matches(r"D:\Tools\bin\make.exe"), "{folder}");
        }
        assert!(Rules::new(&[program(r"\\server\tools", "make.exe")]).matches(r"\\server\tools\make.exe"));
    }

    #[test]
    fn programs_that_start_everything_else_are_refused() {
        let rules = Rules::new(&[program(r"C:\Windows", "Explorer.exe"), program(r"C:\Windows\System32", "services.exe"), program("", "a.exe"), program("Tools", "a.exe"), program(r"C:\x", r"y\a.exe"), program(r"C:\x", "")]);
        assert!(rules.is_empty(), "{rules:?}");
        assert!(is_refused("EXPLORER.EXE") && !is_refused("explorer2.exe"));
    }

    #[test]
    fn a_rule_made_from_a_path_survives_updates() {
        let made = |path: &str| program_for(path).map(|program| format!("{} | {}", program.folder, program.exe));
        assert_eq!(made(r"C:\Users\me\AppData\Roaming\Claude\claude-code\2.1.353\f5626b3f7bde\claude.exe").as_deref(), Some(r"C:\Users\me\AppData\Roaming\Claude\claude-code | claude.exe"));
        assert_eq!(made(r"C:\Users\me\.rustup\toolchains\1.96.0-x86_64-pc-windows-msvc\bin\cargo.exe").as_deref(), Some(r"C:\Users\me\.rustup\toolchains | cargo.exe"));
        assert_eq!(made(r"C:\Users\me\AppData\Local\Discord\app-1.0.9161\Discord.exe").as_deref(), Some(r"C:\Users\me\AppData\Local\Discord | Discord.exe"));
        assert_eq!(made(r"C:\Program Files\WindowsApps\Claude_19.39161.4.0_x64__pzs8sxrjxfjjc\app\Claude.exe").as_deref(), Some(r"C:\Program Files\WindowsApps | Claude.exe"));
        // No version in sight, a year, a version that is not the start of the name, the drive.
        assert_eq!(made(r"C:\Program Files\nodejs\node.exe").as_deref(), Some(r"C:\Program Files\nodejs | node.exe"));
        assert_eq!(made(r"C:\VS\2022\Community\MSBuild.exe").as_deref(), Some(r"C:\VS\2022\Community | MSBuild.exe"));
        assert_eq!(made(r"C:\Python3.14\python.exe").as_deref(), Some(r"C:\Python3.14 | python.exe"));
        assert_eq!(made(r"D:\1.2.3\tool.exe").as_deref(), Some(r"D:\1.2.3 | tool.exe"));
        assert_eq!(made(r"D:\tool.exe").as_deref(), Some(r"D: | tool.exe"));
        assert_eq!(made(r"D:\notes.txt"), None);
        assert_eq!(made("tool.exe"), None);
        // What was made also matches the file it was made from.
        for path in [r"C:\a\1.2.3\x\b.exe", r"D:\tool.exe", r"D:\1.2.3\tool.exe", r"\\server\share\2.0.1\b.exe"] {
            assert!(Rules::new(&[program_for(path).expect("rule")]).matches(path), "{path}");
        }
    }

    #[test]
    fn comparing_rules_ignores_order_and_case() {
        let (a, b) = (program(r"C:\A", "a.exe"), program(r"C:\B", "b.exe"));
        let both = Rules::new(&[a.clone(), b.clone()]);
        assert!(Rules::new(&[program(r"c:\a\", "A.EXE")]).all_in(&both));
        assert!(both.all_in(&Rules::new(&[b.clone(), a])));
        assert!(!both.all_in(&Rules::new(&[b])));
    }
}
