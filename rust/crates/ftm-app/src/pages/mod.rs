//! The pages, and what they share: the page trait, toolbars, and the sortable, filterable
//! grid behind every table page.

pub mod details;
pub mod performance;
mod process_actions;
pub mod processes;
pub mod services;
pub mod settings;
pub mod startup;
pub mod users;

use std::cell::{Cell, RefCell};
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
use ftm_core::win::{cmp_ignore_case, contains_folded, fold_case};

use crate::app::app;
use crate::ui::button::{self, ButtonKind};
use crate::ui::gdi::{Paint, fill};
use crate::ui::table::{Column, Table, TableNotify, TableSource};
use crate::ui::win::{WindowProc, client_rect, invalidate, move_window};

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
    /// The state of the background cores.
    Cores,
    /// The user saved new settings.
    Settings,
}

pub trait Page: WindowProc {
    fn hwnd(&self) -> HWND;
    fn kind(&self) -> PageKind;

    /// The list controlled by the main window's search box.
    fn list(&self) -> Option<&dyn PageList> {
        None
    }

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
        self.list().map_or(std::ptr::null_mut(), |list| list.table().hwnd())
    }

    /// A manual refresh (toolbar button, F5).
    fn refresh(&self) {}

    fn apply_theme(&self) {}

    /// New fonts and sizes; `old_dpi` is what the page was laid out for.
    fn apply_dpi(&self, _old_dpi: u32, _new_dpi: u32) {}

    fn focus_process(&self, _target: details::ProcessTarget) {}
}

pub trait PageList {
    fn table(&self) -> &Table;
    fn set_filter(&self, text: &str);
    /// Rows shown and rows available, only while filtering.
    fn results(&self) -> Option<(usize, usize)>;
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
    /// What `column` is sorted by.
    fn sort_key(row: &Self::Row, column: usize) -> SortKey<'_>;
    /// `filter` is non-empty and already folded with [`fold_case`].
    fn matches(row: &Self::Row, filter: &str) -> bool;
    fn status(row: &Self::Row) -> &str;
    fn pid(_row: &Self::Row) -> Option<u32> {
        None
    }
    /// An identity that survives refreshes, used to keep the selection.
    fn key(row: &Self::Row) -> u64;
}

