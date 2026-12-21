//! The notification area icon, shown while "Hide when minimized" is on.

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows_sys::Win32::UI::WindowsAndMessaging::HICON;

use ftm_core::format::fixed;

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

/// The icon's tooltip: the app, CPU and memory in percent if known, and the background cores.
pub fn tip(title: &str, figures: Option<(f64, f64)>, cores: Option<&str>) -> String {
    let figures = figures.map(|(cpu, memory)| format!("CPU {}%  Memory {}%", fixed(cpu, 0), fixed(memory, 0)));
    let lines = [Some(title), figures.as_deref(), cores];
    lines.into_iter().flatten().collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cores::{State, tooltip};

    #[test]
    fn the_tooltip_has_only_lines_that_say_something_and_fits() {
        assert_eq!(tip("FastTaskMgr Rust", None, None), "FastTaskMgr Rust");
        assert_eq!(tip("FastTaskMgr Rust", Some((12.4, 67.5)), None), "FastTaskMgr Rust\nCPU 12%  Memory 68%");
        for state in [State::Off, State::Limited, State::Away, State::Paused, State::Elsewhere] {
            let text = tip(ftm_core::PRODUCT_NAME, Some((100.0, 100.0)), tooltip(state));
            assert!(text.len() <= 127, "Windows cuts it off: {text}");
        }
    }
}
