//! Startup tasks of packaged (MSIX/Store) apps. Each task's StartupTaskState lives under
//! the user's AppModel\SystemAppData\{family}\{task id} key, which Task Manager and Settings
//! read and write; names, publishers and programs come from the package manifest.

use std::collections::HashMap;
use std::ptr::null_mut;
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows_sys::Win32::Storage::Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily};
use windows_sys::Win32::UI::Shell::SHLoadIndirectString;

use super::{StartupItem, StartupItemKind, StartupScope};
use crate::win::registry::{Hive, RegKey, View};
use crate::win::{from_wide_nul, to_wide};
use crate::xml::{self, Element};
use crate::{Error, Result};

const SYSTEM_APP_DATA_KEY: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData";

// Windows.ApplicationModel.StartupTaskState; 0 is Disabled.
const DISABLED_BY_USER: u32 = 1;
const ENABLED: u32 = 2;
const DISABLED_BY_POLICY: u32 = 3;
const ENABLED_BY_POLICY: u32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskInfo {
    name: String,
    program_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PackageInfo {
    publisher: String,
    tasks: Vec<(String, TaskInfo)>,
}

impl PackageInfo {
    fn task(&self, task_id: &str) -> Option<&TaskInfo> {
        self.tasks.iter().find(|(id, _)| id.eq_ignore_ascii_case(task_id)).map(|(_, task)| task)
    }
}

#[derive(Default)]
pub struct PackagedStartupTasks {
    // A manifest never changes for a given full name, which includes the package version.
    packages_by_full_name: HashMap<String, Option<PackageInfo>>,
}

impl PackagedStartupTasks {
    pub fn add_items(&mut self, items: &mut Vec<StartupItem>) {
        let Some(root) = RegKey::open(Hive::CurrentUser, SYSTEM_APP_DATA_KEY, View::Default, false) else {
            return;
        };

        for family in root.subkey_names() {
            let Some(family_key) = root.open_sub(&family, false) else {
                continue;
            };

            let mut package: Option<Option<PackageInfo>> = None;
            for task_id in family_key.subkey_names() {
                let Some(state) = family_key.open_sub(&task_id, false).and_then(|task_key| task_key.get_u32("State")) else {
                    continue; // other per-app data
                };

                let package = package.get_or_insert_with(|| self.load_package(&family));
                // Leftover state of an app that is no longer installed, or not a startup task.
                let Some(task) = package.as_ref().and_then(|package| package.task(&task_id).map(|task| (package, task))) else {
                    continue;
                };

                items.push(StartupItem {
                    name: task.1.name.clone(),
                    publisher: task.0.publisher.clone(),
                    enabled: state == ENABLED || state == ENABLED_BY_POLICY,
                    command: task.1.program_path.clone().unwrap_or_default(),
                    source: format!("Packaged app ({family})"),
                    file_path: task.1.program_path.clone(),
                    kind: StartupItemKind::Package,
                    scope: StartupScope::CurrentUser,
                    entry_name: format!("{family}\\{task_id}"),
                    moved_by_fasttaskmgr: false,
                });
            }
        }
    }

    fn load_package(&mut self, family: &str) -> Option<PackageInfo> {
        let full_name = main_package_full_name(family)?;
        self.packages_by_full_name.entry(full_name.to_lowercase()).or_insert_with(|| read_manifest(&full_name)).clone()
    }
}

/// Writes the same values Settings writes when the switch is flipped.
pub fn set_enabled(item: &StartupItem, enabled: bool) -> Result<()> {
    let task = RegKey::try_open(Hive::CurrentUser, &format!("{SYSTEM_APP_DATA_KEY}\\{}", item.entry_name), View::Default, true)
        .map_err(|error| if error.is_access_denied() { error } else { Error::msg(format!("{} is no longer installed.", item.name)) })?;
    if matches!(task.get_u32("State"), Some(DISABLED_BY_POLICY | ENABLED_BY_POLICY)) {
        return Err(Error::msg(format!("{} is managed by your organization, so its startup setting can't be changed.", item.name)));
    }

    if enabled {
        task.set_u32("State", ENABLED)?;
        task.set_u32("UserEnabledStartupOnce", 1)
    } else {
        task.set_u32("State", DISABLED_BY_USER)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
        task.set_u64("LastDisabledTime", now)
    }
}

fn read_manifest(full_name: &str) -> Option<PackageInfo> {
    let folder = package_path(full_name)?;
    let bytes = std::fs::read(format!("{folder}\\AppxManifest.xml")).ok()?;
    let package = xml::parse(&xml::decode(&bytes))?;
    Some(read_package(&package, &folder, |value, identity| resolve_resource(full_name, identity, value)))
}

/// Extracts the publisher and startup tasks from a parsed manifest. `resolve` turns a
/// display string (possibly an `ms-resource:` reference) into text.
fn read_package(package: &Element, folder: &str, resolve: impl Fn(Option<&str>, &str) -> String) -> PackageInfo {
    let identity = package.child("Identity").and_then(|identity| identity.attribute("Name")).unwrap_or("").to_string();
    let properties = package.child("Properties");
    let property = |name: &str| properties.and_then(|properties| properties.child(name)).map(|element| element.text.as_str());
    let package_name = resolve(property("DisplayName"), &identity);
    let publisher = resolve(property("PublisherDisplayName"), &identity);

    let mut tasks: Vec<(String, TaskInfo)> = Vec::new();
    let mut ancestors: Vec<&Element> = Vec::new();
    visit(package, &mut ancestors, &mut |element, ancestors| {
        if element.name != "StartupTask" {
            return;
        }
        let Some(task_id) = element.attribute("TaskId").filter(|id| !id.is_empty()) else {
            return;
        };
        if tasks.iter().any(|(known, _)| known.eq_ignore_ascii_case(task_id)) {
            return;
        }

        // The extension may name its own program; otherwise the task starts the application's.
        let program = ancestors
            .last()
            .and_then(|parent| parent.attribute("Executable"))
            .or_else(|| ancestors.iter().rev().find(|ancestor| ancestor.name == "Application").and_then(|application| application.attribute("Executable")));
        let task_name = resolve(element.attribute("DisplayName"), &identity);
        let name = if !task_name.is_empty() {
            task_name
        } else if !package_name.is_empty() {
            package_name.clone()
        } else {
            task_id.to_string()
        };
        tasks.push((task_id.to_string(), TaskInfo { name, program_path: program.map(|program| format!("{folder}\\{}", program.replace('/', "\\"))) }));
    });

    PackageInfo { publisher, tasks }
}

fn visit<'a>(element: &'a Element, ancestors: &mut Vec<&'a Element>, visitor: &mut impl FnMut(&'a Element, &[&'a Element])) {
    visitor(element, ancestors);
    ancestors.push(element);
    for child in &element.children {
        visit(child, ancestors, visitor);
    }
    ancestors.pop();
}

/// The `ms-resource:` URI for a manifest string, or `None` when the value is plain text.
/// "ms-resource:Key" names a string in the package's Resources map; absolute
/// ms-resource://Name/Map/Key URIs are passed through.
fn resource_uri(value: &str, identity: &str) -> Option<String> {
    const SCHEME: &str = "ms-resource:";
    if value.len() < SCHEME.len() || !value.is_char_boundary(SCHEME.len()) || !value[..SCHEME.len()].eq_ignore_ascii_case(SCHEME) {
        return None;
    }

    let key = &value[SCHEME.len()..];
    Some(if key.starts_with("//") {
        value.to_string()
    } else if key.starts_with('/') {
        format!("ms-resource://{identity}{key}")
    } else if key.contains('/') {
        format!("ms-resource://{identity}/{key}")
    } else {
        format!("ms-resource://{identity}/Resources/{key}")
    })
}

fn resolve_resource(full_name: &str, identity: &str, value: Option<&str>) -> String {
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
        return String::new();
    };
    let Some(uri) = resource_uri(value, identity) else {
        return value.trim().to_string();
    };

    let source = to_wide(&format!("@{{{full_name}?{uri}}}"));
    let mut buffer = [0u16; 512];
    if unsafe { SHLoadIndirectString(source.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32, null_mut()) } != 0 {
        return String::new();
    }
    from_wide_nul(&buffer).trim().to_string()
}

