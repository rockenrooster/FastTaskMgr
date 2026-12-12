//! The pages, and what they share: the page trait, toolbars, and the sortable, filterable
//! grid behind every table page.

pub mod details;
pub mod performance;
pub mod processes;
pub mod services;
pub mod settings;
pub mod startup;
pub mod users;

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{HDC, SetBkColor, SetTextColor};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODT_BUTTON};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DRAWITEM, WM_ERASEBKGND, WM_PAINT,
};

use ftm_core::proc::SampleOptions;
use ftm_core::settings::TableSort;
use ftm_core::win::{contains_folded, fold_case};

use crate::app::app;
use crate::ui::button::{self, ButtonKind};
use crate::ui::gdi::{Paint, fill};
use crate::ui::table::{Column, Table, TableNotify, TableSource};
use crate::ui::win::{WindowProc, client_rect, move_window};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PageKind {
    Processes,
    Performance,
    Startup,
    Users,
    Details,
    Services,
    Settings,
}

impl PageKind {
    /// Navigation order.
    pub const ALL: [PageKind; 7] = [PageKind::Processes, PageKind::Performance, PageKind::Startup, PageKind::Users, PageKind::Details, PageKind::Services, PageKind::Settings];

    /// The page's name: navigation text, title, and its key in the settings file.
    pub fn name(self) -> &'static str {
        match self {
            PageKind::Processes => "Processes",
            PageKind::Performance => "Performance",
            PageKind::Startup => "Startup apps",
            PageKind::Users => "Users",
            PageKind::Details => "Details",
            PageKind::Services => "Services",
            PageKind::Settings => "Settings",
        }
    }

    pub fn from_name(name: &str) -> Option<PageKind> {
        Self::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(name.trim()))
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|kind| *kind == self).unwrap_or(0)
    }
}

/// What a page wants from each timed refresh while it is on screen.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Needs {
    pub procs: Option<SampleOptions>,
    pub sessions: bool,
}

/// What changed since a page was last told.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    /// New process rows (and sessions, when asked for).
    Processes,
    /// Missing process facts were filled in; rows are unchanged.
    Resolved,
    /// A new performance sample.
    Perf,
    /// Temperatures or drive health.
    Sensors,
    /// The update service's state.
    Updates,
    /// The user saved new settings.
    Settings,
}

pub trait Page: WindowProc {
    fn hwnd(&self) -> HWND;
    fn kind(&self) -> PageKind;

    fn uses_search(&self) -> bool {
        true
    }

    fn apply_search(&self, _text: &str) {}

    /// The page became the one on screen (also after the window comes back from the tray).
    fn activate(&self) {}

    /// The page stops being on screen.
    fn deactivate(&self) {}

    fn needs(&self) -> Needs {
        Needs::default()
    }

    fn changed(&self, _change: Change) {}

    /// The window was minimized or hidden in the tray (`true`), or came back.
    fn set_suspended(&self, _suspended: bool) {}

    /// The control that should have the keyboard focus when the page is shown.
    fn focus_target(&self) -> HWND {
        std::ptr::null_mut()
    }

    /// A manual refresh (toolbar button, F5).
    fn refresh(&self) {}

    fn apply_theme(&self) {}

    /// New fonts and sizes; `old_dpi` is what the page was laid out for.
    fn apply_dpi(&self, _old_dpi: u32, _new_dpi: u32) {}

    /// Select a process (Go to details). Returns false when it is not listed yet.
    fn focus_process(&self, _pid: u32) -> bool {
        false
    }
}

/// Messages every page handles the same way. Returns `None` for the rest.
pub fn common_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_ERASEBKGND => Some(1),
        WM_PAINT => {
            let paint = Paint::begin(hwnd);
            fill(paint.hdc, &paint.dirty(), app().theme.get().back);
            Some(0)
        }
        WM_DRAWITEM => {
            // SAFETY: WM_DRAWITEM carries a DRAWITEMSTRUCT.
            let item = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
            if item.CtlType == ODT_BUTTON {
                button::draw(item);
                return Some(1);
            }
            None
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => Some(control_colors(wparam as HDC, true)),
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => Some(control_colors(wparam as HDC, false)),
        _ => None,
    }
}

