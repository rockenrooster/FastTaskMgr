//! Reads a file's FileDescription and CompanyName the way Explorer does: from the first
//! string table, among the file's own translations and the usual fallbacks, that has either
//! one. A stricter reader (one that also demands a FileVersion string) reports blanks for
//! files whose version resource has a description but no version string.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::Storage::FileSystem::{FILE_VER_GET_LOCALISED, FILE_VER_GET_NEUTRAL, GetFileVersionInfoExW, GetFileVersionInfoSizeExW, VerQueryValueW};

use super::{QuietDriveErrors, from_wide_nul, to_wide};

/// US English with the Unicode, Windows-1252 and unspecified code pages.
const FALLBACK_TRANSLATIONS: [u32; 3] = [0x0409_04B0, 0x0409_04E4, 0x0409_0000];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionStrings {
    pub description: String,
    pub company: String,
}

pub fn read(path: &str) -> VersionStrings {
    // A program can outlive the card or disc it was started from.
    let _quiet = QuietDriveErrors::new();
    let path = to_wide(path);
    let mut handle = 0u32;
    let size = unsafe { GetFileVersionInfoSizeExW(FILE_VER_GET_LOCALISED, path.as_ptr(), &mut handle) };
    if size == 0 {
        return VersionStrings::default();
    }

    // u64 storage keeps the block aligned for the structures VerQueryValue walks.
    let mut block = vec![0u64; (size as usize).div_ceil(8)];
    let block_ptr = block.as_mut_ptr().cast::<c_void>();
    if unsafe { GetFileVersionInfoExW(FILE_VER_GET_LOCALISED | FILE_VER_GET_NEUTRAL, path.as_ptr(), 0, size, block_ptr) } == 0 {
        return VersionStrings::default();
    }

    for translation in translations(block_ptr, size as usize) {
        let prefix = format!("\\StringFileInfo\\{translation:08X}\\");
        let description = query(block_ptr, size as usize, &format!("{prefix}FileDescription"));
        let company = query(block_ptr, size as usize, &format!("{prefix}CompanyName"));
        if !description.is_empty() || !company.is_empty() {
            return VersionStrings { description, company };
        }
    }

    VersionStrings::default()
}

fn translations(block: *mut c_void, size: usize) -> Vec<u32> {
    let mut translations = Vec::new();
    let mut data: *mut c_void = null_mut();
    let mut length = 0u32;
    if unsafe { VerQueryValueW(block, to_wide("\\VarFileInfo\\Translation").as_ptr(), &mut data, &mut length) } != 0 && !data.is_null() {
        // Pairs of language ID and code page; lengths here are in bytes.
        if let Some(bytes) = slice_inside(block, size, data, length as usize) {
            for pair in bytes.chunks_exact(4) {
                let language = u16::from_le_bytes([pair[0], pair[1]]) as u32;
                let code_page = u16::from_le_bytes([pair[2], pair[3]]) as u32;
                translations.push(language << 16 | code_page);
            }
        }
    }

    for fallback in FALLBACK_TRANSLATIONS {
        if !translations.contains(&fallback) {
            translations.push(fallback);
        }
    }

    translations
}

// Lengths are in characters, including the terminator.
fn query(block: *mut c_void, size: usize, sub_block: &str) -> String {
    let mut value: *mut c_void = null_mut();
    let mut length = 0u32;
    if unsafe { VerQueryValueW(block, to_wide(sub_block).as_ptr(), &mut value, &mut length) } == 0 || length == 0 || value.is_null() {
        return String::new();
    }

    let Some(bytes) = slice_inside(block, size, value, length as usize * 2) else {
        return String::new();
    };
    let units: Vec<u16> = bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    from_wide_nul(&units).trim().to_string()
}

/// The part of `[pointer, pointer + length)` that lies inside the block. Version resources
/// of arbitrary files can be malformed, so nothing outside the block is ever read.
fn slice_inside<'a>(block: *mut c_void, size: usize, pointer: *mut c_void, length: usize) -> Option<&'a [u8]> {
    let offset = (pointer as usize).checked_sub(block as usize)?;
    if offset >= size {
        return None;
    }

    let length = length.min(size - offset);
    // SAFETY: offset and length were just clamped to the block, which the caller keeps alive.
    Some(unsafe { std::slice::from_raw_parts((block as *const u8).add(offset), length) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_system_binary() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let strings = read(&format!("{root}\\System32\\notepad.exe"));
        assert!(!strings.description.is_empty());
        assert!(strings.company.contains("Microsoft"));
    }

    #[test]
    fn missing_or_resourceless_files_are_blank() {
        assert_eq!(read("C:\\definitely\\not\\here.exe"), VersionStrings::default());
    }
}
