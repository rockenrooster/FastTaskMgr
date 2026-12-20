//! Window plumbing: one window class whose procedure forwards to a Rust object, plus the
//! small helpers every window uses.
//!
//! Window procedures re-enter: sending a message, showing a menu or a message box all run
//! other handlers before returning. Handlers therefore take `&self` and keep their state in
//! `Cell`/`RefCell` with short borrows that never span a call into Windows.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{HFONT, InvalidateRect, RDW_ALLCHILDREN, RDW_UPDATENOW, RedrawWindow, ScreenToClient};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DBLCLKS, CreateWindowExW, DefWindowProcW, GWLP_USERDATA, GetClientRect, GetCursorPos, GetParent, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, HICON, IDC_ARROW, IsWindowVisible, LoadCursorW, MessageBoxW, RegisterClassExW, SW_ERASE, SW_HIDE, SW_INVALIDATE,
    SW_SCROLLCHILDREN, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOZORDER, ScrollWindowEx, SendMessageW, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
    ShowWindow, WM_NCCREATE, WM_NCDESTROY, WM_SETFONT, WNDCLASSEXW,
};
use windows_sys::core::PCWSTR;

use ftm_core::win::to_wide;

/// The class of every custom child window (pages, panes).
pub const PANEL_CLASS: PCWSTR = windows_sys::w!("FastTaskMgr.Panel");

/// A window's behaviour. Returning `None` lets the default procedure handle the message.
pub trait WindowProc {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT>;
}

pub fn instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(null()) }
}

pub fn register_class(name: PCWSTR, icon: HICON) {
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(dispatch),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: instance(),
        hIcon: icon,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        // Windows paint their whole client area themselves.
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: name,
        hIconSm: icon,
    };
    unsafe { RegisterClassExW(&class) };
}

unsafe extern "system" fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = lparam as *const CREATESTRUCTW;
            let pending = (*create).lpCreateParams as *mut Option<Rc<dyn WindowProc>>;
            // SAFETY: `create` below passes its own handler slot, alive for the call.
            if let Some(handler) = pending.as_mut().and_then(Option::take) {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(handler)) as isize);
            }
        }

        let slot = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Rc<dyn WindowProc>;
        if slot.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        // Cloned so the handler stays alive even if this very message destroys the window.
        let handler = Rc::clone(&*slot);
        let result = handler.message(hwnd, msg, wparam, lparam);
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(slot as *mut Rc<dyn WindowProc>));
        }
        result.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
    }
}

/// Creates a window of one of this app's classes, driven by `handler`.
#[allow(clippy::too_many_arguments)]
pub fn create(class: PCWSTR, title: &str, style: u32, ex_style: u32, bounds: RECT, parent: HWND, handler: Rc<dyn WindowProc>) -> HWND {
    // WM_NCCREATE takes the handler; from then on WM_NCDESTROY releases it, also when creating
    // the window fails later on. If it never gets that far, the handler is dropped here.
    let mut handler = Some(handler);
    unsafe {
        CreateWindowExW(
            ex_style,
            class,
            to_wide(title).as_ptr(),
            style,
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            parent,
            null_mut(),
            instance(),
            (&raw mut handler).cast::<c_void>(),
        )
    }
}

/// Creates a system control (button, edit, list view, ...) with a control id.
pub fn create_control(class: PCWSTR, text: &str, style: u32, ex_style: u32, parent: HWND, id: i32) -> HWND {
    unsafe { CreateWindowExW(ex_style, class, to_wide(text).as_ptr(), style, 0, 0, 0, 0, parent, id as isize as *mut c_void, instance(), null()) }
}

pub const fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT { left, top, right, bottom }
}

pub fn client_rect(hwnd: HWND) -> RECT {
    let mut bounds = rect(0, 0, 0, 0);
    unsafe { GetClientRect(hwnd, &mut bounds) };
    bounds
}

