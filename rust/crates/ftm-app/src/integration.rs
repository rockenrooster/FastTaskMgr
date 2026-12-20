//! Windows integration: whether this copy is the installed one, and the Task Manager
//! redirect (Ctrl+Shift+Esc and every other way of starting Task Manager open this app).
//!
//! Only one program can hold the redirect. When the .NET FastTaskMgr (or any other tool)
//! holds it, this app leaves it alone and says which program has it.

use std::path::Path;

use ftm_core::settings::dev_instance;
use ftm_core::win::registry::{Hive, RegKey, View};
use ftm_core::win::shell::{KnownFolder, is_administrator, known_folder};
use ftm_core::win::{contains_folded, eq_ignore_case, fold_case, tasks};
use ftm_core::{Error, PRODUCT_ID, PRODUCT_NAME, Result, errlog, proc, startup};

use crate::app::{app, run_task};

const TASK_MANAGER_IFEO_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe";

/// The installer registers the app under its file name, FastTaskMgrRust.exe (the .NET app's
/// entry is FastTaskMgr.exe).
fn app_paths_key() -> String {
    format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{PRODUCT_ID}.exe")
}

/// Where the installer put the app, if it is installed.
pub fn installed_path() -> Option<String> {
    RegKey::open(Hive::LocalMachine, &app_paths_key(), View::Bits64, false).and_then(|key| key.get_string(""))
}

pub fn paths_equal(left: &str, right: &str) -> bool {
    let normalize = |path: &str| {
        let trimmed = path.trim().trim_matches('"');
        std::path::absolute(trimmed).map_or_else(|_| trimmed.to_string(), |full| full.to_string_lossy().into_owned())
    };
    !left.trim().is_empty() && normalize(left).eq_ignore_ascii_case(&normalize(right))
}

fn quote(path: &str) -> String {
    format!("\"{}\"", path.replace('"', "\\\""))
}

fn debugger_targets(debugger: &str, exe_path: &str) -> bool {
    let expected = quote(exe_path);
    let value = debugger.trim();
    value.eq_ignore_ascii_case(&expected) || value.get(..expected.len() + 1).is_some_and(|start| start.eq_ignore_ascii_case(&format!("{expected} ")))
}

/// The program a Debugger value starts.
fn debugger_program(debugger: &str) -> &str {
    let value = debugger.trim();
    value.strip_prefix('"').and_then(|rest| rest.split_once('"')).map_or(value, |(program, _)| program)
}

/// A redirect to a program that no longer exists, such as one left by an uninstalled copy:
/// Task Manager shortcuts already fail, so taking it over breaks nothing. Only a quoted path
/// counts; an unquoted one with spaces is ambiguous.
fn is_stale(debugger: &str) -> bool {
    let value = debugger.trim();
    value.strip_prefix('"').and_then(|rest| rest.split_once('"')).is_some_and(|(program, _)| !program.is_empty() && matches!(Path::new(program).try_exists(), Ok(false)))
}

pub fn is_task_manager_replaced(exe_path: &str) -> bool {
    RegKey::open(Hive::LocalMachine, TASK_MANAGER_IFEO_KEY, View::Bits64, false)
        .and_then(|key| key.get_string("Debugger"))
        .is_some_and(|debugger| debugger_targets(&debugger, exe_path))
}

/// Points Task Manager at this app, or takes that away. Needs elevation.
pub fn set_task_manager_replacement(exe_path: &str, enabled: bool) -> Result<()> {
    if !enabled {
        let Ok(key) = RegKey::try_open(Hive::LocalMachine, TASK_MANAGER_IFEO_KEY, View::Bits64, true) else {
            // Nothing to undo, or no right to: report only a real refusal.
            return match RegKey::open(Hive::LocalMachine, TASK_MANAGER_IFEO_KEY, View::Bits64, false).and_then(|key| key.get_string("Debugger")) {
                Some(debugger) if debugger_targets(&debugger, exe_path) => Err(Error::win32(5)),
                _ => Ok(()),
            };
        };
        // Only remove our own redirect; another tool's stays.
        if key.get_string("Debugger").is_some_and(|debugger| debugger_targets(&debugger, exe_path)) {
            key.delete_value("Debugger")?;
        }
        return Ok(());
    }

    let key = RegKey::create(Hive::LocalMachine, TASK_MANAGER_IFEO_KEY, View::Bits64)?;
    if let Some(current) = key.get_string("Debugger").filter(|current| !current.trim().is_empty()) {
        if !debugger_targets(&current, exe_path) && !is_stale(&current) {
            return Err(Error::msg(format!(
                "Task Manager shortcuts already open {}.\n\nTurn that off in that program first, then try again.",
                debugger_program(&current)
            )));
        }
    }
    key.set_string("Debugger", &quote(exe_path))
}

