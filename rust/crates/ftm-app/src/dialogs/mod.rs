//! Modal dialogs.

pub mod affinity;
pub mod programs;

use std::cell::Cell;
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetActiveWindow, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, GetMessageW, GetWindowRect, IsDialogMessageW, MSG, PostQuitMessage, SW_SHOW, ShowWindow, TranslateMessage, WS_CAPTION,
    WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU,
};

use crate::app::app;
use crate::ui::theme::style_frame;
use crate::ui::win::{self, PANEL_CLASS, WindowProc, rect};

/// Creates a dialog window over the middle of its owner. Null when that fails.
fn create(owner: HWND, title: &str, client_width: i32, client_height: i32, handler: Rc<dyn WindowProc>) -> HWND {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let ex_style = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
    let mut frame = rect(0, 0, client_width, client_height);
    unsafe { AdjustWindowRectExForDpi(&mut frame, style, 0, ex_style, app().metrics.get().dpi) };
    let (width, height) = (frame.right - frame.left, frame.bottom - frame.top);
    let mut owner_bounds = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetWindowRect(owner, &mut owner_bounds) };
    let left = owner_bounds.left + (owner_bounds.right - owner_bounds.left - width) / 2;
    let top = owner_bounds.top + (owner_bounds.bottom - owner_bounds.top - height) / 2;
    let hwnd = win::create(PANEL_CLASS, title, style, ex_style, rect(left, top, left + width, top + height), owner, handler);
    if !hwnd.is_null() {
        style_frame(hwnd, app().theme.get().dark);
    }
    hwnd
}

/// Shows the dialog and runs it until `done`, with its owner disabled; then destroys it.
fn run(owner: HWND, hwnd: HWND, focus: HWND, done: &Cell<bool>) {
    unsafe {
        EnableWindow(owner, 0);
        ShowWindow(hwnd, SW_SHOW);
        SetFocus(focus);
        let mut msg: MSG = std::mem::zeroed();
        while !done.get() {
            let status = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
            if status <= 0 {
                // WM_QUIT: pass it on to the main loop once the dialog is gone.
                PostQuitMessage(msg.wParam as i32);
                break;
            }
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // Re-enable the owner first, or Windows activates some other application.
        EnableWindow(owner, 1);
        SetActiveWindow(owner);
        DestroyWindow(hwnd);
    }
}
