//! Other programs' windows: finding the one that belongs to a process, and bringing it forward.

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SW_RESTORE, SetForegroundWindow, ShowWindowAsync, WS_EX_TOOLWINDOW,
};
use windows_sys::w;

use super::from_wide_nul;

/// The window a person would switch to for this process, the topmost if there are more: one that
/// Alt+Tab would show too.
pub fn main_window(pid: u32) -> Option<HWND> {
    struct Search {
        pid: u32,
        found: HWND,
    }

    unsafe extern "system" fn visit(hwnd: HWND, search: LPARAM) -> i32 {
        unsafe {
            // SAFETY: `search` is the one passed to EnumWindows below, alive for the call.
            let search = &mut *(search as *mut Search);
            let shown = IsWindowVisible(hwnd) != 0 && GetWindow(hwnd, GW_OWNER).is_null() && GetWindowTextLengthW(hwnd) > 0;
            if !shown || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0 || program_behind(hwnd) != search.pid {
                return 1;
            }
            search.found = hwnd;
            0
        }
    }

    let mut search = Search { pid, found: std::ptr::null_mut() };
    // From the front to the back.
    unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    (pid != 0 && !search.found.is_null()).then_some(search.found)
}

/// The frame of a Store app belongs to a Windows process that frames them all; the app is the one
/// behind the window inside.
unsafe fn program_behind(hwnd: HWND) -> u32 {
    unsafe {
        let mut class = [0u16; 32];
        GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        let inside = from_wide_nul(&class) == "ApplicationFrameWindow";
        let window = if inside { FindWindowExW(hwnd, std::ptr::null_mut(), w!("Windows.UI.Core.CoreWindow"), std::ptr::null()) } else { hwnd };
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        pid
    }
}

/// Only works for the program in front, which may pass that on. False when Windows refuses.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // a handle, which is never dereferenced
pub fn bring_to_front(window: HWND) -> bool {
    unsafe {
        if IsIconic(window) != 0 {
            ShowWindowAsync(window, SW_RESTORE); // does not wait for a program that hangs
        }
        SetForegroundWindow(window) != 0
    }
}
