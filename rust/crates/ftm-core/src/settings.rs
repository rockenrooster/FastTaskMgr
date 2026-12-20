//! User settings, stored as JSON in `%LocalAppData%\FastTaskMgrRust\settings.json`.
//!
//! The file format is the one the .NET app writes (PascalCase names, the update speed as a
//! number). The two apps keep separate files; on its first run this one starts from a copy of
//! the .NET app's settings.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::win::shell::{KnownFolder, known_folder};
use crate::{PRODUCT_ID, Result, errlog};

pub const UNSET_POSITION: i32 = -1;
pub const PAGES: [&str; 7] = ["Processes", "Performance", "Startup apps", "Users", "Details", "Services", "Settings"];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum UpdateSpeed {
    Paused = 0,
    Low = 1,
    #[default]
    Normal = 2,
    High = 3,
}

impl UpdateSpeed {
    pub const ALL: [UpdateSpeed; 4] = [UpdateSpeed::Paused, UpdateSpeed::Low, UpdateSpeed::Normal, UpdateSpeed::High];

    /// Refresh interval; zero means no timed refresh.
    pub fn milliseconds(self) -> u32 {
        match self {
            UpdateSpeed::Paused => 0,
            UpdateSpeed::Low => 5000,
            UpdateSpeed::Normal => 1000,
            UpdateSpeed::High => 500,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            UpdateSpeed::Paused => "Paused",
            UpdateSpeed::Low => "Low",
            UpdateSpeed::Normal => "Normal",
            UpdateSpeed::High => "High",
        }
    }

    pub fn from_name(name: &str) -> Option<UpdateSpeed> {
        Self::ALL.into_iter().find(|speed| speed.name().eq_ignore_ascii_case(name))
    }

    fn from_number(value: i64) -> UpdateSpeed {
        match value {
            0 => UpdateSpeed::Paused,
            1 => UpdateSpeed::Low,
            3 => UpdateSpeed::High,
            // Hand-edited or newer files can carry values this build cannot represent.
            _ => UpdateSpeed::Normal,
        }
    }
}

impl Serialize for UpdateSpeed {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for UpdateSpeed {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Number(i64),
            Name(String),
            Other(serde::de::IgnoredAny),
        }

        Ok(match Raw::deserialize(deserializer)? {
            Raw::Number(value) => UpdateSpeed::from_number(value),
            Raw::Name(name) => UpdateSpeed::from_name(&name).unwrap_or_default(),
            Raw::Other(_) => UpdateSpeed::default(),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct TableSort {
    #[serde(deserialize_with = "null_as_default")]
    pub column: String,
    pub descending: bool,
}

/// A program by its file name, anywhere below a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Program {
    #[serde(deserialize_with = "null_as_default")]
    pub folder: String,
    #[serde(deserialize_with = "null_as_default")]
    pub exe: String,
}

/// Which programs to keep on the background cores while the PC is in use (see [`crate::cores`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct BackgroundCores {
    pub enabled: bool,
    /// Minutes without keyboard or mouse input after which nobody is thought to be there.
    pub away_minutes: i32,
    #[serde(deserialize_with = "null_as_default")]
    pub programs: Vec<Program>,
}

impl Default for BackgroundCores {
    fn default() -> Self {
        Self { enabled: false, away_minutes: 5, programs: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Settings {
    #[serde(deserialize_with = "null_as_default_page")]
    pub default_page: String,
    pub last_page: Option<String>,
    pub update_speed: UpdateSpeed,
    pub always_on_top: bool,
    pub minimize_on_use: bool,
    pub hide_when_minimized: bool,
    pub always_start_as_admin: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub theme: String,
    pub confirm_before_end_process: bool,
    pub confirm_before_efficiency_mode: bool,
    pub window_width: i32,
    pub window_height: i32,
    pub window_left: i32,
    pub window_top: i32,
    pub window_maximized: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub table_sorts: BTreeMap<String, TableSort>,
    #[serde(deserialize_with = "null_as_default")]
    pub hidden_performance_items: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub background_cores: BackgroundCores,
    /// Unix time of the last finished update check, and the newer version it found.
    pub last_update_check: u64,
    pub newer_version: Option<String>,
}

/// The file could not be read or parsed: keep it aside instead of replacing it with defaults.
static KEEP_OLD: AtomicBool = AtomicBool::new(false);
/// One writer of settings.json.tmp at a time; only the newest queued save is written.
static WRITER: Mutex<()> = Mutex::new(());
static QUEUED: AtomicU64 = AtomicU64::new(0);

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_page: "Processes".into(),
            last_page: None,
            update_speed: UpdateSpeed::Normal,
            always_on_top: false,
            minimize_on_use: false,
            hide_when_minimized: false,
            always_start_as_admin: false,
            theme: "System".into(),
            confirm_before_end_process: true,
            confirm_before_efficiency_mode: true,
            window_width: 1180,
            window_height: 760,
            window_left: UNSET_POSITION,
            window_top: UNSET_POSITION,
            window_maximized: false,
            table_sorts: BTreeMap::new(),
            hidden_performance_items: Vec::new(),
            background_cores: BackgroundCores::default(),
            last_update_check: 0,
            newer_version: None,
        }
    }
}

fn null_as_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(deserializer: D) -> std::result::Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn null_as_default_page<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_else(|| "Processes".into()))
}

