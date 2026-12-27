//! Thin, safe wrappers over the Win32 calls the data layer shares. Raw FFI stays in this
//! module tree and in the files that own a specific API (PDH, D3DKMT, WinHTTP, CNG).

pub mod device_paths;
pub mod pdh;
pub mod perflib;
pub mod privilege;
pub mod registry;
pub mod shell;
pub mod tasks;
pub mod version;
pub mod window;

use std::cmp::Ordering;
use std::ptr::null;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FORMAT_MESSAGE_FROM_SYSTEM, FORMAT_MESSAGE_IGNORE_INSERTS, FormatMessageW, SEM_FAILCRITICALERRORS, SetThreadErrorMode,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Threading::OpenProcess;

pub fn last_error() -> u32 {
    unsafe { GetLastError() }
}

/// The system's text for a Win32 error code, e.g. "Access is denied."
pub fn error_message(code: u32) -> String {
    let mut buffer = [0u16; 512];
    let length = unsafe {
        FormatMessageW(
            FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
            null(),
            code,
            0,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            null(),
        )
    };
    let text = String::from_utf16_lossy(&buffer[..(length as usize).min(buffer.len())]);
    let text = text.trim_end();
    if text.is_empty() { format!("Windows error {code}") } else { text.to_string() }
}

/// NUL-terminated UTF-16 copy of `text`, for passing to W APIs.
pub fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub fn from_wide(text: &[u16]) -> String {
    String::from_utf16_lossy(text)
}

/// Decodes up to the first NUL (or the whole slice when there is none).
pub fn from_wide_nul(text: &[u16]) -> String {
    let end = text.iter().position(|&unit| unit == 0).unwrap_or(text.len());
    from_wide(&text[..end])
}

/// Decodes a NUL-terminated string.
///
/// # Safety
/// `text` must be null or point to a readable, NUL-terminated UTF-16 string.
pub unsafe fn from_wide_ptr(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }

    let mut length = 0usize;
    // SAFETY: the caller guarantees a terminator is reachable.
    unsafe {
        while *text.add(length) != 0 {
            length += 1;
        }
        from_wide(std::slice::from_raw_parts(text, length))
    }
}

/// A kernel handle closed on drop. Both null and INVALID_HANDLE_VALUE count as invalid,
/// since Win32 APIs disagree on which one signals failure.
pub struct Handle(HANDLE);

// A raw handle is just a number; the kernel object behind it is thread-safe.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    pub fn new(raw: HANDLE) -> Self {
        Self(raw)
    }

    pub fn invalid() -> Self {
        Self(std::ptr::null_mut())
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }

    pub fn is_valid(&self) -> bool {
        !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if self.is_valid() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Opens a process; the result may be invalid (access denied, process gone).
pub fn open_process(access: u32, pid: u32) -> Handle {
    Handle::new(unsafe { OpenProcess(access, 0, pid) })
}

/// Opens a device (a physical drive or a volume) with no access rights, which is enough for
/// metadata and statistics queries and needs no elevation.
pub fn open_device(path: &str) -> Handle {
    Handle::new(unsafe { CreateFileW(to_wide(path).as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, std::ptr::null_mut()) })
}

pub fn open_physical_drive(index: u32) -> Handle {
    open_device(&format!(r"\\.\PhysicalDrive{index}"))
}

/// Sends a control code; returns the number of bytes written to `output`.
pub fn device_io_control(device: &Handle, code: u32, input: &[u8], output: &mut [u8]) -> Option<usize> {
    if !device.is_valid() {
        return None;
    }

    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            device.raw(),
            code,
            if input.is_empty() { null() } else { input.as_ptr().cast() },
            input.len() as u32,
            if output.is_empty() { std::ptr::null_mut() } else { output.as_mut_ptr().cast() },
            output.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some((returned as usize).min(output.len()))
}

/// While alive, probing a drive with no media (an empty card reader) fails quietly instead
/// of raising the system's "no disk" dialog.
pub struct QuietDriveErrors(u32);

impl QuietDriveErrors {
    pub fn new() -> Self {
        let mut previous = 0u32;
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut previous) };
        Self(previous)
    }
}

impl Default for QuietDriveErrors {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for QuietDriveErrors {
    fn drop(&mut self) {
        unsafe { SetThreadErrorMode(self.0, std::ptr::null_mut()) };
    }
}

// Simple case mapping, one scalar to one scalar, like .NET's ordinal-ignore-case: a
// character whose uppercase form is several characters (ß) maps to itself.
fn fold(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }

    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(single), None) => single,
        _ => c,
    }
}

/// Uppercased copy used as a precomputed sort and search key.
pub fn fold_case(text: &str) -> String {
    text.chars().map(fold).collect()
}

pub fn eq_ignore_case(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        return left.eq_ignore_ascii_case(right);
    }

    left.chars().map(fold).eq(right.chars().map(fold))
}