/// Parse once per refresh. A plain number still matches anywhere, including in a name.
enum Filter<'a> {
    Text(&'a str),
    Status(&'a str),
    Pid(Option<u32>),
}

impl<'a> Filter<'a> {
    fn parse(folded: &'a str) -> Self {
        if let Some(status) = folded.strip_prefix("STATUS:") {
            Self::Status(status.trim_start())
        } else if let Some(pid) = folded.strip_prefix("PID:") {
            let digits = pid.trim_start();
            Self::Pid(if digits.bytes().all(|b| b.is_ascii_digit()) { digits.parse().ok() } else { None })
        } else {
            Self::Text(folded)
        }
    }

    fn matches<M: GridModel>(&self, row: &M::Row) -> bool {
        match self {
            Self::Text(text) => text.is_empty() || M::matches(row, text) || M::status(row).eq_ignore_ascii_case(text),
            Self::Status(status) => has(M::status(row), status),
            Self::Pid(pid) => pid.is_some() && M::pid(row) == *pid,
        }
    }
}

/// What a row is sorted by. Read once per row before sorting: the sampler thread may still be
/// filling in a process's facts, and a value that changes during a sort makes it panic.
pub enum SortKey<'a> {
    Number(u64),
    Real(f64),
    /// Compared as it is.
    Exact(&'a str),
    /// Compared without regard to case.
    Text(&'a str),
}

impl SortKey<'_> {
    fn compare(&self, other: &SortKey) -> Ordering {
        match (self, other) {
            (SortKey::Number(a), SortKey::Number(b)) => a.cmp(b),
            (SortKey::Real(a), SortKey::Real(b)) => a.total_cmp(b),
            (SortKey::Exact(a), SortKey::Exact(b)) => a.cmp(b),
            (SortKey::Text(a), SortKey::Text(b)) => cmp_ignore_case(a, b),
            _ => Ordering::Equal, // one column has one kind of key
        }
    }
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
    results: Cell<Option<(usize, usize)>>,
    settings_key: &'static str,
}

impl<M: GridModel> PageList for Grid<M> {
    fn table(&self) -> &Table {
        &self.table
    }

    fn set_filter(&self, text: &str) {
        let folded = fold_case(text.trim());
        if *self.filter.borrow() != folded {
            *self.filter.borrow_mut() = folded;
            self.rebuild();
        }
    }

    fn results(&self) -> Option<(usize, usize)> {
        self.results.get()
    }
}

impl<M: GridModel> Grid<M> {
    pub fn create(parent: HWND, id: i32, settings_key: &'static str) -> Grid<M> {
        let table = Table::create(parent, id, M::COLUMNS);
        let saved = app().settings.borrow().table_sorts.get(settings_key).cloned();
        if let Some(sort) = saved {
            table.set_sort(&sort.column, sort.descending);
        }
        Grid {
            table,
            view: RefCell::new(GridView { rows: Rc::new(Vec::new()), order: Vec::new() }),
            filter: RefCell::new(String::new()),
            results: Cell::new(None),
            settings_key,
        }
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
        crate::dev::time("table_order", || {
            let mut view = self.view.borrow_mut();
            if let Some(rows) = rows {
                view.rows = rows;
            }
            let filter = self.filter.borrow();
            let GridView { rows, order } = &mut *view;
            order.clear();
            if filter.is_empty() {
                order.extend(0..rows.len());
            } else {
                let search = Filter::parse(&filter);
                order.extend((0..rows.len()).filter(|index| search.matches::<M>(&rows[*index])));
            }
            let results = (!filter.is_empty()).then_some((order.len(), rows.len()));
            if self.results.replace(results) != results {
                invalidate(app().main_hwnd());
            }
            if order.len() < 2 {
                return;
            }
            let (column, descending) = (self.table.sort_column(), self.table.sort_descending());
            let keys: Vec<SortKey> = rows.iter().map(|row| M::sort_key(row, column)).collect();
            // Stable, so equal rows keep the order the system listed them in.
            order.sort_by(|a, b| {
                let ordering = keys[*a].compare(&keys[*b]);
                if descending { ordering.reverse() } else { ordering }
            });
        });
        self.table.refresh(&*self.view.borrow(), keys);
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

    /// Selects the first row shown that `wanted` accepts and scrolls to it. False without one.
    pub fn select_where(&self, wanted: impl Fn(&M::Row) -> bool) -> bool {
        let row = {
            let view = self.view.borrow();
            view.order.iter().position(|index| wanted(&view.rows[*index]))
        };
        row.inspect(|row| self.table.select_row(*row)).is_some()
    }

    /// Routes a WM_NOTIFY. Sort changes are applied and remembered here.
    pub fn notify(&self, lparam: LPARAM) -> GridEvent {
        let outcome = self.table.on_notify(lparam, &*self.view.borrow());
        match outcome {
            TableNotify::NotMine => GridEvent::NotMine,
            TableNotify::Result(result) => GridEvent::Handled(result),
            TableNotify::DeletePressed => GridEvent::DeletePressed,
            TableNotify::SortChanged => {
                let sort = TableSort { column: self.table.sort_column_title().to_string(), descending: self.table.sort_descending() };
                app().settings.borrow_mut().table_sorts.insert(self.settings_key.to_string(), sort);
                app().settings.borrow().save_later();
                self.rebuild();
                GridEvent::Handled(0)
            }
        }
    }
}

/// A process's identity across refreshes: a PID alone can pass to another process while the page
/// is not on screen, and the selection with it.
pub fn process_key(row: &ftm_core::proc::ProcRow) -> u64 {
    (row.create_time as u64).rotate_left(32) ^ row.pid as u64
}

/// The GPU column: blank while the figure is not known.
fn push_gpu(out: &mut String, row: &ftm_core::proc::ProcRow) {
    if let Some(percent) = row.gpu_percent {
        ftm_core::format::push_percent(out, percent);
    }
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
    fn service_filter_distinguishes_exact_ids_from_text_and_blank_cells() {
        let mut row = ftm_core::services::ServiceRow {
            name: "Agent".into(),
            display_name: "Agent".into(),
            description: "Stopped items".into(),
            status: "Running",
            pid: 1234,
            group: "Network".into(),
        };
        let matches = |row: &_, query: &str| Filter::parse(&fold_case(query.trim())).matches::<services::ServicesModel>(row);
        for query in ["23", " NeTwOrk ", "pid:1234", "PID: 001234", "running", "stopped", "Status: run"] {
            assert!(matches(&row, query), "{query}");
        }
        for query in ["pid:23", "pid:", "pid:+1234", "pid:invalid", "pid:4294967296", "status:stopped"] {
            assert!(!matches(&row, query), "{query}");
        }
        row.pid = 0;
        row.status = "Stopped";
        assert!(matches(&row, "status:stopped"));
        assert!(!matches(&row, "0"));
        assert!(!matches(&row, "pid:0"));
    }

    #[test]
    fn session_numbers_are_not_process_ids() {
        let row = ftm_core::users::UserSessionRow {
            user_name: "user".into(), session_id: 43, state: "Active", process_count: 12, cpu_percent: 0.0, memory: 0,
        };
        let matches = |query| Filter::parse(query).matches::<users::UsersModel>(&row);
        assert!(matches("43"));
        assert!(matches("ACTIVE"));
        assert!(!matches("ACT"));
        assert!(matches("STATUS:ACT"));
        assert!(matches("STATUS:ACTIVE"));
        assert!(!matches("PID:43"));
        assert!(!matches("PID:"));
        assert!(!matches("STATUS:USER"));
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
