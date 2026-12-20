//! Which programs to suggest for the background cores: those known for long work that nobody
//! waits for in front of the screen, and others that use the processor without showing a window.

use serde::{Deserialize, Serialize};

use super::rules::is_refused;
use super::tree::{Node, Tree, Window};
use super::{Rules, program_for};

/// Why a program is suggested.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Kind {
    Agent,
    Build,
    Backup,
    Job,
    /// Runs as a Windows service.
    Service,
    /// Has a window, but hides it.
    Hidden,
    /// Has no window at all.
    Windowless,
}

impl Kind {
    pub fn text(self) -> &'static str {
        match self {
            Kind::Agent => "AI agent",
            Kind::Build => "Build tool",
            Kind::Backup => "Backup or sync",
            Kind::Job => "Long job",
            Kind::Service => "Service",
            Kind::Hidden => "Window hidden",
            Kind::Windowless => "No window",
        }
    }

    /// Known for such work, rather than only seen without a window.
    pub fn is_known(self) -> bool {
        matches!(self, Kind::Agent | Kind::Build | Kind::Backup | Kind::Job)
    }
}

const KNOWN: [(Kind, &[&str]); 4] = [
    (
        Kind::Agent,
        &[
            "aider.exe", "amp.exe", "claude.exe", "codex.exe", "copilot.exe", "crush.exe", "cursor-agent.exe", "gemini.exe", "goose.exe", "goosed.exe", "opencode-cli.exe",
            "opencode-pty.exe", "opencode.exe",
        ],
    ),
    (
        Kind::Backup,
        &[
            "bzbui.exe", "bzserv.exe", "bztransmit.exe", "crashplanservice.exe", "dropbox.exe", "duplicati.commandline.exe", "duplicati.server.exe", "duplicati.windowsservice.exe",
            "googledrivefs.exe", "kopia.exe", "macriumservice.exe", "megasync.exe", "nextcloud.exe", "onedrive.exe", "onedrive.sync.service.exe", "rclone.exe", "resilio sync.exe",
            "restic.exe", "syncthing.exe", "urbackupclientbackend.exe", "veeam.endpoint.service.exe", "veeam.endpoint.tray.exe", "veeamagent.exe",
        ],
    ),
    (
        Kind::Job,
        &["7z.exe", "boinc.exe", "fahclient.exe", "ffmpeg.exe", "handbrakecli.exe", "nzbget.exe", "plex transcoder.exe", "sabnzbd.exe"],
    ),
    (
        Kind::Build,
        &[
            "bazel.exe", "buck2.exe", "cargo.exe", "cc1.exe", "cc1plus.exe", "ccache.exe", "cl.exe", "clang-cl.exe", "clang.exe", "cmake.exe", "g++.exe", "gcc.exe", "go.exe", "link.exe",
            "make.exe", "mingw32-make.exe", "msbuild.exe", "ninja.exe", "rustc.exe", "sccache.exe", "shadercompileworker.exe", "unityshadercompiler.exe", "unrealbuildtool.exe",
            "vbcscompiler.exe",
        ],
    ),
];

/// Where a person types commands, and what only wraps another program. What is started from
/// them stands for itself.
const SHELLS: [&str; 18] = [
    "bash.exe", "cmd.exe", "conhost.exe", "dllhost.exe", "fish.exe", "nssm.exe", "nu.exe", "openconsole.exe", "powershell.exe", "pwsh.exe", "rundll32.exe", "sh.exe", "srvany.exe", "taskhostw.exe",
    "winsw.exe", "wmiprvse.exe", "wsl.exe", "zsh.exe",
];