/// Text and background colors for system controls; returns the background brush.
pub fn control_colors(hdc: HDC, field: bool) -> LRESULT {
    let theme = app().theme.get();
    unsafe {
        SetTextColor(hdc, theme.fore);
        SetBkColor(hdc, if field { theme.panel } else { theme.back });
    }
    (if field { theme.panel_brush } else { theme.back_brush }) as LRESULT
}

/// A row of buttons along the top of a page.
pub struct Toolbar {
    pub buttons: Vec<HWND>,
}

impl Toolbar {
    pub fn create(parent: HWND, items: &[(i32, &str, ButtonKind)]) -> Toolbar {
        Toolbar { buttons: items.iter().map(|(id, text, kind)| button::create(parent, *id, text, *kind)).collect() }
    }

    /// Lays the buttons out from `x`; returns where the next control would go.
    pub fn layout(&self, mut x: i32, y: i32, height: i32) -> i32 {
        let gap = app().metrics.get().px(6);
        for button in &self.buttons {
            let width = button::preferred_width(*button);
            move_window(*button, x, y, width, height);
            x += width + gap;
        }
        x
    }
}

/// Toolbar height, its top padding and button height, at 100%.
pub const TOOLBAR_HEIGHT: i32 = 42;
pub const TOOLBAR_PADDING: i32 = 8;
pub const BUTTON_HEIGHT: i32 = 30;

/// Lays out a standard table page: toolbar on top, table below. Returns the table's top.
pub fn layout_table_page(hwnd: HWND, toolbar: &Toolbar, table: &Table) {
    let metrics = app().metrics.get();
    let bounds = client_rect(hwnd);
    let toolbar_height = metrics.px(TOOLBAR_HEIGHT);
    let button_height = metrics.px(BUTTON_HEIGHT);
    toolbar.layout(metrics.px(TOOLBAR_PADDING), (toolbar_height - button_height) / 2, button_height);
    move_window(table.hwnd(), 0, toolbar_height, bounds.right, bounds.bottom - toolbar_height);
}

/// The data side of a table page.
pub trait GridModel: 'static {
    type Row: 'static;
    const COLUMNS: &'static [Column];
    fn cell(row: &Self::Row, column: usize, out: &mut String);
    fn compare(a: &Self::Row, b: &Self::Row, column: usize) -> Ordering;
    /// `filter` is non-empty and already folded with [`fold_case`].
    fn matches(row: &Self::Row, filter: &str) -> bool;
    /// An identity that survives refreshes, used to keep the selection.
    fn key(row: &Self::Row) -> u64;
}

pub struct GridView<M: GridModel> {
    pub rows: Rc<Vec<M::Row>>,
    /// Indexes into `rows` of the rows shown, in display order.
    pub order: Vec<usize>,
}

impl<M: GridModel> TableSource for GridView<M> {
    fn row_count(&self) -> usize {
        self.order.len()
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        if let Some(index) = self.order.get(row) {
            M::cell(&self.rows[*index], column, out);
        }
    }

    fn key(&self, row: usize) -> u64 {
        self.order.get(row).map_or(u64::MAX, |index| M::key(&self.rows[*index]))
    }
}

pub enum GridEvent {
    NotMine,
    Handled(LRESULT),
    DeletePressed,
}

/// A table with its rows, filter and sort. Rows are shared (`Rc`), never copied.
pub struct Grid<M: GridModel> {
    pub table: Rc<Table>,
    view: RefCell<GridView<M>>,
    filter: RefCell<String>,
    settings_key: &'static str,
}

impl<M: GridModel> Grid<M> {
    pub fn create(parent: HWND, id: i32, settings_key: &'static str) -> Grid<M> {
        let table = Table::create(parent, id, M::COLUMNS);
        let saved = app().settings.borrow().table_sorts.get(settings_key).cloned();
        if let Some(sort) = saved {
            table.set_sort(&sort.column, sort.descending);
        }
        Grid { table, view: RefCell::new(GridView { rows: Rc::new(Vec::new()), order: Vec::new() }), filter: RefCell::new(String::new()), settings_key }
    }

    pub fn set_rows(&self, rows: Rc<Vec<M::Row>>) {
        self.update(Some(rows));
    }

    /// Re-applies the filter and sort to the same rows (values inside them changed).
    pub fn rebuild(&self) {
        self.update(None);
    }

