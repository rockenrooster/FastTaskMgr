//! Flat, theme-aware buttons and check boxes. They are real BUTTON controls (keyboard,
//! focus and accessibility come from Windows) drawn by the app, with distinct hover and
//! pressed states in both themes.

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DrawFocusRect, GetDC, ReleaseDC, SelectObject};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, WM_MOUSELEAVE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BN_CLICKED, BS_OWNERDRAW, GWLP_USERDATA, GetWindowLongPtrW, SetWindowLongPtrW, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NCDESTROY, WS_CHILD,
    WS_TABSTOP, WS_VISIBLE,
};
use windows_sys::w;

use super::gdi::{draw_text, fill, frame, rgb, set_text_style, text_width};
use super::win::{create_control, get_text, hiword, invalidate, loword};
use crate::app::app;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// Toolbar and form buttons.
    Tool = 0,
    /// Destructive actions (End task).
    Danger = 1,
    /// Navigation items: left-aligned, and one of them is checked.
    Nav = 2,
    /// A check box; [`toggle`] it on BN_CLICKED.
    Check = 3,
}

// The control's state lives in its user data: kind in the low bits, then flags.
const KIND_MASK: isize = 0xF;
const CHECKED: isize = 0x10;
const MARKER: isize = 0x20;
const HOT: isize = 0x40;

fn state(hwnd: HWND) -> isize {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
}

fn set_flag(hwnd: HWND, flag: isize, on: bool) {
    let before = state(hwnd);
    let after = if on { before | flag } else { before & !flag };
    if after != before {
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, after) };
        invalidate(hwnd);
    }
}

pub fn create(parent: HWND, id: i32, text: &str, kind: ButtonKind) -> HWND {
    let hwnd = create_control(w!("BUTTON"), text, WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32, 0, parent, id);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, kind as isize);
        SetWindowSubclass(hwnd, Some(hover_proc), 1, 0);
    }
    hwnd
}

/// Marks a navigation button as the current page, or sets a check box.
pub fn set_checked(hwnd: HWND, checked: bool) {
    set_flag(hwnd, CHECKED, checked);
}

pub fn is_checked(hwnd: HWND) -> bool {
    state(hwnd) & CHECKED != 0
}

pub fn toggle(hwnd: HWND) {
    set_checked(hwnd, !is_checked(hwnd));
}

/// The control id when a WM_COMMAND is a click (mouse or space bar). The second click of a
/// double-click on an owner-drawn button arrives as BN_DOUBLECLICKED instead, so a toolbar
/// action runs once however fast it is clicked. Check boxes still toggle on both clicks.
pub fn clicked(wparam: WPARAM) -> Option<i32> {
    (hiword(wparam) == BN_CLICKED).then(|| loword(wparam) as i32)
}

/// Shows or hides the small dot that flags something waiting (an update).
pub fn set_marker(hwnd: HWND, marker: bool) {
    set_flag(hwnd, MARKER, marker);
}

/// Width that fits the control's text with comfortable padding (buttons never go under the
/// classic minimum button width).
pub fn preferred_width(hwnd: HWND) -> i32 {
    let metrics = app().metrics.get();
    let text = get_text(hwnd);
    let width = unsafe {
        let hdc = GetDC(hwnd);
        let previous = SelectObject(hdc, metrics.font);
        let width = text_width(hdc, &text);
        SelectObject(hdc, previous);
        ReleaseDC(hwnd, hdc);
        width
    };
    if state(hwnd) & KIND_MASK == ButtonKind::Check as isize {
        return metrics.px(CHECK_BOX) + metrics.px(8) + width + metrics.px(6);
    }
    (width + metrics.px(22)).max(metrics.px(75))
}

/// Check box square at 100% scale. Scaled as a whole: 16 times a rounded 1 px is too big
/// at fractional scales.
const CHECK_BOX: i32 = 16;