// A family can also hold resource packages; the main package has an empty resource ID
// (Name_Version_Architecture__PublisherId).
fn main_package_full_name(family: &str) -> Option<String> {
    let family = to_wide(family);
    let mut count = 0u32;
    let mut length = 0u32;
    if unsafe { GetPackagesByPackageFamily(family.as_ptr(), &mut count, null_mut(), &mut length, null_mut()) } != ERROR_INSUFFICIENT_BUFFER || count == 0 {
        return None; // not installed for this user
    }

    let mut pointers = vec![null_mut::<u16>(); count as usize];
    let mut buffer = vec![0u16; length as usize];
    if unsafe { GetPackagesByPackageFamily(family.as_ptr(), &mut count, pointers.as_mut_ptr(), &mut length, buffer.as_mut_ptr()) } != 0 {
        return None;
    }

    let full_names: Vec<String> = buffer.split(|&unit| unit == 0).filter(|part| !part.is_empty()).map(String::from_utf16_lossy).collect();
    pick_main_package(&full_names).cloned()
}

fn pick_main_package(full_names: &[String]) -> Option<&String> {
    full_names
        .iter()
        .find(|name| {
            let parts: Vec<&str> = name.split('_').collect();
            parts.len() == 5 && parts[3].is_empty()
        })
        .or_else(|| full_names.first())
}