    fn update(&self, rows: Option<Rc<Vec<M::Row>>>) {
        let keys = self.table.selected_keys(&*self.view.borrow());
        {
            let mut view = self.view.borrow_mut();
            if let Some(rows) = rows {
                view.rows = rows;
            }
            let filter = self.filter.borrow();
            let GridView { rows, order } = &mut *view;
            order.clear();
            order.extend((0..rows.len()).filter(|index| filter.is_empty() || M::matches(&rows[*index], &filter)));
            let (column, descending) = (self.table.sort_column(), self.table.sort_descending());
            // Stable, so equal rows keep the order the system listed them in.
            order.sort_by(|a, b| {
                let ordering = M::compare(&rows[*a], &rows[*b], column);
                if descending { ordering.reverse() } else { ordering }
            });
        }
        self.table.refresh(&*self.view.borrow(), &keys);
    }

    /// Sets the search text; rows that do not contain it (case-insensitively) are hidden.
    pub fn set_filter(&self, text: &str) {
        let folded = fold_case(text.trim());
        if *self.filter.borrow() == folded {
            return;
        }
        *self.filter.borrow_mut() = folded;
        self.rebuild();
    }

    pub fn rows(&self) -> Rc<Vec<M::Row>> {
        Rc::clone(&self.view.borrow().rows)
    }

    /// The selected rows as indexes into the returned rows. Owned, so it stays valid while
    /// the page shows a message box (which lets refreshes run).
    pub fn selection(&self) -> (Rc<Vec<M::Row>>, Vec<usize>) {
        let view = self.view.borrow();
        let selected = self.table.selected_rows().into_iter().filter_map(|row| view.order.get(row).copied()).collect();
        (Rc::clone(&view.rows), selected)
    }

    pub fn first_selected(&self) -> Option<(Rc<Vec<M::Row>>, usize)> {
        let (rows, selected) = self.selection();
        selected.first().map(|index| (rows.clone(), *index))
    }

    pub fn select_key(&self, key: u64) -> bool {
        self.table.select_key(&*self.view.borrow(), key)
    }

    /// Routes a WM_NOTIFY. Sort changes are applied and remembered here.
    pub fn notify(&self, lparam: LPARAM) -> GridEvent {
        let outcome = self.table.on_notify(lparam, &*self.view.borrow());
        match outcome {
            TableNotify::NotMine => GridEvent::NotMine,
            TableNotify::Result(result) => GridEvent::Handled(result),
            TableNotify::DeletePressed => GridEvent::DeletePressed,
            TableNotify::SortChanged => {
                {
                    let mut settings = app().settings.borrow_mut();
                    settings
                        .table_sorts
                        .insert(self.settings_key.to_string(), TableSort { column: self.table.sort_column_title().to_string(), descending: self.table.sort_descending() });
                    settings.try_save();
                }
                self.rebuild();
                GridEvent::Handled(0)
            }
        }
    }
}

/// Case-insensitive ordering of two texts.
pub fn cmp_text(a: &str, b: &str) -> Ordering {
    ftm_core::win::cmp_ignore_case(a, b)
}

pub fn cmp_f64(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

/// True when the decimal form of `value` contains `needle` (a process ID search).
pub fn number_contains(value: u64, needle: &str) -> bool {
    if needle.is_empty() || !needle.bytes().all(|byte| byte.is_ascii_digit()) {
        return needle.is_empty();
    }
    let mut digits = [0u8; 20];
    let mut start = digits.len();
    let mut rest = value;
    loop {
        start -= 1;
        digits[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    digits[start..].windows(needle.len()).any(|window| window == needle.as_bytes())
}

/// Case-insensitive containment of an already-folded needle.
pub fn has(text: &str, filter: &str) -> bool {
    contains_folded(text, filter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_names_round_trip() {
        for kind in PageKind::ALL {
            assert_eq!(PageKind::from_name(kind.name()), Some(kind));
            assert_eq!(PageKind::ALL[kind.index()], kind);
        }
        assert_eq!(PageKind::from_name("startup APPS"), Some(PageKind::Startup));
        assert_eq!(PageKind::from_name("Nope"), None);
    }

    #[test]
    fn pid_search_matches_digits_anywhere() {
        assert!(number_contains(12345, "234"));
        assert!(number_contains(0, "0"));
        assert!(number_contains(4, ""));
        assert!(!number_contains(12345, "6"));
        assert!(!number_contains(12345, "12a"));
        assert!(number_contains(u64::MAX, "18446744073709551615"));
    }
}