/// Never suggested, whatever they use. Runtimes run all sorts of programs under one name.
/// Launchers would pass the limit on to games. Browsers keep a copy without a window running.
/// The rest has to react at once: input, sound, display and remote control; and anti-cheat
/// software is best left alone.
const UNSUITABLE: [&str; 36] = [
    "brave.exe", "chrome.exe", "firefox.exe", "msedge.exe", "opera.exe", "vivaldi.exe",
    "cscript.exe", "dotnet.exe", "electron.exe", "java.exe", "javaw.exe", "msedgewebview2.exe", "node.exe", "perl.exe", "python.exe", "pythonw.exe", "ruby.exe", "wscript.exe",
    "battle.net.exe", "eadesktop.exe", "epicgameslauncher.exe", "galaxyclient.exe", "gamingservices.exe", "gamingservicesnet.exe", "riotclientservices.exe", "steam.exe", "steamservice.exe",
    "steamwebhelper.exe", "ubisoftconnect.exe", "upc.exe", "audiodg.exe", "obs64.exe", "rtss.exe", "vgc.exe", "vgtray.exe", "icue.exe",
];
const UNSUITABLE_STARTS: [&str; 29] = [
    "amd", "anydesk", "atie", "auep", "autohotkey", "beservice", "corsair", "displayfusion", "easyanticheat", "faceit", "gameinput", "lghub", "logi", "msiafterburner", "nahimic", "nvcontainer",
    "nvdisplay", "nvidia", "parsec", "powertoys", "radeon", "razer", "roccat", "rtkaud", "rustdesk", "steelseries", "sunshine", "teamviewer", "voicemeeter",
];

