//! Startup apps: the Run keys, startup folders and packaged app startup tasks that Windows
//! Task Manager shows. Run and startup-folder state lives in Explorer\StartupApproved, the
//! same values Task Manager and Settings read and write.

pub mod packaged;

use std::collections::HashMap;
use std::path::Path;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GetSystemTimeAsFileTime, GetWindowsDirectoryW};

use crate::win::registry::{Hive, RegKey, TYPE_BINARY, View};
use crate::win::shell::{KnownFolder, known_folder, resolve_shortcut};
use crate::win::version::{self, VersionStrings};
use crate::win::{cmp_ignore_case, from_wide_nul};
use crate::{Error, Result};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const WOW64_RUN_KEY: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED_ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
// Older FastTaskMgr versions disabled entries by moving Run values here or renaming files.
const LEGACY_DISABLED_ROOT: &str = r"Software\FastTaskMgr\DisabledStartup";
const LEGACY_DISABLED_SUFFIX: &str = ".disabled";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StartupItemKind {
    Registry,
    StartupFolder,
    /// A packaged (MSIX/Store) app's startup task.
    Package,
}

/// Whose Run key or startup folder an entry comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StartupScope {
    CurrentUser,
    LocalMachine,
    /// The 32-bit (WOW6432Node) HKLM Run key.
    LocalMachine32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupItem {
    /// The program's file description, as Task Manager shows it, or the entry's own name
    /// when there is none.
    pub name: String,
    pub publisher: String,
    pub enabled: bool,
    pub command: String,
    pub source: String,
    pub file_path: Option<String>,
    pub kind: StartupItemKind,
    pub scope: StartupScope,
    /// The Run value name or startup file name, which is also its value name under
    /// Explorer\StartupApproved; for a packaged app, its "{package family}\{task id}" state key.
    pub entry_name: String,
    /// Disabled by an older FastTaskMgr, which moved the Run value or renamed the file to
    /// *.disabled; enabling puts it back.
    pub moved_by_fasttaskmgr: bool,
}

#[derive(Default)]
pub struct StartupRepository {
    // Names and publishers come from version resources read off disk; keep them between refreshes.
    version_strings: HashMap<String, VersionStrings>,
    packages: packaged::PackagedStartupTasks,
}

impl StartupRepository {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every startup entry, sorted by name.
    pub fn list(&mut self) -> Vec<StartupItem> {
        let mut items = Vec::new();
        self.add_run_items(&mut items, StartupScope::CurrentUser);
        self.add_run_items(&mut items, StartupScope::LocalMachine);
        self.add_run_items(&mut items, StartupScope::LocalMachine32);
        self.add_legacy_run_items(&mut items, StartupScope::CurrentUser);
        self.add_legacy_run_items(&mut items, StartupScope::LocalMachine);
        self.add_startup_folder_items(&mut items, StartupScope::CurrentUser);
        self.add_startup_folder_items(&mut items, StartupScope::LocalMachine);
        self.packages.add_items(&mut items);
        items.sort_by(|a, b| cmp_ignore_case(&a.name, &b.name));
        items
    }

    fn add_run_items(&mut self, items: &mut Vec<StartupItem>, scope: StartupScope) {
        let Some(run) = open_run_key(scope, false) else {
            return;
        };

        let approved = open_approved_key(StartupItemKind::Registry, scope);
        let source = match scope {
            StartupScope::CurrentUser => format!("HKCU\\{RUN_KEY}"),
            StartupScope::LocalMachine => format!("HKLM\\{RUN_KEY}"),
            StartupScope::LocalMachine32 => format!("HKLM\\{WOW64_RUN_KEY}"),
        };
        for name in run.value_names() {
            let enabled = is_approved(approved.as_ref(), &name);
            self.add_registry_item(items, &run, &name, enabled, &source, scope, false);
        }
    }

