//! Whether somebody is using the PC.

use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsZoomed};

use crate::win::from_wide_nul;

#[derive(Clone, Copy, Debug, Default)]
pub struct Signals {
    pub display_off: bool,
    /// The session is locked, or another one is on the screen.
    pub locked: bool,
    /// Since the last keyboard or mouse input.
    pub idle: Duration,
    /// The window in focus fills its screen: a film, or a game played with a controller.
    pub full_screen: bool,
}

/// Windows' own "keep the display on" requests are left out: keep-awake tools hold one for hours.
pub fn is_away(signals: &Signals, after: Duration) -> bool {
    signals.display_off || signals.locked || (signals.idle >= after && !signals.full_screen)
}

/// Time since the last keyboard or mouse input in this session.
pub fn idle_time() -> Duration {
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return Duration::ZERO;
    }
    // Both count milliseconds in 32 bits, which start over after 49.7 days.
    Duration::from_millis(unsafe { GetTickCount() }.wrapping_sub(info.dwTime) as u64)
}

/// The program behind the window in focus.
pub fn program_in_front() -> Option<u32> {
    program_of(unsafe { GetForegroundWindow() })
}

/// The program a window belongs to. A classic console window has none: Windows names one of the
/// programs inside the console, so a look at a build's console would pass for using the build.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // a handle, which is never dereferenced
pub fn program_of(window: HWND) -> Option<u32> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    (pid != 0 && class_of(window) != "ConsoleWindowClass").then_some(pid)
}

fn class_of(window: HWND) -> String {
    let mut class = [0u16; 32];
    unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    from_wide_nul(&class)
}

/// Whether the window in focus covers its whole screen without being a maximized window.
pub fn foreground_fills_screen() -> bool {
    unsafe {
        let window = GetForegroundWindow();
        if window.is_null() || belongs_to_windows(&class_of(window)) {
            return false;
        }
        let mut bounds = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut monitor: MONITORINFO = std::mem::zeroed();
        monitor.cbSize = size_of::<MONITORINFO>() as u32;
        GetWindowRect(window, &mut bounds) != 0
            && GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut monitor) != 0
            && fills(&bounds, &monitor.rcMonitor, IsZoomed(window) != 0)
    }
}

/// The desktop, in focus after a click on it, and the lock screen and Start menu cover the screen
/// too. (A Store app's own window is an "ApplicationFrameWindow".)
fn belongs_to_windows(class: &str) -> bool {
    matches!(class, "Progman" | "WorkerW" | "Windows.UI.Core.CoreWindow")
}

/// On a screen without a taskbar a maximized window covers everything as well, but its frame
/// sticks out on all sides. A full-screen window that counts as maximized fits exactly.
fn fills(window: &RECT, screen: &RECT, maximized: bool) -> bool {
    let covers = window.left <= screen.left && window.top <= screen.top && window.right >= screen.right && window.bottom >= screen.bottom;
    let exact = window.left == screen.left && window.top == screen.top && window.right == screen.right && window.bottom == screen.bottom;
    if maximized { exact } else { covers }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn away_after_a_while_without_input() {
        let idle = |seconds: u64, full_screen: bool| Signals { idle: Duration::from_secs(seconds), full_screen, ..Signals::default() };
        assert!(!is_away(&idle(0, false), 5 * MINUTE));
        assert!(!is_away(&idle(299, false), 5 * MINUTE));
        assert!(is_away(&idle(300, false), 5 * MINUTE));
        // Watching a film, until the display goes off or the PC is locked.
        assert!(!is_away(&idle(7200, true), 5 * MINUTE));
        assert!(is_away(&Signals { display_off: true, ..idle(7200, true) }, 5 * MINUTE));
        assert!(is_away(&Signals { locked: true, ..idle(0, true) }, 5 * MINUTE));
        // Back: any input resets the time.
        assert!(!is_away(&idle(1, false), 5 * MINUTE));
    }

    #[test]
    fn full_screen_is_not_the_same_as_maximized() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        let screen = rect(2560, 0, 4480, 1080);
        assert!(fills(&screen, &screen, false));
        assert!(fills(&screen, &screen, true)); // a Store app in full-screen mode
        assert!(!fills(&rect(2552, -8, 4488, 1088), &screen, true)); // maximized, no taskbar there
        assert!(!fills(&rect(2552, -8, 4488, 1048), &screen, true)); // maximized above a taskbar
        assert!(!fills(&rect(2600, 40, 4000, 900), &screen, false));
    }

    #[test]
    fn the_lock_screen_is_no_film() {
        assert!(belongs_to_windows("Windows.UI.Core.CoreWindow") && belongs_to_windows("WorkerW"));
        assert!(!belongs_to_windows("ApplicationFrameWindow") && !belongs_to_windows("Chrome_WidgetWin_1"));
    }

    #[test]
    fn idle_time_is_plausible() {
        assert!(idle_time() < Duration::from_secs(50 * 24 * 3600));
        // Whatever is in front, these must not fail.
        foreground_fills_screen();
        assert_ne!(program_in_front(), Some(0));
        assert_eq!(program_of(std::ptr::null_mut()), None);
    }
}
