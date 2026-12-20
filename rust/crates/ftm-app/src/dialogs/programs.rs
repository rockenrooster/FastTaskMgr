//! The programs kept on the background cores: a list to tick, with those already chosen on top
//! and suggestions below, each with the processor time it uses.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DT_CENTER, DT_EDITCONTROL, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_PATH_ELLIPSIS, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DrawFocusRect, SelectObject,
};
use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_DONTADDTORECENT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OPENFILENAMEW};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, ODT_LISTBOX, WM_MOUSELEAVE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_SPACE};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDCANCEL, IDOK, LB_ADDSTRING, LB_DELETESTRING, LB_GETCURSEL, LB_GETITEMRECT, LB_INSERTSTRING, LB_ITEMFROMPOINT, LB_RESETCONTENT, LB_SETCURSEL, LB_SETITEMHEIGHT, LBS_HASSTRINGS,
    LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, LBS_OWNERDRAWFIXED, MB_ICONINFORMATION, MB_OK, WM_CLOSE, WM_COMMAND, WM_DRAWITEM, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE,
    WM_NCDESTROY, WM_PAINT, WS_BORDER, WS_CHILD, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows_sys::w;

use ftm_core::cores::{Candidate, Kind, Rules, candidates, is_refused, program_for};
use ftm_core::settings::Program;
use ftm_core::win::{from_wide_nul, to_wide};

use crate::app::app;
use crate::pages::common_message;
use crate::ui::button::{self, ButtonKind};
use crate::ui::gdi::{Paint, draw_text, fill, frame, rgb, set_text_style};
use crate::ui::theme::{ControlStyle, style_control};
use crate::ui::win::{WindowProc, client_rect, create_control, hiword, invalidate_rect, loword, message_box, move_window, rect, send, set_font};

const ID_LIST: i32 = 50;
const ID_ADD: i32 = 51;
const ID_RECOMMENDED: i32 = 52;
/// What the list tells the dialog, besides its own notifications (which are small numbers).
const ROW_CLICKED: u32 = 0x100;
const ROW_HOVERED: u32 = 0x101;

const TITLE: &str = "Programs on background cores";
const EXPLANATION: &str = "Ticked programs, and everything they start, stay on the background cores while you use the PC. Good candidates do long work that needs no quick reaction from you: AI agents, backups, build tools and whatever else is busy without a window.";

/// Sizes at 100%.
const WIDTH: i32 = 760;
const HEIGHT: i32 = 470;
const NAME_WIDTH: i32 = 190;
const KIND_WIDTH: i32 = 110;
const USE_WIDTH: i32 = 84;

struct Row {
    candidate: Candidate,
    ticked: bool,
}

struct Dialog {
    hwnd: Cell<HWND>,
    list: Cell<HWND>,
    rows: RefCell<Vec<Row>>,
    /// The row under the mouse.
    hot: Cell<Option<usize>>,
    /// How long the processor time was measured; `None` for averages since the programs started.
    measured: Option<Duration>,
    done: Cell<bool>,
    accepted: Cell<bool>,
}

impl Dialog {
    fn fill_list(&self, selected: usize) {
        let list = self.list.get();
        send(list, LB_RESETCONTENT, 0, 0);
        let texts: Vec<Vec<u16>> = self.rows.borrow().iter().map(|row| to_wide(&spoken(row))).collect();
        for text in &texts {
            send(list, LB_ADDSTRING, 0, text.as_ptr() as isize);
        }
        send(list, LB_SETCURSEL, selected, 0);
    }

    fn set_ticked(&self, index: usize, ticked: bool) {
        let text = {
            let mut rows = self.rows.borrow_mut();
            let Some(row) = rows.get_mut(index).filter(|row| row.ticked != ticked) else {
                return;
            };
            row.ticked = ticked;
            to_wide(&spoken(row))
        };
        // The row is drawn by draw_row; its text is there for screen readers.
        let list = self.list.get();
        let selected = send(list, LB_GETCURSEL, 0, 0);
        send(list, LB_DELETESTRING, index, 0);
        send(list, LB_INSERTSTRING, index, text.as_ptr() as isize);
        send(list, LB_SETCURSEL, selected as usize, 0);
    }