    fn add_legacy_run_items(&mut self, items: &mut Vec<StartupItem>, scope: StartupScope) {
        let sub_key = legacy_run_key(scope);
        let Some(key) = RegKey::open(Hive::CurrentUser, &sub_key, View::Default, false) else {
            return;
        };

        for name in key.value_names() {
            self.add_registry_item(items, &key, &name, false, &format!("HKCU\\{sub_key}"), scope, true);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_registry_item(&mut self, items: &mut Vec<StartupItem>, key: &RegKey, name: &str, enabled: bool, source: &str, scope: StartupScope, moved: bool) {
        let command = key.get_string(name).unwrap_or_default();
        let path = program_path(extract_executable_path(&command));
        let (display_name, publisher) = self.describe(path.as_deref(), name);
        items.push(StartupItem {
            name: display_name,
            publisher,
            enabled,
            command,
            source: source.to_string(),
            file_path: path,
            kind: StartupItemKind::Registry,
            scope,
            entry_name: name.to_string(),
            moved_by_fasttaskmgr: moved,
        });
    }

    fn add_startup_folder_items(&mut self, items: &mut Vec<StartupItem>, scope: StartupScope) {
        let current_user = scope == StartupScope::CurrentUser;
        let Some(folder) = known_folder(if current_user { KnownFolder::Startup } else { KnownFolder::CommonStartup }) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&folder) else {
            return;
        };

        let approved = open_approved_key(StartupItemKind::StartupFolder, scope);
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let Ok(file_name) = entry.file_name().into_string() else {
                continue;
            };
            if file_name.eq_ignore_ascii_case("desktop.ini") {
                continue; // folder display settings, never launched
            }

            let path = format!("{}\\{file_name}", folder.trim_end_matches('\\'));
            let moved = ends_with_ignore_case(&file_name, LEGACY_DISABLED_SUFFIX);
            let entry_name = if moved { file_name[..file_name.len() - LEGACY_DISABLED_SUFFIX.len()].to_string() } else { file_name.clone() };
            let own_name = file_stem(&entry_name).to_string();
            // A shortcut is named after its target, as in Task Manager.
            let (display_name, publisher) = if moved {
                (own_name.clone(), self.describe(Some(&path), &own_name).1)
            } else if ends_with_ignore_case(&entry_name, ".lnk") {
                self.describe(resolve_shortcut(&path).as_deref(), &own_name)
            } else {
                self.describe(Some(&path), &own_name)
            };

            items.push(StartupItem {
                name: display_name,
                publisher,
                enabled: !moved && is_approved(approved.as_ref(), &entry_name),
                command: path.clone(),
                source: if current_user { "Startup folder".into() } else { "Common startup folder".into() },
                file_path: Some(path),
                kind: StartupItemKind::StartupFolder,
                scope,
                entry_name,
                moved_by_fasttaskmgr: moved,
            });
        }
    }

    // Task Manager names an entry after its program: the file description, else the file
    // name. Entries whose program is missing keep their own name.
    fn describe(&mut self, program_path: Option<&str>, own_name: &str) -> (String, String) {
        let Some(path) = program_path.filter(|path| !path.trim().is_empty() && Path::new(path).is_file()) else {
            return (own_name.to_string(), String::new()); // not cached: the program may be installed later
        };

        let strings = self.version_strings.entry(path.to_lowercase()).or_insert_with(|| version::read(path));
        let name = if strings.description.is_empty() { file_name(path).to_string() } else { strings.description.clone() };
        (name, strings.company.clone())
    }
}

/// Enables or disables an entry the way Task Manager and Settings do.
pub fn set_enabled(item: &StartupItem, enabled: bool) -> Result<()> {
    if item.kind == StartupItemKind::Package {
        return packaged::set_enabled(item, enabled);
    }

    if !item.moved_by_fasttaskmgr {
        return write_approved_state(item, enabled);
    }

    if !enabled {
        return Ok(()); // already disabled
    }

    if item.kind == StartupItemKind::StartupFolder {
        restore_renamed_file(item)?;
    } else {
        restore_moved_value(item)?;
    }

    // Windows may still hold its own "disabled" flag from before the move.
    write_approved_state(item, true)
}

// HKLM is opened per view: the 64-bit and 32-bit (WOW6432Node) Run keys are separate lists.
fn open_run_key(scope: StartupScope, create: bool) -> Option<RegKey> {
    let (hive, view) = match scope {
        StartupScope::CurrentUser => (Hive::CurrentUser, View::Bits64),
        StartupScope::LocalMachine => (Hive::LocalMachine, View::Bits64),
        StartupScope::LocalMachine32 => (Hive::LocalMachine, View::Bits32),
    };
    if create { RegKey::create(hive, RUN_KEY, view).ok() } else { RegKey::open(hive, RUN_KEY, view, false) }
}