fn package_path(full_name: &str) -> Option<String> {
    let full_name = to_wide(full_name);
    let mut length = 0u32;
    if unsafe { GetPackagePathByFullName(full_name.as_ptr(), &mut length, null_mut()) } != ERROR_INSUFFICIENT_BUFFER {
        return None;
    }

    let mut buffer = vec![0u16; length as usize];
    (unsafe { GetPackagePathByFullName(full_name.as_ptr(), &mut length, buffer.as_mut_ptr()) } == 0).then(|| from_wide_nul(&buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap5="http://schemas.microsoft.com/appx/manifest/uap/windows10/5">
  <Identity Name="Contoso.App" Publisher="CN=Contoso" Version="1.2.3.0" />
  <Properties>
    <DisplayName>ms-resource:AppName</DisplayName>
    <PublisherDisplayName>Contoso Ltd</PublisherDisplayName>
  </Properties>
  <Applications>
    <Application Id="App" Executable="bin/App.exe">
      <Extensions>
        <uap5:Extension Category="windows.startupTask" Executable="helper/Start.exe">
          <uap5:StartupTask TaskId="Helper" DisplayName="Contoso Helper" />
        </uap5:Extension>
        <uap5:Extension Category="windows.startupTask">
          <uap5:StartupTask TaskId="Main" />
          <uap5:StartupTask TaskId="MAIN" DisplayName="duplicate id is ignored" />
          <uap5:StartupTask DisplayName="no id is ignored" />
        </uap5:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>"#;

    fn fake_resolve(value: Option<&str>, identity: &str) -> String {
        match value {
            None => String::new(),
            Some(value) => match resource_uri(value, identity) {
                Some(uri) => format!("<{uri}>"),
                None => value.trim().to_string(),
            },
        }
    }

    #[test]
    fn reads_tasks_names_and_programs_from_a_manifest() {
        let package = xml::parse(MANIFEST).expect("manifest");
        let info = read_package(&package, r"C:\Apps\Contoso", fake_resolve);
        assert_eq!(info.publisher, "Contoso Ltd");
        assert_eq!(info.tasks.len(), 2);

        // The extension names its own program.
        let helper = info.task("helper").expect("case-insensitive task id");
        assert_eq!(helper.name, "Contoso Helper");
        assert_eq!(helper.program_path.as_deref(), Some(r"C:\Apps\Contoso\helper\Start.exe"));

        // No task name: the package's name; no extension program: the application's.
        let main = info.task("Main").expect("main");
        assert_eq!(main.name, "<ms-resource://Contoso.App/Resources/AppName>");
        assert_eq!(main.program_path.as_deref(), Some(r"C:\Apps\Contoso\bin\App.exe"));
    }

    #[test]
    fn resource_uris_follow_the_package_resource_rules() {
        assert_eq!(resource_uri("Plain text", "Id"), None);
        assert_eq!(resource_uri("ms-resource:Key", "Id").as_deref(), Some("ms-resource://Id/Resources/Key"));
        assert_eq!(resource_uri("MS-RESOURCE:Map/Key", "Id").as_deref(), Some("ms-resource://Id/Map/Key"));
        assert_eq!(resource_uri("ms-resource:/Map/Key", "Id").as_deref(), Some("ms-resource://Id/Map/Key"));
        assert_eq!(resource_uri("ms-resource://Other/Map/Key", "Id").as_deref(), Some("ms-resource://Other/Map/Key"));
    }

    #[test]
    fn the_main_package_has_an_empty_resource_id() {
        let names = vec!["App_1.0.0.0_neutral_split.scale-100_abc".to_string(), "App_1.0.0.0_x64__abc".to_string()];
        assert_eq!(pick_main_package(&names), Some(&names[1]));
        assert_eq!(pick_main_package(&names[..1]), Some(&names[0]));
        assert_eq!(pick_main_package(&[]), None);
    }

    #[test]
    fn toggling_an_uninstalled_package_reports_it() {
        let item = StartupItem {
            name: "Ghost".into(),
            publisher: String::new(),
            enabled: false,
            command: String::new(),
            source: String::new(),
            file_path: None,
            kind: StartupItemKind::Package,
            scope: StartupScope::CurrentUser,
            entry_name: r"FastTaskMgr.NoSuchFamily_0000\NoTask".into(),
            moved_by_fasttaskmgr: false,
        };
        assert_eq!(set_enabled(&item, true).expect_err("missing").message, "Ghost is no longer installed.");
    }
}
