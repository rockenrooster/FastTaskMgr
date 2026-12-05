//! Best-effort error log in the app's data folder. Never fails the caller; repeats of the
//! same failure are collapsed so a refresh that fails every tick cannot flood the disk.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};

use crate::settings::data_dir;

const MAX_BYTES: u64 = 512 * 1024;
const REPEAT_WINDOW_MS: u64 = 60_000;

static LAST_ENTRY: Mutex<(String, u64)> = Mutex::new((String::new(), 0));

pub fn file_path() -> PathBuf {
    data_dir().join("error.log")
}

pub fn write(context: &str, message: &str) {
    let key = format!("{context}|{message}");
    let Ok(mut last) = LAST_ENTRY.lock() else {
        return;
    };

    let now = unsafe { GetTickCount64() };
    if last.0 == key && now.wrapping_sub(last.1) < REPEAT_WINDOW_MS {
        return;
    }
    *last = (key, now);

    let path = file_path();
    let _ = fs::create_dir_all(data_dir());
    if fs::metadata(&path).is_ok_and(|info| info.len() > MAX_BYTES) {
        let _ = fs::rename(&path, path.with_extension("log.old"));
    }

    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = write!(file, "{} [{context}] {message}\r\n\r\n", timestamp());
    }
}

fn timestamp() -> String {
    let mut time = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut time) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond, time.wMilliseconds
    )
}