fn approved_hive(scope: StartupScope) -> Hive {
    if scope == StartupScope::CurrentUser { Hive::CurrentUser } else { Hive::LocalMachine }
}

// StartupApproved\Run32 holds the state of the WOW6432Node Run key.
fn approved_sub_key(kind: StartupItemKind, scope: StartupScope) -> String {
    let leaf = match kind {
        StartupItemKind::StartupFolder => "StartupFolder",
        _ if scope == StartupScope::LocalMachine32 => "Run32",
        _ => "Run",
    };
    format!("{APPROVED_ROOT}\\{leaf}")
}

fn open_approved_key(kind: StartupItemKind, scope: StartupScope) -> Option<RegKey> {
    RegKey::open(approved_hive(scope), &approved_sub_key(kind, scope), View::Bits64, false)
}

// Each value is a flags DWORD whose low bit means disabled, then the FILETIME it was
// disabled. No value means enabled.
fn is_approved(approved: Option<&RegKey>, name: &str) -> bool {
    !matches!(approved.and_then(|key| key.get_raw(name)), Some((TYPE_BINARY, data)) if is_disabled_state(&data))
}

fn is_disabled_state(data: &[u8]) -> bool {
    data.first().is_some_and(|flags| flags & 1 != 0)
}

/// The StartupApproved value for the wanted state, keeping any other flag bits already set.
/// Task Manager writes 2 (enabled) or 3 (disabled) followed by the time it was disabled.
fn approved_state_value(current: Option<&[u8]>, enabled: bool, now_filetime: u64) -> [u8; 12] {
    let mut flags = current.filter(|data| data.len() >= 4).map_or(0, |data| u32::from_le_bytes([data[0], data[1], data[2], data[3]]) & !1);
    if flags == 0 {
        flags = 2;
    }

    let mut data = [0u8; 12];
    data[..4].copy_from_slice(&(if enabled { flags } else { flags | 1 }).to_le_bytes());
    if !enabled {
        data[4..].copy_from_slice(&now_filetime.to_le_bytes());
    }
    data
}

/// The command of the current user's Run entry of this name, unless the entry is disabled.
pub fn run_entry(name: &str) -> Option<String> {
    let command = open_run_key(StartupScope::CurrentUser, false)?.get_string(name)?;
    is_approved(open_approved_key(StartupItemKind::Registry, StartupScope::CurrentUser).as_ref(), name).then_some(command)
}

/// Adds or replaces the current user's Run entry of this name and enables it; `None` removes it.
pub fn set_run_entry(name: &str, command: Option<&str>) -> Result<()> {
    let (kind, scope) = (StartupItemKind::Registry, StartupScope::CurrentUser);
    if let Some(command) = command {
        open_run_key(scope, true).ok_or_else(|| Error::win32(5))?.set_string(name, command)?;
        return write_approved(kind, scope, name, true);
    }
    if let Ok(key) = RegKey::try_open(Hive::CurrentUser, RUN_KEY, View::Bits64, true) {
        key.delete_value(name)?;
    }
    if let Ok(key) = RegKey::try_open(Hive::CurrentUser, &approved_sub_key(kind, scope), View::Bits64, true) {
        key.delete_value(name)?;
    }
    Ok(())
}

fn write_approved_state(item: &StartupItem, enabled: bool) -> Result<()> {
    write_approved(item.kind, item.scope, &item.entry_name, enabled)
}

fn write_approved(kind: StartupItemKind, scope: StartupScope, name: &str, enabled: bool) -> Result<()> {
    let current = {
        let approved = open_approved_key(kind, scope);
        if is_approved(approved.as_ref(), name) == enabled {
            return Ok(());
        }
        approved.and_then(|key| key.get_raw(name)).filter(|(kind, _)| *kind == TYPE_BINARY).map(|(_, data)| data)
    };

    let mut now = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    let now = ((now.dwHighDateTime as u64) << 32) | now.dwLowDateTime as u64;
    let data = approved_state_value(current.as_deref(), enabled, now);
    RegKey::create(approved_hive(scope), &approved_sub_key(kind, scope), View::Bits64)?.set_raw(name, TYPE_BINARY, &data)
}

