//! FastTaskMgr data layer. Everything here is UI-free so it can be unit-tested and driven
//! from the `probe` example. Expected failures (access denied, missing devices) are values,
//! never panics: this code runs elevated and reads buffers produced by the kernel, drivers
//! and arbitrary files, so all parsing goes through bounds-checked readers.

pub mod cores;
pub mod errlog;
pub mod format;
pub mod perf;
pub mod proc;
pub mod selfcheck;
pub mod services;
pub mod settings;
pub mod startup;
pub mod update;
pub mod users;
pub mod win;
pub mod xml;

use std::fmt;

/// The app's name where people see it: window title, tray, installer, Start menu. This app
/// installs and runs beside the .NET FastTaskMgr, so the two must never share a name.
pub const PRODUCT_NAME: &str = "FastTaskMgr Rust";

/// The same name without spaces, for the executable, the settings folder, the single-instance
/// mutex and other identifiers.
pub const PRODUCT_ID: &str = "FastTaskMgrRust";

/// An operation failure carrying the text shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// Win32 error code, or 0 when the failure is not a system error.
    pub code: u32,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn msg(message: impl Into<String>) -> Self {
        Self { code: 0, message: message.into() }
    }

    pub fn win32(code: u32) -> Self {
        Self { code, message: win::error_message(code) }
    }

    /// The calling thread's last Win32 error.
    pub fn last() -> Self {
        Self::win32(win::last_error())
    }

    pub fn is_access_denied(&self) -> bool {
        self.code == 5
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self { code: error.raw_os_error().unwrap_or(0) as u32, message: error.to_string() }
    }
}
