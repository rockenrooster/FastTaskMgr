//! The programs kept on the background cores: a list to add to and remove from.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{DT_EDITCONTROL, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DrawFocusRect, GetDC, ReleaseDC, SelectObject};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, ODT_LISTBOX};
use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_DONTADDTORECENT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OPENFILENAMEW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDCANCEL, IDOK, LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, LB_SETHORIZONTALEXTENT, LB_SETITEMHEIGHT, LBN_SELCHANGE, LBS_HASSTRINGS,
    LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, LBS_OWNERDRAWFIXED, MB_ICONINFORMATION, MB_OK, WM_CLOSE, WM_COMMAND, WM_DRAWITEM, WM_PAINT, WS_BORDER, WS_CHILD, WS_HSCROLL, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows_sys::w;

use ftm_core::cores::{Rules, is_refused, program_for};
use ftm_core::settings::Program;
use ftm_core::win::{from_wide_nul, to_wide};

use crate::app::app;
use crate::pages::common_message;
use crate::ui::button::{self, ButtonKind};
use crate::ui::gdi::{draw_text, fill, set_text_style, text_width, Paint};
use crate::ui::theme::{ControlStyle, style_control};
use crate::ui::win::{WindowProc, client_rect, create_control, hiword, loword, message_box, move_window, rect, send, set_font};

const ID_LIST: i32 = 50;
const ID_ADD: i32 = 51;
const ID_REMOVE: i32 = 52;
const TITLE: &str = "Programs on background cores";
const EXPLANATION: &str = "These programs and everything they start stay on the background cores while you use the PC. It is enough to list the one that starts the others, such as a terminal, a coding agent or a build tool. Running programs can also be added by right-clicking them on the Processes page.";
/// Between a program's name and its folder, at 100%.
const GAP: i32 = 12;

struct Dialog {
    hwnd: Cell<HWND>,
    list: Cell<HWND>,
    remove: Cell<HWND>,
    programs: RefCell<Vec<Program>>,
    done: Cell<bool>,
    accepted: Cell<bool>,
}

impl Dialog {
    /// Shows the programs, with the one at `selected` (or the last) selected.
    fn fill_list(&self, selected: usize) {
        let list = self.list.get();
        let programs = self.programs.borrow();
        send(list, LB_RESETCONTENT, 0, 0);
        let mut widest = 0;
        unsafe {
            let hdc = GetDC(list);
            let previous = SelectObject(hdc, app().metrics.get().font);
            for program in &*programs {
                widest = widest.max(text_width(hdc, &program.exe) + text_width(hdc, &program.folder));
                // What a screen reader says; the row is drawn by draw_row.
                send(list, LB_ADDSTRING, 0, to_wide(&format!("{} in {}", program.exe, program.folder)).as_ptr() as isize);
            }
            SelectObject(hdc, previous);
            ReleaseDC(list, hdc);
        }
        send(list, LB_SETHORIZONTALEXTENT, (widest + app().metrics.get().px(GAP + 16)) as usize, 0);
        if !programs.is_empty() {
            send(list, LB_SETCURSEL, selected.min(programs.len() - 1), 0);
        }
        unsafe { EnableWindow(self.remove.get(), !programs.is_empty() as i32) };
    }

    fn add(&self) {
        let Some(path) = pick_program(self.hwnd.get()) else {
            return;
        };
        let Some(program) = program_for(&path) else {
            return;
        };
        if is_refused(&program.exe) {
            let text = format!("{} cannot be limited: almost everything on this PC is started from it or depends on it.", program.exe);
            message_box(self.hwnd.get(), &text, TITLE, MB_OK | MB_ICONINFORMATION);
            return;
        }
        let covered = self.programs.borrow().iter().position(|known| Rules::new(std::slice::from_ref(known)).matches(&path));
        let index = covered.unwrap_or_else(|| {
            self.programs.borrow_mut().push(program);
            usize::MAX
        });
        self.fill_list(index);
    }

    fn remove(&self) {
        let Ok(index) = usize::try_from(send(self.list.get(), LB_GETCURSEL, 0, 0)) else {
            return;
        };
        if index < self.programs.borrow().len() {
            self.programs.borrow_mut().remove(index);
            self.fill_list(index);
        }
    }

