//! Shell helpers: launching things the way Explorer would, known folders, shortcut targets
//! and the "am I an administrator" check.

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::zeroed;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_PROC_NOT_FOUND, HANDLE, HWND, S_OK};
use windows_sys::Win32::Security::{CheckTokenMembership, CreateWellKnownSid, WinBuiltinAdministratorsSid};
use windows_sys::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_LocalAppData, FOLDERID_ProgramFiles, FOLDERID_Startup, SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
    SHGetKnownFolderPath, ShellExecuteExW,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::UI::WindowsAndMessaging::{HICON, SW_SHOWNORMAL};
use windows_sys::core::{GUID, HRESULT, PCWSTR};
use windows_sys::w;

use super::{from_wide_nul, from_wide_ptr, to_wide};
use crate::{Error, Result};

thread_local! {
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

/// Initializes COM on this thread the first time a shell call needs it, so threads that
/// never touch the shell (and app startup) do not pay for loading it.
pub fn ensure_com() {
    COM_READY.with(|ready| {
        if !ready.get() {
            unsafe { CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
            ready.set(true);
        }
    });
}

/// Launches a file, program or URL through the shell. `verb` is e.g. "runas" or
/// "properties"; errors come back as values rather than shell error dialogs.
pub fn shell_execute(file: &str, parameters: Option<&str>, verb: Option<&str>) -> Result<()> {
    ensure_com();
    let file = to_wide(file);
    let parameters = parameters.map(to_wide);
    let verb_wide = verb.map(to_wide);
    let mut info: SHELLEXECUTEINFOW = unsafe { zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    // NOASYNC: finish launching before returning, because the caller may exit right away.
    info.fMask = SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC;
    if verb.is_some_and(|verb| verb.eq_ignore_ascii_case("properties")) {
        // "properties" is a shortcut-menu verb, not a registered one.
        info.fMask |= SEE_MASK_INVOKEIDLIST;
    }
    info.lpFile = file.as_ptr();
    info.lpParameters = parameters.as_ref().map_or(null(), |text| text.as_ptr());
    info.lpVerb = verb_wide.as_ref().map_or(null(), |text| text.as_ptr());
    info.nShow = SW_SHOWNORMAL;
    if unsafe { ShellExecuteExW(&mut info) } != 0 { Ok(()) } else { Err(Error::last()) }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KnownFolder {
    LocalAppData,
    ProgramFiles,
    Startup,
    CommonStartup,
}

pub fn known_folder(folder: KnownFolder) -> Option<String> {
    let id: &GUID = match folder {
        KnownFolder::LocalAppData => &FOLDERID_LocalAppData,
        KnownFolder::ProgramFiles => &FOLDERID_ProgramFiles,
        KnownFolder::Startup => &FOLDERID_Startup,
        KnownFolder::CommonStartup => &FOLDERID_CommonStartup,
    };
    let mut path: *mut u16 = null_mut();
    let status = unsafe { SHGetKnownFolderPath(id, 0, null_mut::<c_void>() as HANDLE, &mut path) };
    let result = if status == S_OK { Some(unsafe { from_wide_ptr(path) }) } else { None };
    unsafe { CoTaskMemFree(path.cast()) };
    result.filter(|path| !path.is_empty())
}

/// True when this process holds an enabled Administrators group, i.e. it is elevated.
pub fn is_administrator() -> bool {
    let mut sid = [0u8; 68]; // SECURITY_MAX_SID_SIZE
    let mut size = sid.len() as u32;
    let mut member = 0;
    unsafe {
        CreateWellKnownSid(WinBuiltinAdministratorsSid, null_mut(), sid.as_mut_ptr().cast(), &mut size) != 0
            && CheckTokenMembership(null_mut(), sid.as_mut_ptr().cast(), &mut member) != 0
            && member != 0
    }
}

#[repr(C)]
pub(super) struct UnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

// Only GetPath is called; it is the first method after IUnknown.
#[repr(C)]
struct ShellLinkVtbl {
    unknown: UnknownVtbl,
    get_path: unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> HRESULT,
}

// IPersist::GetClassID, then IPersistFile::IsDirty and Load.
#[repr(C)]
struct PersistFileVtbl {
    unknown: UnknownVtbl,
    get_class_id: usize,
    is_dirty: usize,
    load: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> HRESULT,
}

const CLSID_SHELL_LINK: GUID = GUID { data1: 0x0002_1401, data2: 0, data3: 0, data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
const IID_SHELL_LINK_W: GUID = GUID { data1: 0x0002_14F9, data2: 0, data3: 0, data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
const IID_PERSIST_FILE: GUID = GUID { data1: 0x0000_010B, data2: 0, data3: 0, data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };

/// A COM interface pointer released on drop.
pub(super) struct ComPtr(pub(super) *mut c_void);

impl ComPtr {
    /// # Safety
    /// The pointer is a COM object whose interface starts with the methods in `T`.
    pub(super) unsafe fn vtbl<T>(&self) -> &T {
        // SAFETY: a COM object starts with a pointer to its vtable.
        unsafe { &**(self.0 as *const *const T) }
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { (self.vtbl::<UnknownVtbl>().release)(self.0) };
        }
    }
}

/// Reads a shortcut's target path through the shell's own .lnk parser. `None` when the
/// file is unreadable or is not a file shortcut.
pub fn resolve_shortcut(shortcut_path: &str) -> Option<String> {
    ensure_com();
    unsafe {
        let mut link = ComPtr(null_mut());
        if CoCreateInstance(&CLSID_SHELL_LINK, null_mut(), CLSCTX_INPROC_SERVER, &IID_SHELL_LINK_W, &mut link.0) != S_OK || link.0.is_null() {
            return None;
        }

        let mut persist = ComPtr(null_mut());
        if (link.vtbl::<UnknownVtbl>().query_interface)(link.0, &IID_PERSIST_FILE, &mut persist.0) != S_OK || persist.0.is_null() {
            return None;
        }

        const STGM_READ: u32 = 0;
        if (persist.vtbl::<PersistFileVtbl>().load)(persist.0, to_wide(shortcut_path).as_ptr(), STGM_READ) != S_OK {
            return None;
        }

        let mut target = [0u16; 1024];
        if (link.vtbl::<ShellLinkVtbl>().get_path)(link.0, target.as_mut_ptr(), target.len() as i32, null_mut(), 0) < 0 {
            return None;
        }

        Some(from_wide_nul(&target)).filter(|path| !path.is_empty())
    }
}

/// Percent-encodes everything except RFC 3986 unreserved characters, like
/// `Uri.EscapeDataString`.
pub fn escape_data_string(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            escaped.push(byte as char);
        } else {
            escaped.push('%');
            escaped.push(char::from_digit((byte >> 4) as u32, 16).unwrap_or('0').to_ascii_uppercase());
            escaped.push(char::from_digit((byte & 0xF) as u32, 16).unwrap_or('0').to_ascii_uppercase());
        }
    }
    escaped
}

pub fn search_online(query: &str) -> Result<()> {
    shell_execute(&format!("https://www.bing.com/search?q={}", escape_data_string(query)), None, None)
}

/// Windows' own Run dialog, as Win+R opens it. Programs get this app's rights, and the dialog says
/// so when those are an administrator's.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // a handle, which is never dereferenced
pub fn show_run_dialog(owner: HWND, title: &str) -> Result<()> {
    type RunFileDlg = unsafe extern "system" fn(HWND, HICON, PCWSTR, PCWSTR, PCWSTR, u32);
    const RUN_FILE_DLG: usize = 61; // the shell exports it by number only

    ensure_com();
    let folder = to_wide(&std::env::var("USERPROFILE").unwrap_or_default());
    unsafe {
        let shell = LoadLibraryExW(w!("shell32.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        let Some(show) = (!shell.is_null()).then(|| GetProcAddress(shell, RUN_FILE_DLG as *const u8)).flatten() else {
            return Err(Error::win32(ERROR_PROC_NOT_FOUND));
        };
        // SAFETY: not documented, but this is the signature of the function behind the number.
        let show = std::mem::transmute::<unsafe extern "system" fn() -> isize, RunFileDlg>(show);
        // Without a text of its own it explains itself in the user's language.
        show(owner, null_mut(), folder.as_ptr(), to_wide(title).as_ptr(), null(), 0);
    }
    Ok(())
}

/// Opens Explorer with the file selected.
pub fn open_file_location(path: &str) -> Result<()> {
    shell_execute("explorer.exe", Some(&format!("/select,\"{path}\"")), None)
}

pub fn show_properties(path: &str) -> Result<()> {
    shell_execute(path, None, Some("properties"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_uri_escape_data_string() {
        assert_eq!(escape_data_string("svchost"), "svchost");
        assert_eq!(escape_data_string("a b&c/d"), "a%20b%26c%2Fd");
        assert_eq!(escape_data_string("é"), "%C3%A9");
    }

    #[test]
    fn known_folders_resolve() {
        assert!(known_folder(KnownFolder::LocalAppData).is_some());
        assert!(known_folder(KnownFolder::Startup).is_some());
        assert!(known_folder(KnownFolder::ProgramFiles).is_some_and(|path| path.contains("Program Files")));
    }
}