    fn toggle(&self, index: usize) {
        let ticked = self.rows.borrow().get(index).map(|row| row.ticked);
        if let Some(ticked) = ticked {
            self.set_ticked(index, !ticked);
        }
    }

    fn tick_recommended(&self) {
        let recommended: Vec<usize> = self.rows.borrow().iter().enumerate().filter(|(_, row)| row.candidate.is_recommended()).map(|(index, _)| index).collect();
        for index in recommended {
            self.set_ticked(index, true);
        }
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
        let known = self.rows.borrow().iter().position(|row| Rules::new(std::slice::from_ref(&row.candidate.program)).matches(&path));
        match known {
            Some(index) => {
                self.set_ticked(index, true);
                send(self.list.get(), LB_SETCURSEL, index, 0);
            }
            None => {
                let candidate = Candidate { program, kind: None, ms_per_second: 0.0, listed: false };
                self.rows.borrow_mut().insert(0, Row { candidate, ticked: true });
                self.fill_list(0);
            }
        }
    }

    fn set_hot(&self, hot: Option<usize>) {
        let previous = self.hot.replace(hot);
        if previous == hot {
            return;
        }
        for index in [previous, hot].into_iter().flatten() {
            let mut bounds = rect(0, 0, 0, 0);
            send(self.list.get(), LB_GETITEMRECT, index, (&raw mut bounds) as isize);
            invalidate_rect(self.list.get(), &bounds);
        }
    }

