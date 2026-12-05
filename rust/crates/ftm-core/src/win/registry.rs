//! Minimal registry access: the few operations the app needs, with the 32/64-bit view
//! made explicit because the Run keys differ between views.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, KEY_WRITE, REG_BINARY, REG_DWORD, REG_EXPAND_SZ,
    REG_OPTION_NON_VOLATILE, REG_QWORD, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};

use super::{from_wide, from_wide_nul, to_wide};
use crate::{Error, Result};

pub const TYPE_SZ: u32 = REG_SZ;
pub const TYPE_EXPAND_SZ: u32 = REG_EXPAND_SZ;
pub const TYPE_BINARY: u32 = REG_BINARY;
pub const TYPE_DWORD: u32 = REG_DWORD;
pub const TYPE_QWORD: u32 = REG_QWORD;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hive {
    CurrentUser,
    LocalMachine,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    /// The process's own view (64-bit for this app).
    Default,
    Bits64,
    Bits32,
}

impl View {
    fn flag(self) -> u32 {
        match self {
            View::Default => 0,
            View::Bits64 => KEY_WOW64_64KEY,
            View::Bits32 => KEY_WOW64_32KEY,
        }
    }
}

pub struct RegKey {
    key: HKEY,
    view: View,
}

impl RegKey {
    /// Opens an existing key; `None` when it is missing or access is denied.
    pub fn open(hive: Hive, path: &str, view: View, write: bool) -> Option<RegKey> {
        Self::open_under(root(hive), path, view, write).ok()
    }

    /// Like [`RegKey::open`] but keeps the failure reason (for write paths).
    pub fn try_open(hive: Hive, path: &str, view: View, write: bool) -> Result<RegKey> {
        Self::open_under(root(hive), path, view, write)
    }

    pub fn open_sub(&self, path: &str, write: bool) -> Option<RegKey> {
        Self::open_under(self.key, path, self.view, write).ok()
    }

    fn open_under(parent: HKEY, path: &str, view: View, write: bool) -> Result<RegKey> {
        let access = KEY_READ | if write { KEY_WRITE } else { 0 } | view.flag();
        let mut key: HKEY = null_mut();
        let status = unsafe { RegOpenKeyExW(parent, to_wide(path).as_ptr(), 0, access, &mut key) };
        if status == ERROR_SUCCESS { Ok(RegKey { key, view }) } else { Err(Error::win32(status)) }
    }