// ---- starting with Windows ------------------------------------------------------------

/// Starts the app in the notification area.
pub const TRAY_SWITCH: &str = "--tray";

/// Windows' list of scheduled tasks. Everybody may see which exist, not what is in them.
const TASKS_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Schedule\TaskCache\Tree";

/// The name of the Run entry and of the scheduled task. A development instance has its own.
fn startup_name() -> String {
    dev_instance().map_or_else(|| PRODUCT_ID.to_string(), |name| format!("{PRODUCT_ID}.{name}"))
}

/// Whether this copy starts at sign-in, by either way.
pub fn starts_with_windows(exe_path: &str) -> bool {
    has_run_entry(exe_path) || has_task(exe_path)
}

fn has_run_entry(exe_path: &str) -> bool {
    startup::run_entry(&startup_name()).is_some_and(|command| debugger_targets(&command, exe_path))
}

fn has_task(exe_path: &str) -> bool {
    // Looked up in the registry first: asking the Task Scheduler takes a while.
    let key = RegKey::try_open(Hive::LocalMachine, &format!("{TASKS_KEY}\\{}", startup_name()), View::Bits64, false);
    let missing = key.is_err_and(|error| !error.is_access_denied());
    !missing && tasks::definition(&startup_name()).is_ok_and(|xml| contains_folded(&xml, &fold_case(&escape_xml(exe_path))))
}

/// Starts this copy in the notification area at sign-in, or no longer does. As administrator it
/// takes a scheduled task, because a Run entry would ask for permission at every sign-in. Making
/// the task needs administrator rights itself; without them, or for a copy that is not installed
/// in Program Files, it is a Run entry.
pub fn set_start_with_windows(exe_path: &str, enabled: bool, as_admin: bool) -> Result<()> {
    let name = startup_name();
    if enabled && as_admin {
        if has_task(exe_path) {
            return startup::set_run_entry(&name, None);
        }
        if is_administrator() && is_in_program_files(exe_path) {
            let user = proc::own_user_sid().ok_or_else(|| Error::msg("Could not read your account."))?;
            tasks::register(&name, &task_definition(exe_path, &user))?;
            return startup::set_run_entry(&name, None);
        }
    } else if has_task(exe_path) {
        tasks::delete(&name)?;
    }
    startup::set_run_entry(&name, enabled.then(|| format!("{} {TRAY_SWITCH}", quote(exe_path))).as_deref())
}

/// Turns a Run entry into the scheduled task once the app runs as administrator, so that only
/// the first sign-in after "Always start as admin" was turned on asks for permission.
pub fn finish_start_with_windows() {
    let exe_path = app().exe_path.clone();
    if app().settings.borrow().always_start_as_admin && is_administrator() {
        run_task(
            move || {
                if is_in_program_files(&exe_path)
                    && has_run_entry(&exe_path)
                    && let Err(error) = set_start_with_windows(&exe_path, true, true)
                {
                    errlog::write("Start with Windows", &error.message);
                }
            },
            |()| {},
        );
    }
}

/// Whether only administrators can replace this file. A task that starts any other file as
/// administrator would let every program that can write to its folder become one.
fn is_in_program_files(exe_path: &str) -> bool {
    let installed_here = installed_path().is_some_and(|path| paths_equal(&path, exe_path));
    installed_here && known_folder(KnownFolder::ProgramFiles).is_some_and(|folder| is_below(exe_path, &folder))
}