impl Settings {
    /// Loads the settings file. A missing or unreadable file yields the defaults; on the first
    /// run, the .NET app's settings.
    pub fn load() -> Settings {
        let path = file_path();
        let mut read = fs::read_to_string(&path);
        for _ in 0..4 {
            // 32: another program has the file open for a moment.
            if !matches!(&read, Err(error) if error.raw_os_error() == Some(32)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
            read = fs::read_to_string(&path);
        }
        match read {
            Ok(text) => Self::parse(&text).unwrap_or_else(|error| {
                errlog::write("Settings load", &error);
                KEEP_OLD.store(true, Ordering::Relaxed);
                Settings::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::import_from_dotnet().unwrap_or_default(),
            Err(error) => {
                errlog::write("Settings load", &error.to_string());
                KEEP_OLD.store(true, Ordering::Relaxed);
                Settings::default()
            }
        }
    }

    /// First run: start out like the .NET app (theme, window, sorting, hidden tiles), then keep
    /// separate settings. "Always start as admin" is not carried over: elevating is asked for
    /// in each app. Development instances start from defaults.
    fn import_from_dotnet() -> Option<Settings> {
        if dev_instance().is_some() {
            return None;
        }
        let text = fs::read_to_string(local_app_data().join("FastTaskMgr").join("settings.json")).ok()?;
        let settings = Self::imported(&text)?;
        // Saved right away, so the import happens once even if nothing is changed.
        settings.try_save();
        Some(settings)
    }

    fn imported(dotnet_text: &str) -> Option<Settings> {
        let mut settings = Self::parse(dotnet_text).ok()?;
        settings.always_start_as_admin = false;
        Some(settings)
    }

    pub fn parse(text: &str) -> std::result::Result<Settings, String> {
        // Files written by Windows tools may start with a byte-order mark.
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut settings: Settings = serde_json::from_str(text).map_err(|error| error.to_string())?;
        settings.sanitize();
        Ok(settings)
    }

    // Hand-edited or older files can carry values the UI cannot represent.
    fn sanitize(&mut self) {
        if !matches!(self.theme.as_str(), "System" | "Light" | "Dark") {
            self.theme = "System".into();
        }
        self.window_width = self.window_width.clamp(200, 16384);
        self.window_height = self.window_height.clamp(200, 16384);
        self.background_cores.away_minutes = self.background_cores.away_minutes.clamp(1, 240);
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }

    /// Writes to a temporary file and swaps it in, so a crash or power loss mid-write cannot
    /// leave a truncated settings.json behind (which would reset every setting).
    pub fn save(&self) -> Result<()> {
        QUEUED.fetch_add(1, Ordering::SeqCst); // anything still queued is older than this
        Self::write(&self.to_json())
    }

    /// Saves on a worker thread: a click must not wait for the disk to flush.
    pub fn save_later(&self) {
        let json = self.to_json();
        let turn = QUEUED.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = std::thread::Builder::new().name("settings".into()).spawn(move || {
            let Ok(_writer) = WRITER.lock() else {
                return;
            };
            if QUEUED.load(Ordering::SeqCst) == turn {
                if let Err(error) = Self::write_locked(&json) {
                    errlog::write("Settings save", &error.message);
                }
            }
        });
    }

    fn write(json: &str) -> Result<()> {
        let _writer = WRITER.lock();
        Self::write_locked(json)
    }

    fn write_locked(json: &str) -> Result<()> {
        let directory = data_dir();
        fs::create_dir_all(&directory)?;
        let path = file_path();
        let temp = directory.join("settings.json.tmp");
        {
            let mut file = fs::File::create(&temp)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
        }
        if KEEP_OLD.swap(false, Ordering::Relaxed) {
            let _ = fs::rename(&path, directory.join("settings.json.bad"));
        }
        fs::rename(&temp, &path)?;
        Ok(())
    }

    /// Saves and reports success; a failure is logged rather than returned.
    pub fn try_save(&self) -> bool {
        match self.save() {
            Ok(()) => true,
            Err(error) => {
                errlog::write("Settings save", &error.message);
                false
            }
        }
    }
}

static DEV_INSTANCE: OnceLock<Option<String>> = OnceLock::new();

/// Name of the development instance, when `FASTTASKMGR_DEV` is set. A dev instance keeps its
/// own settings folder and single-instance slot, so a build under test can run beside an
/// installed copy without touching its settings.
pub fn dev_instance() -> Option<&'static str> {
    DEV_INSTANCE
        .get_or_init(|| {
            std::env::var("FASTTASKMGR_DEV")
                .ok()
                .map(|name| name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>())
                .filter(|name| !name.is_empty())
        })
        .as_deref()
}

fn local_app_data() -> PathBuf {
    // The environment variable avoids loading the shell during startup.
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| known_folder(KnownFolder::LocalAppData).map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir)
}

/// `%LocalAppData%\FastTaskMgrRust` (settings, error log, downloaded updates). The .NET app
/// uses `%LocalAppData%\FastTaskMgr`.
pub fn data_dir() -> PathBuf {
    let base = local_app_data();
    match dev_instance() {
        Some(name) => base.join(format!("{PRODUCT_ID}.{name}")),
        None => base.join(PRODUCT_ID),
    }
}

pub fn file_path() -> PathBuf {
    data_dir().join("settings.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    // A file written by the .NET build (v0.1.0.46).
    const DOTNET_FILE: &str = r#"{
  "DefaultPage": "Processes",
  "LastPage": "Performance",
  "UpdateSpeed": 2,
  "AlwaysOnTop": false,
  "MinimizeOnUse": false,
  "HideWhenMinimized": false,
  "AlwaysStartAsAdmin": true,
  "Theme": "Light",
  "ConfirmBeforeEndProcess": true,
  "ConfirmBeforeEfficiencyMode": true,
  "WindowWidth": 920,
  "WindowHeight": 816,
  "WindowLeft": 2795,
  "WindowTop": 52,
  "WindowMaximized": false,
  "TableSorts": {
    "Processes": {
      "Column": "Disk",
      "Descending": true
    },
    "Details": {
      "Column": "Name",
      "Descending": false
    }
  },
  "HiddenPerformanceItems": [
    "net:{7534E1D5-E075-4891-ABAA-CC0828C7D2D0}"
  ]
}"#;

    #[test]
    fn reads_a_file_written_by_the_dotnet_build() {
        let settings = Settings::parse(DOTNET_FILE).expect("parse");
        assert_eq!(settings.last_page.as_deref(), Some("Performance"));
        assert_eq!(settings.update_speed, UpdateSpeed::Normal);
        assert!(settings.always_start_as_admin);
        assert_eq!(settings.theme, "Light");
        assert_eq!((settings.window_left, settings.window_top), (2795, 52));
        assert_eq!(settings.table_sorts["Processes"], TableSort { column: "Disk".into(), descending: true });
        assert_eq!(settings.hidden_performance_items, ["net:{7534E1D5-E075-4891-ABAA-CC0828C7D2D0}"]);
    }

    #[test]
    fn a_first_run_starts_from_the_dotnet_settings_except_elevation() {
        let settings = Settings::imported(DOTNET_FILE).expect("import");
        assert!(!settings.always_start_as_admin);
        assert_eq!(settings.theme, "Light");
        assert_eq!((settings.window_width, settings.window_height), (920, 816));
        assert_eq!(settings.table_sorts["Processes"], TableSort { column: "Disk".into(), descending: true });
        assert_eq!(settings.hidden_performance_items.len(), 1);
        assert!(Settings::imported("{ \"Theme\": ").is_none());
    }

    #[test]
    fn the_two_apps_keep_separate_settings_folders() {
        let folder = data_dir();
        let name = folder.file_name().and_then(|name| name.to_str()).expect("folder name");
        assert!(name.starts_with("FastTaskMgrRust"), "{name}");
        assert_eq!(folder.parent(), Some(local_app_data().as_path()));
    }

    #[test]
    fn round_trips_with_the_same_property_names() {
        let settings = Settings::parse(DOTNET_FILE).expect("parse");
        let json = settings.to_json();
        assert!(json.contains("\"UpdateSpeed\": 2"));
        assert!(json.contains("\"HiddenPerformanceItems\""));
        assert!(json.contains("\"ConfirmBeforeEndProcess\": true"));
        assert_eq!(Settings::parse(&json).expect("reparse"), settings);
    }

    #[test]
    fn missing_null_and_unknown_values_fall_back_to_defaults() {
        let settings = Settings::parse(r#"{ "Theme": "Neon", "UpdateSpeed": 9, "TableSorts": null, "DefaultPage": null, "Future": [1, 2], "WindowWidth": 5 }"#)
            .expect("parse");
        assert_eq!(settings.theme, "System");
        assert_eq!(settings.update_speed, UpdateSpeed::Normal);
        assert!(settings.table_sorts.is_empty());
        assert_eq!(settings.default_page, "Processes");
        assert_eq!(settings.window_width, 200);
        assert!(settings.confirm_before_end_process);
        assert_eq!(Settings::parse("{}").expect("empty"), Settings::default());
    }

    #[test]
    fn background_cores_are_off_until_turned_on() {
        let off = Settings::parse(DOTNET_FILE).expect("parse").background_cores;
        assert_eq!(off, BackgroundCores { enabled: false, away_minutes: 5, programs: Vec::new() });
        let text = r#"{ "BackgroundCores": { "Enabled": true, "AwayMinutes": 0, "Programs": [{ "Folder": "C:\\Tools", "Exe": "make.exe" }, { "Exe": null }] } }"#;
        let settings = Settings::parse(text).expect("parse");
        assert!(settings.background_cores.enabled);
        assert_eq!(settings.background_cores.away_minutes, 1);
        assert_eq!(settings.background_cores.programs, [Program { folder: r"C:\Tools".into(), exe: "make.exe".into() }, Program::default()]);
        assert_eq!(Settings::parse(&settings.to_json()).expect("reparse"), settings);
        for text in [r#"{ "BackgroundCores": null }"#, r#"{ "BackgroundCores": { "Programs": null } }"#] {
            assert_eq!(Settings::parse(text).expect("parse"), Settings::default());
        }
    }

    #[test]
    fn broken_files_are_rejected_not_half_read() {
        assert!(Settings::parse("{ \"Theme\": ").is_err());
        assert!(Settings::parse("\u{feff}{}").is_ok());
    }

    #[test]
    fn update_speed_intervals() {
        assert_eq!(UpdateSpeed::Paused.milliseconds(), 0);
        assert_eq!(UpdateSpeed::High.milliseconds(), 500);
        assert_eq!(UpdateSpeed::from_name("low"), Some(UpdateSpeed::Low));
    }
}
