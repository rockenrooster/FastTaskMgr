//! One running copy per user session. A second launch brings the running window forward
//! instead, through a registered message: the running window may be hidden in the tray (so
//! it is no process's visible main window) or elevated (so the window has to opt in to
//! messages from lower integrity levels).

use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId, ReleaseMutex, WaitForSingleObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, MSGFLT_ALLOW, PostMessageW,
    RegisterWindowMessageW,
};

use ftm_core::settings::dev_instance;
use ftm_core::win::{from_wide_nul, to_wide};

/// The main window's class.
pub const MAIN_CLASS: &str = "FastTaskMgr.Main";

pub fn window_title() -> String {
    match dev_instance() {
        Some(name) => format!("FastTaskMgr ({name})"),
        None => "FastTaskMgr".into(),
    }
}

fn mutex_name() -> String {
    // The same name the .NET builds used, so the two never run side by side.
    match dev_instance() {
        Some(name) => format!("Local\\FastTaskMgr.SingleInstance.{name}"),
        None => "Local\\FastTaskMgr.SingleInstance".into(),
    }
}

/// The message a second launch posts to the running window.
pub fn activation_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(to_wide("FastTaskMgr.ActivateInstance.6E1C2F3A").as_ptr()) })
}

/// Ownership of the single-instance slot, held for the life of the process.
pub struct InstanceGuard(HANDLE);

impl InstanceGuard {
    /// Takes the slot; `None` when another copy holds it.
    pub fn acquire() -> Option<InstanceGuard> {
        let handle = unsafe { CreateMutexW(std::ptr::null(), 1, to_wide(&mutex_name()).as_ptr()) };
        if handle.is_null() {
            return None;
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(InstanceGuard(handle))
    }

    /// Frees the slot (before relaunching elevated, so the elevated copy can take it).
    pub fn release(&self) {
        unsafe { ReleaseMutex(self.0) };
    }

    /// Takes the slot back after a declined elevation; false if another copy got it.
    pub fn reacquire(&self) -> bool {
        let status = unsafe { WaitForSingleObject(self.0, 0) };
        status == WAIT_OBJECT_0 || status == WAIT_ABANDONED
    }
}

/// Lets a second launch reach this window even when this copy runs elevated.
pub fn allow_activation(hwnd: HWND) {
    let message = activation_message();
    if message != 0 {
        unsafe { ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, std::ptr::null_mut()) };
    }
}

/// Asks the running copy to show its window.
pub fn activate_existing() {
    if activation_message() == 0 {
        return;
    }

    unsafe extern "system" fn visit(hwnd: HWND, _: LPARAM) -> i32 {
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 || pid == GetCurrentProcessId() {
                return 1;
            }

            let mut text = [0u16; 64];
            if GetWindowTextW(hwnd, text.as_mut_ptr(), text.len() as i32) <= 0 || from_wide_nul(&text) != window_title() {
                return 1;
            }
            let mut class = [0u16; 128];
            GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            let class = from_wide_nul(&class);
            // Also wake a .NET build's window (its class name starts with WindowsForms).
            if class == MAIN_CLASS || class.starts_with("WindowsForms") {
                // This launch holds the foreground right (the user just started it); pass it on.
                AllowSetForegroundWindow(pid);
                PostMessageW(hwnd, activation_message(), 0, 0);
            }
        }
        1
    }

    unsafe { EnumWindows(Some(visit), 0) };
}