/// What a program of this name and place is known for. Names are in lower case.
pub(super) fn known_kind(name: &str, path: &str) -> Option<Kind> {
    let kind = KNOWN.iter().find(|(_, names)| names.contains(&name)).map(|(kind, _)| *kind)?;
    // The Claude and Copilot apps, which are all window, have the names of the agents.
    let path = path.to_lowercase();
    let is_app = matches!(name, "claude.exe" | "copilot.exe") && (path.contains(r"\windowsapps\") || path.contains(r"\anthropicclaude\"));
    (!is_app).then_some(kind)
}

fn is_suitable(name: &str) -> bool {
    !UNSUITABLE.contains(&name) && !UNSUITABLE_STARTS.iter().any(|start| name.starts_with(start)) && !is_refused(name)
}

fn is_part_of_windows(path: &str) -> bool {
    let path = path.to_lowercase();
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()).to_lowercase();
    path.starts_with(&format!(r"{windows}\")) || path.contains(r"\windows defender\")
}

/// The program to list for the work of a process, as its place in the tree, and what it is.
/// `None` for programs with a window, for Windows itself, and for what belongs to them.
///
/// A compiler's work counts for the build tool that started it, and that for the agent that
/// started the build: listing the first in the line covers the others.
pub(super) fn responsible(tree: &Tree, index: usize, rules: &Rules, path: &mut dyn FnMut(&Node) -> Option<String>) -> Option<(usize, Kind)> {
    let mut line = vec![index];
    while let Some(parent) = tree.parent(line[line.len() - 1]).filter(|parent| !is_refused(&tree.node(*parent).name) && !line.contains(parent)) {
        line.push(parent);
    }

    // Already listed, then known, agents before others; the one furthest up in each case.
    let mut known = None;
    for index in line.iter().rev().copied() {
        let node = tree.node(index);
        let listed = rules.has_name(&node.name);
        if !listed && !KNOWN.iter().any(|(_, names)| names.contains(&node.name.as_str())) {
            continue;
        }
        let Some(path) = path(node) else {
            continue;
        };
        let kind = known_kind(&node.name, &path);
        if listed && rules.matches(&path) {
            return Some((index, kind.unwrap_or_else(|| seen_as(node))));
        }
        if let Some(kind) = kind.filter(|kind| known.is_none_or(|(_, best)| *kind == Kind::Agent && best != Kind::Agent)) {
            known = Some((index, kind));
        }
    }
    if known.is_some() {
        return known;
    }

    // Otherwise the first in the line below a shell. What a program with a window has started is
    // part of that program, and so is what leads to a window.
    let mut first = None;
    for index in line {
        let node = tree.node(index);
        if SHELLS.contains(&node.name.as_str()) {
            break;
        }
        if node.leads_to_window {
            return None;
        }
        first = Some(index);
    }
    let first = first?;
    let node = tree.node(first);
    // By name first: anti-cheat software is not even opened to look up its path. And a rule is
    // about every copy of a program, so none of them may have a window.
    let suitable = is_suitable(&node.name) && !tree.shows_window(&node.name) && path(node).is_some_and(|path| !is_part_of_windows(&path));
    suitable.then(|| (first, seen_as(node)))
}

fn seen_as(node: &Node) -> Kind {
    match node.window {
        _ if node.session == 0 => Kind::Service,
        Window::None => Kind::Windowless,
        Window::Hidden | Window::Visible => Kind::Hidden,
    }
}

/// Whether a rule can be made for this file and would not limit the whole PC.
pub(super) fn can_be_listed(path: &str) -> bool {
    program_for(path).is_some_and(|program| !is_refused(&program.exe))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Program;

    /// name, parent, window, session; the path is the name in a folder of its own.
    fn tree(processes: &[(&str, Option<usize>, Window, u32)]) -> Tree {
        Tree::made_of(processes.iter().map(|(name, parent, window, session)| (name.to_string(), *parent, *window, *session)).collect())
    }

    fn responsible_for(tree: &Tree, index: usize, rules: &Rules) -> Option<(String, Kind)> {
        let mut path = |node: &Node| Some(format!(r"C:\Apps\{}\{}", node.name.trim_end_matches(".exe"), node.name));
        responsible(tree, index, rules, &mut path).map(|(index, kind)| (tree.node(index).name.clone(), kind))
    }

    use Window::{Hidden, None as NoWindow, Visible};

    #[test]
    fn work_counts_for_the_agent_that_started_it() {
        let tree = tree(&[
            ("explorer.exe", None, Visible, 1),
            ("app.exe", Some(0), Visible, 1),
            ("claude.exe", Some(1), NoWindow, 1),
            ("claude.exe", Some(2), NoWindow, 1),
            ("bash.exe", Some(3), NoWindow, 1),
            ("cargo.exe", Some(4), NoWindow, 1),
            ("rustc.exe", Some(5), NoWindow, 1),
        ]);
        for index in 2..=6 {
            let node = tree.node(index).name.clone();
            assert_eq!(responsible_for(&tree, index, &Rules::default()), Some(("claude.exe".into(), Kind::Agent)), "{node}");
        }
        let first = responsible(&tree, 6, &Rules::default(), &mut |_| Some(r"C:\x\claude-code\claude.exe".into())).map(|(index, _)| index);
        assert_eq!(first, Some(2), "the first agent in the line covers the second");
        assert_eq!(responsible_for(&tree, 1, &Rules::default()), None, "the app around it has a window");
        assert_eq!(responsible_for(&tree, 0, &Rules::default()), None);
    }

    #[test]
    fn a_build_from_a_prompt_counts_for_the_build_tool() {
        let tree = tree(&[("terminal.exe", None, Visible, 1), ("pwsh.exe", Some(0), NoWindow, 1), ("cargo.exe", Some(1), NoWindow, 1), ("rustc.exe", Some(2), NoWindow, 1), ("crunch.exe", Some(1), NoWindow, 1)]);
        assert_eq!(responsible_for(&tree, 3, &Rules::default()), Some(("cargo.exe".into(), Kind::Build)));
        assert_eq!(responsible_for(&tree, 4, &Rules::default()), Some(("crunch.exe".into(), Kind::Windowless)));
        assert_eq!(responsible_for(&tree, 1, &Rules::default()), None, "not the shell itself");
    }

    #[test]
    fn a_listed_program_answers_for_all_it_starts() {
        let tree = tree(&[("terminal.exe", None, Visible, 1), ("pwsh.exe", Some(0), NoWindow, 1), ("claude.exe", Some(1), NoWindow, 1), ("cargo.exe", Some(2), NoWindow, 1)]);
        let rules = Rules::new(&[Program { folder: r"C:\Apps\terminal".into(), exe: "terminal.exe".into() }]);
        for index in 0..=3 {
            assert_eq!(responsible_for(&tree, index, &rules).map(|(name, _)| name).as_deref(), Some("terminal.exe"));
        }
    }

    #[test]
    fn parts_of_a_program_with_a_window_are_not_suggested() {
        let tree = tree(&[
            ("browser.exe", None, Visible, 1),
            ("browser.exe", Some(0), NoWindow, 1), // a tab
            ("helper.exe", Some(1), NoWindow, 1),
            ("starter.exe", None, NoWindow, 1), // its child has the window
            ("game.exe", Some(3), Visible, 1),
        ]);
        for index in 0..5 {
            assert_eq!(responsible_for(&tree, index, &Rules::default()), None, "{index}");
        }
    }

    #[test]
    fn a_copy_without_a_window_is_not_suggested_either() {
        let tree = tree(&[("player.exe", None, Visible, 1), ("player.exe", None, NoWindow, 1), ("other.exe", None, NoWindow, 1)]);
        assert_eq!(responsible_for(&tree, 1, &Rules::default()), None);
        assert!(responsible_for(&tree, 2, &Rules::default()).is_some());
    }

    #[test]
    fn services_and_hidden_programs_are_told_apart() {
        let tree = tree(&[
            ("services.exe", None, NoWindow, 0),
            ("media.exe", Some(0), NoWindow, 0),
            ("nssm.exe", Some(0), NoWindow, 0),
            ("wrapped.exe", Some(2), NoWindow, 0),
            ("bzserv.exe", Some(0), NoWindow, 0),
            ("bztransmit.exe", Some(4), NoWindow, 0),
            ("tray.exe", None, Hidden, 1),
            ("worker.exe", Some(6), NoWindow, 1),
        ]);
        let of = |index: usize| responsible_for(&tree, index, &Rules::default());
        assert_eq!(of(1), Some(("media.exe".into(), Kind::Service)));
        assert_eq!(of(3), Some(("wrapped.exe".into(), Kind::Service)), "not the wrapper, which runs others too");
        assert_eq!(of(5), Some(("bzserv.exe".into(), Kind::Backup)));
        assert_eq!(of(7), Some(("tray.exe".into(), Kind::Hidden)));
        assert_eq!((of(0), of(2)), (None, None));
    }

    #[test]
    fn what_must_react_at_once_is_not_suggested() {
        for name in ["steam.exe", "chrome.exe", "java.exe", "AutoHotkey64.exe", "RadeonSoftware.exe", "EasyAntiCheat_EOS.exe", "logi_lamparray_service.AMD64.exe", "explorer.exe", "FastTaskMgrRust.exe"] {
            assert!(!is_suitable(&name.to_lowercase()), "{name}");
        }
        assert!(is_suitable("sync.exe"));
        let windows = std::env::var("SystemRoot").expect("SystemRoot");
        assert!(is_part_of_windows(&format!(r"{windows}\system32\SearchIndexer.exe")));
        assert!(is_part_of_windows(r"C:\ProgramData\Microsoft\Windows Defender\Platform\4.18\MsMpEng.exe"));
        assert!(!is_part_of_windows(r"C:\Program Files\Windows Tool\tool.exe"));
    }

    #[test]
    fn anti_cheat_software_is_not_opened() {
        let tree = tree(&[("easyanticheat_eos.exe", None, NoWindow, 0), ("vgc.exe", None, NoWindow, 0), ("game.exe", None, Visible, 1)]);
        for index in 0..3 {
            let found = responsible(&tree, index, &Rules::default(), &mut |node| panic!("{} was opened", node.name));
            assert_eq!(found, None);
        }
    }

    #[test]
    fn the_claude_app_is_not_its_agent() {
        assert_eq!(known_kind("claude.exe", r"C:\Users\me\AppData\Roaming\Claude\claude-code\2.1.353\claude.exe"), Some(Kind::Agent));
        assert_eq!(known_kind("claude.exe", r"C:\Users\me\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\bin\claude.exe"), Some(Kind::Agent));
        assert_eq!(known_kind("claude.exe", r"C:\Program Files\WindowsApps\Claude_1.0.0.0_x64__x\app\Claude.exe"), None);
        assert_eq!(known_kind("codex.exe", r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1.2.0_x64__x\app\resources\codex.exe"), Some(Kind::Agent));
        assert_eq!(known_kind("notepad.exe", r"C:\Windows\notepad.exe"), None);
    }

    #[test]
    fn the_lists_are_in_lower_case_and_sensible() {
        let names = KNOWN.iter().flat_map(|(_, names)| names.iter()).chain(&SHELLS).chain(&UNSUITABLE).chain(&UNSUITABLE_STARTS);
        for name in names {
            assert_eq!(*name, name.to_lowercase());
        }
        for (_, names) in KNOWN {
            assert!(names.iter().all(|name| !is_refused(name) && !SHELLS.contains(name) && !UNSUITABLE.contains(name)));
        }
        assert!(can_be_listed(r"C:\a\b.exe") && !can_be_listed(r"C:\Windows\explorer.exe"));
    }
}