pub fn cmp_ignore_case(left: &str, right: &str) -> Ordering {
    if left.is_ascii() && right.is_ascii() {
        let (a, b) = (left.as_bytes(), right.as_bytes());
        for index in 0..a.len().min(b.len()) {
            let ordering = a[index].to_ascii_uppercase().cmp(&b[index].to_ascii_uppercase());
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        return a.len().cmp(&b.len());
    }

    left.chars().map(fold).cmp(right.chars().map(fold))
}

/// Prefix search for type-to-select. Stop folding at the first mismatch.
pub fn starts_with_folded(text: &str, prefix_folded: &str) -> bool {
    let mut text = text.chars().map(fold);
    prefix_folded.chars().all(|wanted| text.next() == Some(wanted))
}

/// Case-insensitive substring test. `needle_folded` must already be passed through
/// [`fold_case`], so a filter typed once is folded once rather than per row.
pub fn contains_folded(haystack: &str, needle_folded: &str) -> bool {
    if needle_folded.is_empty() {
        return true;
    }

    // A pasted command line can have thousands of identical characters. Use the standard
    // substring search for long filters to avoid comparing the same prefix at every position.
    if needle_folded.len() > 32 {
        return fold_case(haystack).contains(needle_folded);
    }

    if haystack.is_ascii() {
        let (hay, needle) = (haystack.as_bytes(), needle_folded.as_bytes());
        // ASCII text never contains a needle with any other character.
        if needle.len() > hay.len() || !needle_folded.is_ascii() {
            return false;
        }

        return hay
            .windows(needle.len())
            .any(|window| window.iter().zip(needle).all(|(a, b)| a.to_ascii_uppercase() == *b));
    }

    // A single character can change UTF-8 length when folded (e.g. long s to S).
    // Work at character boundaries, without allocating two character arrays per cell.
    let mut needle = needle_folded.chars();
    let first = needle.next().unwrap(); // non-empty
    let mut text = haystack.chars();
    while let Some(c) = text.next() {
        if fold(c) == first && starts_with_folded(text.as_str(), needle.as_str()) {
            return true;
        }
    }
    false
}

/// Bounds-checked little-endian field readers for buffers that come from the kernel,
/// drivers or files. A read past the end yields `None` instead of touching memory.
pub mod bytes {
    pub fn u8_at(data: &[u8], offset: usize) -> Option<u8> {
        data.get(offset).copied()
    }

    pub fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
        Some(u16::from_le_bytes(data.get(offset..offset.checked_add(2)?)?.try_into().ok()?))
    }

    pub fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
        Some(u32::from_le_bytes(data.get(offset..offset.checked_add(4)?)?.try_into().ok()?))
    }

    pub fn i32_at(data: &[u8], offset: usize) -> Option<i32> {
        u32_at(data, offset).map(|value| value as i32)
    }

    pub fn u64_at(data: &[u8], offset: usize) -> Option<u64> {
        Some(u64::from_le_bytes(data.get(offset..offset.checked_add(8)?)?.try_into().ok()?))
    }

    pub fn i64_at(data: &[u8], offset: usize) -> Option<i64> {
        u64_at(data, offset).map(|value| value as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_insensitive_helpers_match_ordinal_ignore_case() {
        assert!(eq_ignore_case("Explorer.EXE", "explorer.exe"));
        assert!(eq_ignore_case("Élan", "éLAN"));
        assert!(!eq_ignore_case("abc", "abd"));
        assert_eq!(cmp_ignore_case("alpha", "BETA"), Ordering::Less);
        assert_eq!(cmp_ignore_case("same", "SAME"), Ordering::Equal);
        assert_eq!(cmp_ignore_case("ab", "abc"), Ordering::Less);
        assert!(contains_folded("C:\\Windows\\System32", &fold_case("system")));
        assert!(contains_folded("Ünïcode Name", &fold_case("ÜNÏ")));
        assert!(!contains_folded("short", &fold_case("much longer")));
        assert!(contains_folded("anything", ""));
    }

    #[test]
    fn searches_agree_with_folding_the_whole_string() {
        let long = "ſ".repeat(32768) + "é";
        assert!(contains_folded(&long, &("S".repeat(16384) + "É")));
        assert!(!contains_folded(&long, &("S".repeat(16384) + "X")));
        for text in ["", "Office", "À suivre", "ſtart", "Straße", "aAaÅ", "漢字 🐦", "ıéİ", "abcabcabc", "ȿ"] {
            let folded = fold_case(text);
            for term in ["", "I", "iÉ", "OFF", "office", "office2", "aA", "aaå", "à", "S", "start", "SS", "ßE", "字 🐦", "abcabc", "Ȿ"] {
                let needle = fold_case(term);
                assert_eq!(contains_folded(text, &needle), folded.contains(&needle), "{text} / {term}");
                assert_eq!(starts_with_folded(text, &needle), folded.starts_with(&needle), "{text} / {term}");
            }
        }
    }

    #[test]
    fn byte_readers_refuse_out_of_range_offsets() {
        let data = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(bytes::u16_at(&data, 0), Some(0x0201));
        assert_eq!(bytes::u32_at(&data, 4), Some(0x0807_0605));
        assert_eq!(bytes::u64_at(&data, 0), Some(0x0807_0605_0403_0201));
        assert_eq!(bytes::u32_at(&data, 5), None);
        assert_eq!(bytes::u64_at(&data, 1), None);
        assert_eq!(bytes::u16_at(&data, usize::MAX), None);
    }

    #[test]
    fn error_message_is_the_system_text() {
        assert_eq!(error_message(5), "Access is denied.");
    }
}