    /// The system's own colors for a selected row cannot be read in dark mode.
    fn draw_row(&self, item: &DRAWITEMSTRUCT) {
        let (theme, metrics) = (app().theme.get(), app().metrics.get());
        fill(item.hDC, &item.rcItem, if item.itemState & ODS_SELECTED != 0 { theme.selected } else { theme.panel });
        let programs = self.programs.borrow();
        let Some(program) = programs.get(item.itemID as usize) else {
            return; // an empty list
        };
        let previous = unsafe { SelectObject(item.hDC, metrics.font) };
        let mut text = rect(item.rcItem.left + metrics.px(8), item.rcItem.top, item.rcItem.right, item.rcItem.bottom);
        set_text_style(item.hDC, theme.fore);
        draw_text(item.hDC, &program.exe, &text, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        text.left += text_width(item.hDC, &program.exe) + metrics.px(GAP);
        set_text_style(item.hDC, theme.dim);
        draw_text(item.hDC, &program.folder, &text, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        unsafe { SelectObject(item.hDC, previous) };
        if item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0 {
            unsafe { DrawFocusRect(item.hDC, &item.rcItem) };
        }
    }

    fn paint(&self, hwnd: HWND) {
        let (theme, metrics) = (app().theme.get(), app().metrics.get());
        let paint = Paint::begin(hwnd);
        let bounds = client_rect(hwnd);
        fill(paint.hdc, &paint.dirty(), theme.back);
        let previous = unsafe { SelectObject(paint.hdc, metrics.font) };
        set_text_style(paint.hdc, theme.fore);
        let text = rect(metrics.px(12), metrics.px(10), bounds.right - metrics.px(12), metrics.px(10) + metrics.line * 3);
        draw_text(paint.hdc, EXPLANATION, &text, DT_LEFT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX);
        unsafe { SelectObject(paint.hdc, previous) };
    }
}

impl WindowProc for Dialog {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => {
                self.paint(hwnd);
                Some(0)
            }
            WM_DRAWITEM => {
                // SAFETY: WM_DRAWITEM carries a DRAWITEMSTRUCT.
                let item = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
                if item.CtlType != ODT_LISTBOX {
                    return common_message(hwnd, msg, wparam, lparam);
                }
                self.draw_row(item);
                Some(1)
            }
            WM_COMMAND => {
                match button::clicked(wparam) {
                    Some(ID_ADD) => self.add(),
                    Some(ID_REMOVE) => self.remove(),
                    Some(IDOK) => {
                        self.accepted.set(true);
                        self.done.set(true);
                    }
                    Some(IDCANCEL) => self.done.set(true),
                    _ => {}
                }
                if loword(wparam) as i32 == ID_LIST && hiword(wparam) == LBN_SELCHANGE {
                    unsafe { EnableWindow(self.remove.get(), 1) };
                }
                Some(0)
            }
            WM_CLOSE => {
                self.done.set(true);
                Some(0)
            }
            _ => common_message(hwnd, msg, wparam, lparam),
        }
    }
}

/// Shows the list; returns the changed one, or `None` when cancelled.
pub fn show(owner: HWND, programs: Vec<Program>) -> Option<Vec<Program>> {
    let metrics = app().metrics.get();
    let px = |value: i32| metrics.px(value);
    let dialog = Rc::new(Dialog {
        hwnd: Cell::new(std::ptr::null_mut()),
        list: Cell::new(std::ptr::null_mut()),
        remove: Cell::new(std::ptr::null_mut()),
        programs: RefCell::new(programs),
        done: Cell::new(false),
        accepted: Cell::new(false),
    });
    let (width, height) = (px(560), px(360));
    let hwnd = super::create(owner, TITLE, width, height, dialog.clone());
    if hwnd.is_null() {
        return None;
    }
    dialog.hwnd.set(hwnd);

    let (margin, button_height) = (px(12), px(30));
    let list_top = px(10) + metrics.line * 3 + px(6);
    let button_top = height - px(12) - button_height;
    let list_style = (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32;
    let list = create_control(w!("LISTBOX"), "", WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | WS_VSCROLL | WS_HSCROLL | list_style, 0, hwnd, ID_LIST);
    set_font(list, metrics.font);
    send(list, LB_SETITEMHEIGHT, 0, (metrics.line + px(8)) as isize);
    style_control(list, app().theme.get().dark, ControlStyle::Explorer);
    move_window(list, margin, list_top, width - margin * 2, button_top - px(10) - list_top);
    dialog.list.set(list);

    let add = button::create(hwnd, ID_ADD, "Add program...", ButtonKind::Tool);
    let add_width = button::preferred_width(add);
    move_window(add, margin, button_top, add_width, button_height);
    let remove = button::create(hwnd, ID_REMOVE, "Remove", ButtonKind::Tool);
    move_window(remove, margin + add_width + px(6), button_top, px(88), button_height);
    dialog.remove.set(remove);
    let ok = button::create(hwnd, IDOK, "OK", ButtonKind::Tool);
    move_window(ok, width - margin - px(88) * 2 - px(6), button_top, px(88), button_height);
    let cancel = button::create(hwnd, IDCANCEL, "Cancel", ButtonKind::Tool);
    move_window(cancel, width - margin - px(88), button_top, px(88), button_height);

    dialog.fill_list(0);
    super::run(owner, hwnd, if dialog.programs.borrow().is_empty() { add } else { list }, &dialog.done);
    dialog.accepted.get().then(|| dialog.programs.take())
}

/// Asks for a program file with the system's dialog.
fn pick_program(owner: HWND) -> Option<String> {
    let mut path = [0u16; 2048];
    let filter: Vec<u16> = "Programs (*.exe)\0*.exe\0\0".encode_utf16().collect();
    let title = to_wide("Add program");
    let mut request = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR | OFN_DONTADDTORECENT,
        ..Default::default()
    };
    (unsafe { GetOpenFileNameW(&mut request) } != 0).then(|| from_wide_nul(&path))
}