// Owner-drawn buttons are not told about hovering, so track it here.
unsafe extern "system" fn hover_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE if state(hwnd) & HOT == 0 => {
                set_flag(hwnd, HOT, true);
                let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut track);
            }
            WM_MOUSELEAVE => set_flag(hwnd, HOT, false),
            // A standard check box toggles on each click of a double-click; an owner-drawn
            // button would only report the second one as a double-click.
            WM_LBUTTONDBLCLK if state(hwnd) & KIND_MASK == ButtonKind::Check as isize => {
                return DefSubclassProc(hwnd, WM_LBUTTONDOWN, wparam, lparam);
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(hover_proc), 1);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// Paints a button or check box; call from the parent's WM_DRAWITEM.
pub fn draw(item: &DRAWITEMSTRUCT) {
    let flags = state(item.hwndItem);
    if flags & KIND_MASK == ButtonKind::Check as isize {
        draw_check(item, flags);
        return;
    }

    let theme = app().theme.get();
    let metrics = app().metrics.get();
    let kind = flags & KIND_MASK;
    let pressed = item.itemState & ODS_SELECTED != 0;
    let disabled = item.itemState & ODS_DISABLED != 0;
    let hot = flags & HOT != 0 && !disabled;
    let checked = flags & CHECKED != 0;
    let hdc = item.hDC;
    let bounds = item.rcItem;

    let (back, border, text_color) = if kind == ButtonKind::Danger as isize {
        let back = if disabled {
            theme.panel
        } else if pressed {
            theme.danger_pressed
        } else if hot {
            theme.danger_hover
        } else {
            theme.danger
        };
        (back, if (hot || pressed) && !disabled { rgb(255, 150, 150) } else if disabled { theme.border } else { back }, if disabled { theme.dim } else { rgb(255, 255, 255) })
    } else {
        let back = if pressed && !disabled {
            theme.pressed
        } else if hot {
            theme.hover
        } else if checked {
            theme.selected
        } else {
            theme.panel
        };
        // Navigation items stand out by their fill alone, as in the .NET app.
        let border = if kind == ButtonKind::Nav as isize {
            back
        } else if (hot || pressed) && !disabled {
            theme.accent
        } else {
            theme.border
        };
        (back, border, if disabled { theme.dim } else { theme.fore })
    };

    fill(hdc, &bounds, back);
    frame(hdc, &bounds, border);

    let nav = kind == ButtonKind::Nav as isize;
    if nav && checked {
        // The current page: an accent bar, and bold text.
        let inset = (bounds.bottom - bounds.top) / 4;
        fill(hdc, &RECT { left: bounds.left, top: bounds.top + inset, right: bounds.left + metrics.px(3), bottom: bounds.bottom - inset }, theme.accent);
    }

    let previous = unsafe { SelectObject(hdc, if nav && checked { metrics.bold } else { metrics.font }) };
    set_text_style(hdc, text_color);
    let text = get_text(item.hwndItem);
    let padding = metrics.px(if nav { 12 } else { 6 });
    let text_bounds = RECT { left: bounds.left + padding, top: bounds.top, right: bounds.right - padding, bottom: bounds.bottom };
    draw_text(hdc, &text, &text_bounds, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | if nav { DT_LEFT } else { DT_CENTER });
    unsafe { SelectObject(hdc, previous) };

    if flags & MARKER != 0 {
        // A small accent square reads as a dot at this size.
        let size = metrics.px(8);
        let left = bounds.right - size - metrics.px(12);
        let top = bounds.top + (bounds.bottom - bounds.top - size) / 2;
        fill(hdc, &RECT { left, top, right: left + size, bottom: top + size }, theme.accent);
    }

    if item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0 {
        let inset = metrics.px(3);
        let focus = RECT { left: bounds.left + inset, top: bounds.top + inset, right: bounds.right - inset, bottom: bounds.bottom - inset };
        unsafe { DrawFocusRect(hdc, &focus) };
    }
}

fn draw_check(item: &DRAWITEMSTRUCT, flags: isize) {
    let theme = app().theme.get();
    let metrics = app().metrics.get();
    let hdc = item.hDC;
    let bounds = item.rcItem;
    let pressed = item.itemState & ODS_SELECTED != 0;
    let disabled = item.itemState & ODS_DISABLED != 0;
    let hot = flags & HOT != 0 && !disabled;
    let checked = flags & CHECKED != 0;

    // The parent's background, so the control blends into the page.
    fill(hdc, &bounds, theme.back);

    let size = metrics.px(CHECK_BOX);
    let top = bounds.top + (bounds.bottom - bounds.top - size) / 2;
    let boxed = RECT { left: bounds.left + metrics.px(1), top, right: bounds.left + metrics.px(1) + size, bottom: top + size };
    let box_back = if checked && !disabled {
        if pressed { theme.pressed } else { theme.accent }
    } else if pressed {
        theme.pressed
    } else if hot {
        theme.hover
    } else {
        theme.panel
    };
    fill(hdc, &boxed, box_back);
    frame(hdc, &boxed, if hot || pressed { theme.accent } else if disabled { theme.border } else { theme.dim });
    if checked {
        let previous = unsafe { SelectObject(hdc, metrics.icon) };
        set_text_style(hdc, if disabled { theme.dim } else { rgb(255, 255, 255) });
        // U+E73E is the check mark glyph of the system's icon font.
        draw_text(hdc, "\u{E73E}", &boxed, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        unsafe { SelectObject(hdc, previous) };
    }

    let previous = unsafe { SelectObject(hdc, metrics.font) };
    set_text_style(hdc, if disabled { theme.dim } else { theme.fore });
    let text = get_text(item.hwndItem);
    let text_bounds = RECT { left: boxed.right + metrics.px(8), top: bounds.top, right: bounds.right, bottom: bounds.bottom };
    draw_text(hdc, &text, &text_bounds, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_END_ELLIPSIS);
    unsafe { SelectObject(hdc, previous) };

    if item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0 {
        let focus = RECT { left: text_bounds.left - metrics.px(2), top: bounds.top + metrics.px(1), right: bounds.right, bottom: bounds.bottom - metrics.px(1) };
        unsafe { DrawFocusRect(hdc, &focus) };
    }
}