fn restore_moved_value(item: &StartupItem) -> Result<()> {
    let Ok(legacy) = RegKey::try_open(Hive::CurrentUser, &legacy_run_key(item.scope), View::Default, true) else {
        return Ok(());
    };
    let Some((kind, data)) = legacy.get_raw(&item.entry_name) else {
        return Ok(());
    };

    let run = open_run_key(item.scope, true).ok_or_else(|| Error::win32(5))?;
    // The app may have registered itself again since; keep its current command then.
    if run.get_raw(&item.entry_name).is_none() {
        run.set_raw(&item.entry_name, kind, &data)?;
    }
    legacy.delete_value(&item.entry_name)
}

fn restore_renamed_file(item: &StartupItem) -> Result<()> {
    let Some(path) = item.file_path.as_deref().map(Path::new).filter(|path| path.is_file()) else {
        return Ok(());
    };
    let Some(folder) = path.parent() else {
        return Ok(());
    };

    let target = folder.join(&item.entry_name);
    if target.exists() {
        return Err(Error::msg(format!("{} already exists in the startup folder.", item.entry_name)));
    }
    std::fs::rename(path, target)?;
    Ok(())
}

fn legacy_run_key(scope: StartupScope) -> String {
    format!("{LEGACY_DISABLED_ROOT}\\{}", if scope == StartupScope::CurrentUser { "HKCU_Run" } else { "HKLM_Run" })
}

