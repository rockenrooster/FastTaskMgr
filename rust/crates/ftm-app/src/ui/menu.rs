//! Popup (context) menus: build, show, get back the chosen command id.

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, HMENU, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx,
};

use ftm_core::win::to_wide;

pub struct Menu(HMENU);

impl Default for Menu {
    fn default() -> Self {
        Self::new()
    }
}

impl Menu {
    pub fn new() -> Self {
        Self(unsafe { CreatePopupMenu() })
    }

    /// Adds a command. Ampersands are shown literally rather than as accelerator marks.
    pub fn item(&self, id: u32, text: &str, enabled: bool) -> &Self {
        self.check(id, text, false, enabled)
    }

    /// Adds a command that is on or off, with a check mark for on.
    pub fn check(&self, id: u32, text: &str, checked: bool, enabled: bool) -> &Self {
        let text = to_wide(&text.replace('&', "&&"));
        let flags = MF_STRING | if enabled { 0 } else { MF_GRAYED } | if checked { MF_CHECKED } else { 0 };
        unsafe { AppendMenuW(self.0, flags, id as usize, text.as_ptr()) };
        self
    }

    pub fn separator(&self) -> &Self {
        unsafe { AppendMenuW(self.0, MF_SEPARATOR, 0, std::ptr::null()) };
        self
    }

    /// Adds a submenu, which this menu then owns.
    pub fn submenu(&self, text: &str, submenu: Menu, enabled: bool) -> &Self {
        let text = to_wide(&text.replace('&', "&&"));
        unsafe { AppendMenuW(self.0, MF_POPUP | if enabled { 0 } else { MF_GRAYED }, submenu.0 as usize, text.as_ptr()) };
        std::mem::forget(submenu); // destroyed with its parent
        self
    }

    /// Shows the menu at a screen position and returns the chosen id, or 0.
    pub fn track(&self, owner: HWND, x: i32, y: i32) -> u32 {
        unsafe {
            // Required so the menu closes when the user clicks elsewhere.
            SetForegroundWindow(owner);
            TrackPopupMenuEx(self.0, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, x, y, owner, std::ptr::null()) as u32
        }
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.0) };
    }
}

/// Where a context menu should open: the click position, or (for the keyboard's menu key,
/// which reports -1,-1) the given fallback point inside the window.
pub fn context_position(hwnd: HWND, x: i32, y: i32, fallback: &RECT) -> (i32, i32) {
    if x != -1 || y != -1 {
        return (x, y);
    }
    let mut point = POINT { x: fallback.left + 8, y: fallback.bottom };
    unsafe { ClientToScreen(hwnd, &mut point) };
    (point.x, point.y)
}