    fn draw_row(&self, item: &DRAWITEMSTRUCT) {
        let (theme, metrics) = (app().theme.get(), app().metrics.get());
        let (hdc, bounds) = (item.hDC, item.rcItem);
        let index = item.itemID as usize;
        let selected = item.itemState & ODS_SELECTED != 0;
        let hot = self.hot.get() == Some(index);
        fill(hdc, &bounds, if selected { theme.selected } else if hot { theme.hover } else { theme.panel });
        let rows = self.rows.borrow();
        let Some(Row { candidate, ticked }) = rows.get(index) else {
            return; // an empty list
        };

        // The same check box as on the Settings page.
        let size = metrics.px(16);
        let left = bounds.left + metrics.px(8);
        let top = bounds.top + (bounds.bottom - bounds.top - size) / 2;
        let check = rect(left, top, left + size, top + size);
        fill(hdc, &check, if *ticked { theme.accent } else { theme.panel });
        frame(hdc, &check, if hot { theme.accent } else { theme.dim });
        let previous = unsafe { SelectObject(hdc, metrics.icon) };
        if *ticked {
            set_text_style(hdc, rgb(255, 255, 255));
            draw_text(hdc, "\u{E73E}", &check, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        }

        unsafe { SelectObject(hdc, metrics.font) };
        let line = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
        let columns = Columns::within(&bounds);
        let place = |(left, right): (i32, i32)| rect(left, bounds.top, right, bounds.bottom);
        set_text_style(hdc, theme.fore);
        draw_text(hdc, &candidate.program.exe, &place(columns.name), DT_LEFT | DT_END_ELLIPSIS | line);
        draw_text(hdc, &usage_text(candidate), &place(columns.usage), DT_RIGHT | line);
        set_text_style(hdc, if candidate.is_recommended() { theme.fore } else { theme.dim });
        draw_text(hdc, candidate.kind.map_or("", Kind::text), &place(columns.kind), DT_LEFT | DT_END_ELLIPSIS | line);
        set_text_style(hdc, theme.dim);
        draw_text(hdc, &candidate.program.folder, &place(columns.folder), DT_LEFT | DT_PATH_ELLIPSIS | line);
        unsafe { SelectObject(hdc, previous) };
        if item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0 {
            unsafe { DrawFocusRect(hdc, &bounds) };
        }
    }

    fn paint(&self, hwnd: HWND) {
        let (theme, metrics) = (app().theme.get(), app().metrics.get());
        let paint = Paint::begin(hwnd);
        fill(paint.hdc, &paint.dirty(), theme.back);
        let previous = unsafe { SelectObject(paint.hdc, metrics.font) };
        set_text_style(paint.hdc, theme.fore);
        draw_text(paint.hdc, EXPLANATION, &explanation_bounds(hwnd), DT_LEFT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX);
        set_text_style(paint.hdc, theme.dim);
        draw_text(paint.hdc, &self.legend(), &legend_bounds(hwnd), DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
        unsafe { SelectObject(paint.hdc, previous) };
    }

    fn legend(&self) -> String {
        match self.measured {
            Some(time) if time.as_secs() >= 2 * 3600 => format!("ms/s: processor time per second while you were at the PC, measured over {} hours.", time.as_secs() / 3600),
            Some(time) => format!("ms/s: processor time per second while you were at the PC, measured over {} minutes.", time.as_secs() / 60),
            None => "ms/s: processor time per second, on average since each program started.".into(),
        }
    }
}

/// Left and right edge of each column.
struct Columns {
    name: (i32, i32),
    kind: (i32, i32),
    usage: (i32, i32),
    folder: (i32, i32),
}

impl Columns {
    fn within(bounds: &RECT) -> Columns {
        let metrics = app().metrics.get();
        let gap = metrics.px(12);
        let name = bounds.left + metrics.px(34);
        let kind = name + metrics.px(NAME_WIDTH) + gap;
        let usage = kind + metrics.px(KIND_WIDTH) + gap;
        let folder = usage + metrics.px(USE_WIDTH) + gap * 2;
        Columns { name: (name, kind - gap), kind: (kind, usage - gap), usage: (usage, folder - gap * 2), folder: (folder, bounds.right - metrics.px(8)) }
    }
}

fn explanation_bounds(hwnd: HWND) -> RECT {
    let metrics = app().metrics.get();
    rect(metrics.px(12), metrics.px(10), client_rect(hwnd).right - metrics.px(12), metrics.px(10) + metrics.line * 2 + metrics.px(2))
}

fn legend_bounds(hwnd: HWND) -> RECT {
    let metrics = app().metrics.get();
    let above = explanation_bounds(hwnd);
    rect(above.left, above.bottom + metrics.px(4), above.right, above.bottom + metrics.px(4) + metrics.line)
}

fn usage_text(candidate: &Candidate) -> String {
    match candidate.ms_per_second {
        none if none <= 0.0 => String::new(),
        little if little < 1.0 => "< 1 ms/s".into(),
        usage => format!("{usage:.0} ms/s"),
    }
}

/// What a screen reader says for a row.
fn spoken(row: &Row) -> String {
    let Candidate { program, kind, .. } = &row.candidate;
    let state = if row.ticked { "ticked" } else { "not ticked" };
    format!("{}, {state}, {}, {}, in {}", program.exe, kind.map_or("", Kind::text), usage_text(&row.candidate), program.folder)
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
            WM_COMMAND if loword(wparam) as i32 == ID_LIST => {
                let row = usize::try_from(lparam).ok();
                match hiword(wparam) {
                    ROW_CLICKED => self.toggle(row.unwrap_or(usize::MAX)),
                    ROW_HOVERED => self.set_hot(row),
                    _ => {}
                }
                Some(0)
            }
            WM_COMMAND => {
                match button::clicked(wparam) {
                    Some(ID_ADD) => self.add(),
                    Some(ID_RECOMMENDED) => self.tick_recommended(),
                    Some(IDOK) => {
                        self.accepted.set(true);
                        self.done.set(true);
                    }
                    Some(IDCANCEL) => self.done.set(true),
                    _ => {}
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

/// A list box reports a changed selection, not what was clicked, and nothing about hovering.
unsafe extern "system" fn list_proc(list: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, dialog: usize) -> LRESULT {
    let tell = |what: u32, row: isize| send(dialog as HWND, WM_COMMAND, ID_LIST as usize | (what as usize) << 16, row);
    // The row at the mouse position; -1 below the last one.
    let row_at = |lparam: LPARAM| {
        let found = send(list, LB_ITEMFROMPOINT, 0, lparam);
        if found >> 16 & 0xFFFF == 0 { found & 0xFFFF } else { -1 }
    };
    let result = unsafe { DefSubclassProc(list, msg, wparam, lparam) };
    match msg {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK if row_at(lparam) >= 0 => {
            tell(ROW_CLICKED, row_at(lparam));
        }
        WM_KEYDOWN if wparam as u16 == VK_SPACE => {
            tell(ROW_CLICKED, send(list, LB_GETCURSEL, 0, 0));
        }
        WM_MOUSEMOVE => {
            let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: list, dwHoverTime: 0 };
            unsafe { TrackMouseEvent(&mut track) };
            tell(ROW_HOVERED, row_at(lparam));
        }
        WM_MOUSELEAVE => {
            tell(ROW_HOVERED, -1);
        }
        WM_NCDESTROY => {
            unsafe { RemoveWindowSubclass(list, Some(list_proc), 1) };
        }
        _ => {}
    }
    result
}

/// Shows the list; returns the ticked programs, or `None` when cancelled.
pub fn show(owner: HWND, programs: &[Program]) -> Option<Vec<Program>> {
    let metrics = app().metrics.get();
    let px = |value: i32| metrics.px(value);
    let usage = app().cores.usage();
    let candidates = candidates(programs, Some(&usage));
    let has_recommended = candidates.iter().any(|candidate| candidate.is_recommended() && !candidate.listed);
    let dialog = Rc::new(Dialog {
        hwnd: Cell::new(std::ptr::null_mut()),
        list: Cell::new(std::ptr::null_mut()),
        rows: RefCell::new(candidates.into_iter().map(|candidate| Row { ticked: candidate.listed, candidate }).collect()),
        hot: Cell::new(None),
        measured: usage.measured(),
        done: Cell::new(false),
        accepted: Cell::new(false),
    });
    let (width, height) = (px(WIDTH), px(HEIGHT));
    let hwnd = super::create(owner, TITLE, width, height, dialog.clone());
    if hwnd.is_null() {
        return None;
    }
    dialog.hwnd.set(hwnd);

    let (margin, button_height) = (px(12), px(30));
    let list_top = legend_bounds(hwnd).bottom + px(8);
    let button_top = height - margin - button_height;
    let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | WS_VSCROLL | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32;
    let list = create_control(w!("LISTBOX"), "", style, 0, hwnd, ID_LIST);
    set_font(list, metrics.font);
    send(list, LB_SETITEMHEIGHT, 0, (metrics.line + px(10)) as isize);
    style_control(list, app().theme.get().dark, ControlStyle::Explorer);
    move_window(list, margin, list_top, width - margin * 2, button_top - px(10) - list_top);
    unsafe { SetWindowSubclass(list, Some(list_proc), 1, hwnd as usize) };
    dialog.list.set(list);

    let mut x = margin;
    for (id, text) in [(ID_ADD, "Add program..."), (ID_RECOMMENDED, "Tick recommended")] {
        let button = button::create(hwnd, id, text, ButtonKind::Tool);
        let width = button::preferred_width(button);
        move_window(button, x, button_top, width, button_height);
        x += width + px(6);
        if id == ID_RECOMMENDED {
            unsafe { EnableWindow(button, has_recommended as i32) };
        }
    }
    let ok = button::create(hwnd, IDOK, "OK", ButtonKind::Tool);
    move_window(ok, width - margin - px(88) * 2 - px(6), button_top, px(88), button_height);
    let cancel = button::create(hwnd, IDCANCEL, "Cancel", ButtonKind::Tool);
    move_window(cancel, width - margin - px(88), button_top, px(88), button_height);

    dialog.fill_list(0);
    super::run(owner, hwnd, list, &dialog.done);
    dialog.accepted.get().then(|| dialog.rows.take().into_iter().filter(|row| row.ticked).map(|row| row.candidate.program).collect())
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