    /// Opens the key for writing, creating it when missing.
    pub fn create(hive: Hive, path: &str, view: View) -> Result<RegKey> {
        let mut key: HKEY = null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                root(hive),
                to_wide(path).as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE | view.flag(),
                null(),
                &mut key,
                null_mut(),
            )
        };
        if status == ERROR_SUCCESS { Ok(RegKey { key, view }) } else { Err(Error::win32(status)) }
    }

    pub fn value_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut buffer = vec![0u16; 16384];
        for index in 0.. {
            let mut length = buffer.len() as u32;
            let status = unsafe { RegEnumValueW(self.key, index, buffer.as_mut_ptr(), &mut length, null(), null_mut(), null_mut(), null_mut()) };
            if status != ERROR_SUCCESS {
                break;
            }
            names.push(from_wide(&buffer[..length as usize]));
        }
        names
    }

    pub fn subkey_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut buffer = [0u16; 256];
        for index in 0.. {
            let mut length = buffer.len() as u32;
            let status = unsafe { RegEnumKeyExW(self.key, index, buffer.as_mut_ptr(), &mut length, null(), null_mut(), null_mut(), null_mut()) };
            if status != ERROR_SUCCESS {
                break;
            }
            names.push(from_wide(&buffer[..length as usize]));
        }
        names
    }

    /// The value's type and raw bytes.
    pub fn get_raw(&self, name: &str) -> Option<(u32, Vec<u8>)> {
        let name = to_wide(name);
        let mut data = vec![0u8; 512];
        for _ in 0..4 {
            let mut kind = 0u32;
            let mut size = data.len() as u32;
            let status = unsafe { RegQueryValueExW(self.key, name.as_ptr(), null(), &mut kind, data.as_mut_ptr(), &mut size) };
            match status {
                ERROR_SUCCESS => {
                    data.truncate(size as usize);
                    return Some((kind, data));
                }
                ERROR_MORE_DATA => data.resize((size as usize).max(data.len() * 2), 0),
                _ => return None,
            }
        }
        None
    }

    /// String values as text (REG_EXPAND_SZ expanded, like .NET's default); numbers as
    /// their decimal text; anything else is `None`.
    pub fn get_string(&self, name: &str) -> Option<String> {
        self.string_value(name, true)
    }

    /// Like [`RegKey::get_string`] without expanding environment variables.
    pub fn get_string_unexpanded(&self, name: &str) -> Option<String> {
        self.string_value(name, false)
    }

    fn string_value(&self, name: &str, expand: bool) -> Option<String> {
        let (kind, data) = self.get_raw(name)?;
        match kind {
            REG_SZ | REG_EXPAND_SZ => {
                let text = from_wide_nul(&utf16_units(&data));
                Some(if kind == REG_EXPAND_SZ && expand { expand_environment(&text) } else { text })
            }
            REG_DWORD if data.len() >= 4 => Some(u32::from_le_bytes(data[..4].try_into().ok()?).to_string()),
            REG_QWORD if data.len() >= 8 => Some(u64::from_le_bytes(data[..8].try_into().ok()?).to_string()),
            _ => None,
        }
    }

    pub fn get_u32(&self, name: &str) -> Option<u32> {
        match self.get_raw(name)? {
            (REG_DWORD, data) if data.len() >= 4 => Some(u32::from_le_bytes(data[..4].try_into().ok()?)),
            _ => None,
        }
    }

    pub fn set_raw(&self, name: &str, kind: u32, data: &[u8]) -> Result<()> {
        let status = unsafe { RegSetValueExW(self.key, to_wide(name).as_ptr(), 0, kind, data.as_ptr(), data.len() as u32) };
        if status == ERROR_SUCCESS { Ok(()) } else { Err(Error::win32(status)) }
    }

    pub fn set_string(&self, name: &str, value: &str) -> Result<()> {
        self.set_raw(name, REG_SZ, &wide_bytes(value))
    }

    pub fn set_u32(&self, name: &str, value: u32) -> Result<()> {
        self.set_raw(name, REG_DWORD, &value.to_le_bytes())
    }

    pub fn set_u64(&self, name: &str, value: u64) -> Result<()> {
        self.set_raw(name, REG_QWORD, &value.to_le_bytes())
    }

    /// Deletes a value; a value that is already missing is not an error.
    pub fn delete_value(&self, name: &str) -> Result<()> {
        let status = unsafe { RegDeleteValueW(self.key, to_wide(name).as_ptr()) };
        if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND { Ok(()) } else { Err(Error::win32(status)) }
    }
}

impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.key) };
    }
}

fn root(hive: Hive) -> HKEY {
    match hive {
        Hive::CurrentUser => HKEY_CURRENT_USER,
        Hive::LocalMachine => HKEY_LOCAL_MACHINE,
    }
}

/// Raw value bytes reinterpreted as UTF-16 code units (a trailing odd byte is dropped).
pub fn utf16_units(data: &[u8]) -> Vec<u16> {
    data.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect()
}

/// NUL-terminated UTF-16 bytes for a REG_SZ value.
pub fn wide_bytes(text: &str) -> Vec<u8> {
    to_wide(text).iter().flat_map(|unit| unit.to_le_bytes()).collect()
}

pub fn expand_environment(text: &str) -> String {
    let source = to_wide(text);
    let mut buffer = vec![0u16; 1024];
    loop {
        let needed = unsafe { ExpandEnvironmentStringsW(source.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        if needed == 0 {
            return text.to_string();
        }
        if needed <= buffer.len() {
            return from_wide_nul(&buffer[..needed]);
        }
        buffer.resize(needed, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_well_known_values() {
        let key = RegKey::open(Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", View::Bits64, false).expect("key");
        assert!(key.get_string("CurrentBuild").is_some_and(|build| !build.is_empty()));
        assert!(key.value_names().iter().any(|name| name == "CurrentBuild"));
        assert!(key.get_string("definitely-not-a-value").is_none());
        assert!(RegKey::open(Hive::LocalMachine, r"SOFTWARE\FastTaskMgr-Test\Missing", View::Bits64, false).is_none());
    }

    #[test]
    fn expands_environment_variables() {
        let expanded = expand_environment("%SystemRoot%\\System32");
        assert!(!expanded.contains('%'));
        assert!(expanded.to_ascii_lowercase().ends_with("\\system32"));
    }

    #[test]
    fn string_bytes_round_trip() {
        assert_eq!(from_wide_nul(&utf16_units(&wide_bytes("héllo"))), "héllo");
    }
}
