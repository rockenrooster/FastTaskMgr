//! The notification area icon, shown while "Hide when minimized" is on.

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows_sys::Win32::UI::WindowsAndMessaging::HICON;

use crate::app::WM_APP_TRAY;

const ICON_ID: u32 = 1;

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = ICON_ID;
    data
}

/// Shows the icon, or makes sure it is still there. False when Explorer did not take it (busy,
/// or not running).
pub fn show(hwnd: HWND, icon: HICON, tip: &str) -> bool {
    let mut data = data(hwnd);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    data.uCallbackMessage = WM_APP_TRAY;
    data.hIcon = icon;
    for (slot, unit) in data.szTip.iter_mut().take(127).zip(tip.encode_utf16()) {
        *slot = unit;
    }
    // Changing an icon the notification area does not know fails, and so does adding one twice.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 || Shell_NotifyIconW(NIM_ADD, &data) != 0 }
}

pub fn remove(hwnd: HWND) {
    let data = data(hwnd);
    unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
}