pub fn client_size(hwnd: HWND) -> (i32, i32) {
    let bounds = client_rect(hwnd);
    (bounds.right, bounds.bottom)
}

pub fn contains(bounds: &RECT, x: i32, y: i32) -> bool {
    x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom
}

pub fn intersects(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// Moves and sizes a child window. One that changes place is painted anew: left to itself,
/// Windows copies what is on screen at its old place, and when a column of controls moves, that
/// can already be the neighbour that was moved there before it. Nothing would repaint it.
pub fn move_window(hwnd: HWND, x: i32, y: i32, width: i32, height: i32) {
    let mut bounds = rect(0, 0, 0, 0);
    unsafe { GetWindowRect(hwnd, &mut bounds) };
    let mut place = POINT { x: bounds.left, y: bounds.top };
    unsafe { ScreenToClient(GetParent(hwnd), &mut place) };
    let picture = if (place.x, place.y) == (x, y) { 0 } else { SWP_NOCOPYBITS };
    unsafe { SetWindowPos(hwnd, null_mut(), x, y, width.max(0), height.max(0), SWP_NOZORDER | SWP_NOACTIVATE | picture) };
}

/// Scrolls all of a window down by `dy` pixels (up if negative): what is on it and its child
/// windows move as one picture, and only what comes into view is painted, right away.
pub fn scroll_contents(hwnd: HWND, dy: i32) {
    unsafe {
        ScrollWindowEx(hwnd, 0, dy, null(), null(), null_mut(), null_mut(), SW_SCROLLCHILDREN | SW_INVALIDATE | SW_ERASE);
        RedrawWindow(hwnd, null(), null_mut(), RDW_UPDATENOW | RDW_ALLCHILDREN);
    }
}

pub fn show(hwnd: HWND, visible: bool) {
    unsafe { ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
}

pub fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd) != 0 }
}

pub fn invalidate(hwnd: HWND) {
    unsafe { InvalidateRect(hwnd, null(), 0) };
}

pub fn invalidate_rect(hwnd: HWND, bounds: &RECT) {
    unsafe { InvalidateRect(hwnd, bounds, 0) };
}

pub fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    unsafe { SendMessageW(hwnd, msg, wparam, lparam) }
}

pub fn set_text(hwnd: HWND, text: &str) {
    unsafe { SetWindowTextW(hwnd, to_wide(text).as_ptr()) };
}

pub fn get_text(hwnd: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; length as usize + 1];
    let copied = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..(copied.max(0) as usize).min(buffer.len())])
}

pub fn set_font(hwnd: HWND, font: HFONT) {
    send(hwnd, WM_SETFONT, font as usize, 1);
}

pub fn loword(value: usize) -> u32 {
    (value & 0xFFFF) as u32
}

pub fn hiword(value: usize) -> u32 {
    ((value >> 16) & 0xFFFF) as u32
}

/// Signed x coordinate packed into an LPARAM.
pub fn x_of(lparam: LPARAM) -> i32 {
    (lparam & 0xFFFF) as u16 as i16 as i32
}

pub fn y_of(lparam: LPARAM) -> i32 {
    ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32
}

/// The cursor position in screen coordinates.
pub fn cursor_screen() -> (i32, i32) {
    let mut point = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut point) };
    (point.x, point.y)
}

/// The cursor position in a window's client coordinates.
pub fn cursor_client(hwnd: HWND) -> (i32, i32) {
    let (x, y) = cursor_screen();
    let mut point = POINT { x, y };
    unsafe { ScreenToClient(hwnd, &mut point) };
    (point.x, point.y)
}

pub fn ctrl_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL as i32) < 0 }
}

/// Shows a message box owned by `owner`; returns the button id (IDYES, IDOK, ...).
pub fn message_box(owner: HWND, text: &str, title: &str, flags: u32) -> i32 {
    unsafe { MessageBoxW(owner, to_wide(text).as_ptr(), to_wide(title).as_ptr(), flags) }
}