fn is_below(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches('\\');
    path.get(..folder.len()).is_some_and(|start| eq_ignore_case(start, folder)) && path[folder.len()..].starts_with('\\') && !path.contains(r"\..")
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Four defaults have to go: Windows stops a task after three days, does not start it on battery
/// and stops it there, and runs it below normal priority.
fn task_definition(exe_path: &str, user: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts {PRODUCT_NAME} in the notification area as administrator.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>"{exe}"</Command><Arguments>{TRAY_SWITCH}</Arguments></Exec></Actions>
</Task>"#,
        exe = escape_xml(exe_path)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_program_files_is_safe_to_start_as_administrator_from() {
        let folder = r"C:\Program Files";
        assert!(is_below(r"C:\Program Files\FastTaskMgr Rust\FastTaskMgrRust.exe", folder));
        assert!(is_below(r"c:\program files\x.exe", r"C:\Program Files\"));
        assert!(!is_below(r"C:\Program Files (x86)\x.exe", folder));
        assert!(!is_below(r"C:\Users\me\Downloads\FastTaskMgrRust.exe", folder));
        assert!(!is_below(r"C:\Program Files\..\Users\me\x.exe", folder));
        // This test program is not installed there.
        assert!(!is_in_program_files(&std::env::current_exe().expect("exe").to_string_lossy()));
    }

    #[test]
    fn the_task_names_the_program_and_drops_the_defaults() {
        let xml = task_definition(r"C:\Program Files\A & B\app.exe", "S-1-5-21-1-2-3-1001");
        assert!(xml.contains(r#"<Command>"C:\Program Files\A &amp; B\app.exe"</Command><Arguments>--tray</Arguments>"#), "{xml}");
        assert_eq!(xml.matches("<UserId>S-1-5-21-1-2-3-1001</UserId>").count(), 2);
        for setting in ["<ExecutionTimeLimit>PT0S<", "<DisallowStartIfOnBatteries>false<", "<StopIfGoingOnBatteries>false<", "<Priority>5<", "<RunLevel>HighestAvailable<"] {
            assert!(xml.contains(setting), "{setting}");
        }
        // The Task Scheduler itself has the last word.
        let own = task_definition(r"C:\Program Files\FastTaskMgr Rust\FastTaskMgrRust.exe", &proc::own_user_sid().expect("sid"));
        assert_eq!(tasks::validate(&own), Ok(()));
        assert!(tasks::validate(&own.replace("PT0S", "soon")).is_err());
    }

    #[test]
    fn only_an_administrator_can_make_the_task() {
        let name = format!("{PRODUCT_ID} test {}", std::process::id());
        let exe = r"C:\Program Files\No Such Folder\FastTaskMgrRust.exe";
        let made = tasks::register(&name, &task_definition(exe, &proc::own_user_sid().expect("sid")));
        if is_administrator() {
            assert_eq!(made, Ok(()));
            let xml = tasks::definition(&name);
            tasks::delete(&name).expect("delete");
            assert!(xml.is_ok_and(|xml| xml.contains(exe) && xml.contains("HighestAvailable")));
        } else {
            assert!(made.is_err_and(|error| error.is_access_denied()));
        }
    }

    #[test]
    fn a_run_entry_of_another_copy_is_not_this_one() {
        assert!(debugger_targets(r#""C:\Tools\FastTaskMgrRust.exe" --tray"#, r"c:\tools\fasttaskmgrrust.exe"));
        assert!(!debugger_targets(r#""C:\Old\FastTaskMgrRust.exe" --tray"#, r"C:\Tools\FastTaskMgrRust.exe"));
        assert!(!starts_with_windows(r"C:\No Such Folder\FastTaskMgrRust.exe"));
    }

    #[test]
    fn debugger_values_are_matched_exactly() {
        let exe = r"C:\Program Files\FastTaskMgr\FastTaskMgr.exe";
        assert!(debugger_targets(r#""C:\Program Files\FastTaskMgr\FastTaskMgr.exe""#, exe));
        assert!(debugger_targets(r#"  "c:\program files\fasttaskmgr\FASTTASKMGR.EXE" /x"#, exe));
        assert!(!debugger_targets(r#""C:\Program Files\FastTaskMgr\FastTaskMgr.exe.old""#, exe));
        assert!(!debugger_targets(r"C:\Program Files\FastTaskMgr\FastTaskMgr.exe", exe));
        assert!(!debugger_targets(r#""C:\Tools\procexp64.exe""#, exe));
        assert!(!debugger_targets("", exe));
    }

    #[test]
    fn only_a_redirect_to_a_missing_program_counts_as_stale() {
        assert!(is_stale(r#""C:\No Such Folder\FastTaskMgr.exe""#));
        assert!(is_stale(r#" "C:\No Such Folder\FastTaskMgr.exe" /x"#));
        let this_exe = std::env::current_exe().expect("exe");
        assert!(!is_stale(&quote(&this_exe.to_string_lossy())));
        // Unquoted: Windows could read it as more than one path, so it is left alone.
        assert!(!is_stale(r"C:\No Such Folder\tool.exe"));
        assert!(!is_stale(r#""""#));
        assert!(!is_stale(""));
    }

    #[test]
    fn the_program_holding_the_redirect_is_named() {
        assert_eq!(debugger_program(r#" "C:\Program Files\FastTaskMgr\FastTaskMgr.exe" /x"#), r"C:\Program Files\FastTaskMgr\FastTaskMgr.exe");
        assert_eq!(debugger_program(r"C:\Tools\procexp64.exe"), r"C:\Tools\procexp64.exe");
    }

    #[test]
    fn the_install_is_found_under_this_apps_file_name() {
        assert!(app_paths_key().ends_with(r"\App Paths\FastTaskMgrRust.exe"));
    }

    #[test]
    fn paths_compare_without_case_or_quotes() {
        assert!(paths_equal(r#""C:\Program Files\App\app.exe""#, r"c:\program files\app\APP.EXE"));
        assert!(!paths_equal("", r"C:\x.exe"));
        assert!(!paths_equal(r"C:\a.exe", r"C:\b.exe"));
    }
}