/// The program named by a Run command line: the quoted part, else everything up to ".exe",
/// else the first word.
fn extract_executable_path(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        return (end > 0).then(|| rest[..end].to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    match lower.find(".exe") {
        Some(position) => Some(trimmed[..position + 4].to_string()),
        None => trimmed.split(' ').find(|part| !part.is_empty()).map(str::to_string),
    }
}

// A bare program name ("rundll32.exe ...") is looked up where Windows finds it.
fn program_path(path: Option<String>) -> Option<String> {
    let path = path?;
    if path.trim().is_empty() || is_path_rooted(&path) {
        return Some(path);
    }

    for folder in [system_directory(), windows_directory()] {
        let candidate = format!("{}\\{path}", folder.trim_end_matches('\\'));
        if Path::new(&candidate).is_file() {
            return Some(candidate);
        }
    }
    Some(path)
}

fn is_path_rooted(path: &str) -> bool {
    let bytes = path.as_bytes();
    matches!(bytes.first(), Some(b'\\' | b'/')) || (bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic())
}

fn system_directory() -> String {
    let mut buffer = [0u16; 260];
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    from_wide_nul(&buffer[..length.min(buffer.len())])
}

fn windows_directory() -> String {
    let mut buffer = [0u16; 260];
    let length = unsafe { GetWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    from_wide_nul(&buffer[..length.min(buffer.len())])
}

fn ends_with_ignore_case(text: &str, suffix: &str) -> bool {
    text.len() >= suffix.len() && text.is_char_boundary(text.len() - suffix.len()) && text[text.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// The file name without its last extension.
fn file_stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(dot) => &name[..dot],
        None => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, PoisonError};

    /// One test changes the list that another reads twice.
    static RUN_KEY_USE: Mutex<()> = Mutex::new(());

    #[test]
    fn extracts_the_program_from_run_commands() {
        assert_eq!(extract_executable_path(r#""C:\Program Files\App\app.exe" --minimized"#).as_deref(), Some(r"C:\Program Files\App\app.exe"));
        assert_eq!(extract_executable_path(r"C:\Program Files\App\app.EXE /background").as_deref(), Some(r"C:\Program Files\App\app.EXE"));
        assert_eq!(extract_executable_path("rundll32.exe shell32.dll,Control_RunDLL").as_deref(), Some("rundll32.exe"));
        assert_eq!(extract_executable_path("  script.cmd arg").as_deref(), Some("script.cmd"));
        assert_eq!(extract_executable_path(""), None);
        assert_eq!(extract_executable_path("   "), None);
        assert_eq!(extract_executable_path("\"\""), None);
        assert_eq!(extract_executable_path("\"unterminated"), None);
    }

    #[test]
    fn bare_program_names_resolve_to_system_folders() {
        let resolved = program_path(Some("rundll32.exe".into())).expect("path");
        assert!(resolved.to_ascii_lowercase().ends_with(r"\system32\rundll32.exe"), "{resolved}");
        assert_eq!(program_path(Some(r"C:\x\y.exe".into())).as_deref(), Some(r"C:\x\y.exe"));
        assert_eq!(program_path(Some("no-such-program-anywhere.exe".into())).as_deref(), Some("no-such-program-anywhere.exe"));
        assert_eq!(program_path(None), None);
        assert!(is_path_rooted(r"\\server\share") && is_path_rooted("C:relative") && !is_path_rooted("relative.exe"));
    }

    #[test]
    fn startup_approved_values_match_task_manager() {
        const NOW: u64 = 0x01DC_1234_5678_9ABC;
        // No value yet: Task Manager writes 2 to enable, 3 plus the time to disable.
        assert_eq!(approved_state_value(None, true, NOW), [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let disabled = approved_state_value(None, false, NOW);
        assert_eq!(&disabled[..4], [3, 0, 0, 0]);
        assert_eq!(u64::from_le_bytes(disabled[4..].try_into().expect("time")), NOW);
        assert!(is_disabled_state(&disabled));
        assert!(!is_disabled_state(&approved_state_value(Some(&disabled), true, NOW)));
        // Other flag bits survive a toggle.
        let custom = [6u8, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(&approved_state_value(Some(&custom), false, NOW)[..4], [7, 0, 0, 0]);
        assert_eq!(approved_state_value(Some(&custom), true, NOW), [6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // A short or odd value is treated as having no flags.
        assert_eq!(&approved_state_value(Some(&[1]), true, NOW)[..4], [2, 0, 0, 0]);
        assert!(!is_disabled_state(&[]));
    }

    #[test]
    fn a_run_entry_comes_and_goes() {
        let _turn = RUN_KEY_USE.lock().unwrap_or_else(PoisonError::into_inner);
        let name = format!("FastTaskMgrRust.Test{}", std::process::id());
        assert_eq!(run_entry(&name), None);
        set_run_entry(&name, Some(r#""C:\Tools\tool.exe" --tray"#)).expect("add");
        assert_eq!(run_entry(&name).as_deref(), Some(r#""C:\Tools\tool.exe" --tray"#));
        // Turned off on the Startup apps page or in Windows' Settings, and on again here.
        write_approved(StartupItemKind::Registry, StartupScope::CurrentUser, &name, false).expect("disable");
        assert_eq!(run_entry(&name), None);
        set_run_entry(&name, Some("tool.exe")).expect("add again");
        assert_eq!(run_entry(&name).as_deref(), Some("tool.exe"));
        set_run_entry(&name, None).expect("remove");
        set_run_entry(&name, None).expect("nothing left to remove");
        assert_eq!(run_entry(&name), None);
        assert!(open_approved_key(StartupItemKind::Registry, StartupScope::CurrentUser).and_then(|key| key.get_raw(&name)).is_none());
    }

    #[test]
    fn file_name_helpers() {
        assert_eq!(file_stem("Steam.lnk"), "Steam");
        assert_eq!(file_stem("archive.tar.gz"), "archive.tar");
        assert_eq!(file_stem("noext"), "noext");
        assert_eq!(file_name(r"C:\a\b\c.exe"), "c.exe");
        assert!(ends_with_ignore_case("thing.DISABLED", ".disabled"));
        assert!(!ends_with_ignore_case("x", ".disabled"));
    }

    #[test]
    fn listing_is_sorted_and_self_consistent() {
        let _turn = RUN_KEY_USE.lock().unwrap_or_else(PoisonError::into_inner);
        let mut repository = StartupRepository::new();
        let items = repository.list();
        assert!(items.windows(2).all(|pair| cmp_ignore_case(&pair[0].name, &pair[1].name).is_le()));
        for item in &items {
            assert!(!item.name.is_empty(), "{item:?}");
            assert!(!item.entry_name.is_empty());
            assert!(!item.source.is_empty());
            if item.kind == StartupItemKind::Package {
                assert_eq!(item.scope, StartupScope::CurrentUser);
                assert!(item.entry_name.contains('\\'));
            }
        }
        // A second pass uses the caches and returns the same entries.
        assert_eq!(repository.list(), items);
    }
}
