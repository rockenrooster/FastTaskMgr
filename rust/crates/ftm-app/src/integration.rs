//! Windows integration: whether this copy is the installed one, and the Task Manager
//! redirect (Ctrl+Shift+Esc and every other way of starting Task Manager open this app).

use ftm_core::win::registry::{Hive, RegKey, View};
use ftm_core::{Error, Result};

const TASK_MANAGER_IFEO_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe";
const APP_PATHS_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\FastTaskMgr.exe";

/// Where the installer put the app, if it is installed.
pub fn installed_path() -> Option<String> {
    RegKey::open(Hive::LocalMachine, APP_PATHS_KEY, View::Bits64, false).and_then(|key| key.get_string(""))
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
        if !debugger_targets(&current, exe_path) {
            return Err(Error::msg("Task Manager is already redirected by another debugger value."));
        }
    }
    key.set_string("Debugger", &quote(exe_path))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn paths_compare_without_case_or_quotes() {
        assert!(paths_equal(r#""C:\Program Files\App\app.exe""#, r"c:\program files\app\APP.EXE"));
        assert!(!paths_equal("", r"C:\x.exe"));
        assert!(!paths_equal(r"C:\a.exe", r"C:\b.exe"));
    }
}
