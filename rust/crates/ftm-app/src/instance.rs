//! One running copy per user session. A second launch brings the running window forward
//! instead, through a registered message: the running window may be hidden in the tray (so
//! it is no process's visible main window) or elevated (so the window has to opt in to
//! messages from lower integrity levels).
//!
//! The .NET FastTaskMgr can run at the same time: its mutex, message and window title differ
//! from these, so neither app mistakes the other for its running copy.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, ReleaseMutex, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, MSGFLT_ALLOW, PostMessageW,
    RegisterWindowMessageW, WM_CLOSE,
};

use ftm_core::settings::dev_instance;
use ftm_core::win::{eq_ignore_case, from_wide, from_wide_nul, open_process, to_wide};
use ftm_core::{PRODUCT_ID, PRODUCT_NAME};

/// The main window's class.
pub const MAIN_CLASS: &str = "FastTaskMgr.Main";

pub fn window_title() -> String {
    match dev_instance() {
        Some(name) => format!("{PRODUCT_NAME} ({name})"),
        None => PRODUCT_NAME.into(),
    }
}

fn mutex_name() -> String {
    // The .NET app's is Local\FastTaskMgr.SingleInstance.
    match dev_instance() {
        Some(name) => format!("Local\\{PRODUCT_ID}.SingleInstance.{name}"),
        None => format!("Local\\{PRODUCT_ID}.SingleInstance"),
    }
}

/// The message a second launch posts to the running window.
pub fn activation_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(to_wide(&format!("{PRODUCT_ID}.ActivateInstance.6E1C2F3A")).as_ptr()) })
}

/// Ownership of the single-instance slot, held for the life of the process.
pub struct InstanceGuard(HANDLE);

impl InstanceGuard {
    /// Takes the slot; `None` when another copy is running, which has then been asked to show its
    /// window, unless this one would not have shown one either (`quiet`). Owning the mutex is what counts, not that it exists: a copy that is closing, or
    /// has started an elevated one in its place, still has it for a moment. A holder without a
    /// window is starting or closing, so wait for it to become one or the other.
    pub fn acquire(quiet: bool) -> Option<InstanceGuard> {
        let name = to_wide(&mutex_name());
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut guard: Option<InstanceGuard> = None;
        loop {
            if guard.is_none() {
                // Null when the holder runs as someone this copy may not share objects with.
                guard = Some(unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) }).filter(|handle| !handle.is_null()).map(InstanceGuard);
            }
            if guard.as_ref().is_some_and(InstanceGuard::take) {
                return guard;
            }
            if (!quiet && activate_existing()) || Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn take(&self) -> bool {
        matches!(unsafe { WaitForSingleObject(self.0, 0) }, WAIT_OBJECT_0 | WAIT_ABANDONED)
    }
}

impl Drop for InstanceGuard {
    // Explicitly, not by exiting: a process whose sampler thread is stuck in a driver cannot
    // finish exiting, and would keep the name alive.
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

/// Lets a second launch reach this window even when this copy runs elevated.
pub fn allow_activation(hwnd: HWND) {
    allow_message(hwnd, activation_message());
}

/// Lets a registered message from unelevated programs reach this window.
pub fn allow_message(hwnd: HWND, message: u32) {
    if message != 0 {
        unsafe { ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, std::ptr::null_mut()) };
    }
}

/// Asks the running copy to show its window. False when no copy has one.
pub fn activate_existing() -> bool {
    if activation_message() == 0 {
        return false;
    }

    unsafe extern "system" fn visit(hwnd: HWND, found: LPARAM) -> i32 {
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
            if from_wide_nul(&class) == MAIN_CLASS {
                // This launch holds the foreground right (the user just started it); pass it on.
                AllowSetForegroundWindow(pid);
                PostMessageW(hwnd, activation_message(), 0, 0);
                *(found as *mut bool) = true;
            }
        }
        1
    }

    let mut found = false;
    unsafe { EnumWindows(Some(visit), &mut found as *mut bool as LPARAM) };
    found
}

/// The main windows of other running copies of this app, whichever their file, hidden ones too, each
/// with its process.
fn other_copies() -> Vec<(HWND, u32)> {
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
        unsafe {
            let mut class = [0u16; 128];
            GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != GetCurrentProcessId() && from_wide_nul(&class) == MAIN_CLASS {
                (*(data as *mut Vec<(HWND, u32)>)).push((hwnd, pid));
            }
        }
        1
    }

    let mut windows: Vec<(HWND, u32)> = Vec::new();
    unsafe { EnumWindows(Some(visit), &mut windows as *mut Vec<(HWND, u32)> as LPARAM) };
    windows
}

/// Closes every running copy of this program in the session the way Exit does, also one hidden
/// in the tray, and waits for it. For the uninstaller: a running program cannot be deleted.
pub fn close_running(exe_path: &str, wait: Duration) {
    for (hwnd, pid) in other_copies() {
        let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, pid);
        let (mut path, mut length) = ([0u16; 1024], 1024u32);
        if process.is_valid()
            && unsafe { QueryFullProcessImageNameW(process.raw(), 0, path.as_mut_ptr(), &mut length) } != 0
            && eq_ignore_case(&from_wide(&path[..length as usize]), exe_path)
        {
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
                WaitForSingleObject(process.raw(), wait.as_millis() as u32);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PostQuitMessage, RegisterClassW, WM_DESTROY, WNDCLASSW};

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
        unsafe {
            if msg == WM_DESTROY {
                PostQuitMessage(0);
            }
            DefWindowProcW(hwnd, msg, w, l)
        }
    }

    /// Stands in for a running copy hidden in the tray: its window is never shown.
    #[test]
    #[ignore = "started by the test below"]
    fn hidden_copy() {
        unsafe {
            let class = to_wide(MAIN_CLASS);
            let mut info: WNDCLASSW = std::mem::zeroed();
            info.lpfnWndProc = Some(proc);
            info.lpszClassName = class.as_ptr();
            RegisterClassW(&info);
            let null = std::ptr::null_mut();
            CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, null, null, null, null);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null, 0, 0) > 0 {
                DispatchMessageW(&msg);
            }
        }
    }

    #[test]
    fn the_uninstaller_closes_a_copy_hidden_in_the_tray() {
        use std::os::windows::process::CommandExt;
        let exe = std::env::current_exe().expect("exe");
        let mut copy = std::process::Command::new(&exe)
            .args(["--exact", "instance::tests::hidden_copy", "--ignored"])
            .creation_flags(0x0800_0000)
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("copy");
        // On a busy PC it can take seconds to get its window.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !other_copies().iter().any(|(_, pid)| *pid == copy.id()) {
            assert!(Instant::now() < deadline && copy.try_wait().expect("state").is_none(), "no window");
            std::thread::sleep(Duration::from_millis(50));
        }
        close_running(r"C:\Other\FastTaskMgrRust.exe", Duration::from_secs(1));
        assert!(copy.try_wait().expect("state").is_none(), "another program's copy is left alone");
        close_running(&exe.to_string_lossy(), Duration::from_secs(30));
        let ended = copy.try_wait().expect("state").is_some();
        let _ = copy.kill();
        assert!(ended);
    }
}
