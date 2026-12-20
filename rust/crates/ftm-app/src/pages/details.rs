//! Details: one row per process with its user, memory counters, architecture, priority,
//! affinity, description, company and command line.

use std::cell::{Cell, OnceCell};
use std::fmt::Write;
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBS_DROPDOWNLIST, GetWindowRect, IDYES, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_YESNO, WM_COMMAND, WM_CONTEXTMENU,
    WM_NOTIFY, WM_SIZE, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows_sys::w;

use ftm_core::format;
use ftm_core::proc::actions::{self, PRIORITY_NAMES, is_critical, priority_class};
use ftm_core::proc::{ProcRow, SampleOptions, push_priority_name};
use ftm_core::win::{shell, to_wide};

use super::{Change, Grid, GridEvent, GridModel, Needs, Page, PageKind, TOOLBAR_HEIGHT, TOOLBAR_PADDING, BUTTON_HEIGHT, SortKey, Toolbar, common_message, has, number_contains, process_key};
use crate::app::app;
use crate::cores;
use crate::dialogs::affinity;
use crate::ui::button::{self, ButtonKind};
use crate::ui::menu::{Menu, context_position};
use crate::ui::table::{Column, column, column_desc};
use crate::ui::theme::{ControlStyle, style_control};
use crate::ui::win::{self, PANEL_CLASS, WindowProc, client_rect, create_control, message_box, move_window, rect, send, set_font, x_of, y_of};

const ID_END: i32 = 101;
const ID_OPEN_LOCATION: i32 = 102;
const ID_PROPERTIES: i32 = 103;
const ID_SEARCH_ONLINE: i32 = 104;
const ID_PRIORITY: i32 = 105;
const ID_SET_PRIORITY: i32 = 106;
const ID_REFRESH: i32 = 107;
const ID_TABLE: i32 = 200;

const MENU_END: u32 = 1;
const MENU_END_TREE: u32 = 2;
const MENU_AFFINITY: u32 = 3;
const MENU_OPEN_LOCATION: u32 = 4;
const MENU_PROPERTIES: u32 = 5;
const MENU_SEARCH_ONLINE: u32 = 6;
const MENU_CORES: u32 = 7;
const MENU_PRIORITY_BASE: u32 = 100;

static COLUMNS: [Column; 16] = [
    column("Name", 170),
    column("PID", 72),
    column("Status", 112),
    column("User", 170),
    column_desc("CPU", 72),
    column_desc("Memory", 102),
    column_desc("Working set", 102),
    column_desc("Private working set", 140),
    column_desc("Private bytes", 102),
    column("Arch", 70),
    column("Priority", 105),
    column("Affinity", 92),
    column("Description", 230),
    column("Company", 170),
    column("Command line", 340),
    column("Path", 420),
];

pub struct DetailsModel;

impl GridModel for DetailsModel {
    type Row = ProcRow;
    const COLUMNS: &'static [Column] = &COLUMNS;

    fn cell(row: &ProcRow, column: usize, out: &mut String) {
        let identity = &row.identity;
        match column {
            0 => out.push_str(row.name()),
            1 => format::push_u64(out, row.pid as u64),
            2 => out.push_str(row.status.as_str()),
            3 => out.push_str(identity.user().unwrap_or("")),
            4 => format::push_percent(out, row.cpu_percent),
            5 => format::push_bytes_u64(out, row.memory),
            6 => format::push_bytes_u64(out, row.working_set),
            7 => format::push_bytes_u64(out, row.private_working_set),
            8 => format::push_bytes_u64(out, row.private_bytes),
            9 => out.push_str(identity.architecture()),
            10 => push_priority_name(out, row.base_priority),
            11 => {
                if let Some(mask) = identity.affinity() {
                    let _ = write!(out, "0x{mask:X}");
                }
            }
            12 => out.push_str(identity.description()),
            13 => out.push_str(identity.company()),
            14 => out.push_str(identity.command_line()),
            15 => out.push_str(identity.path().unwrap_or("")),
            _ => {}
        }
    }

    fn sort_key(row: &ProcRow, column: usize) -> SortKey<'_> {
        let identity = &row.identity;
        match column {
            0 => SortKey::Exact(&identity.name_key),
            1 => SortKey::Number(row.pid as u64),
            2 => SortKey::Exact(row.status.as_str()),
            3 => SortKey::Text(identity.user().unwrap_or("")),
            4 => SortKey::Real(row.cpu_percent),
            5 => SortKey::Number(row.memory),
            6 => SortKey::Number(row.working_set),
            7 => SortKey::Number(row.private_working_set),
            8 => SortKey::Number(row.private_bytes),
            9 => SortKey::Exact(identity.architecture()),
            10 => SortKey::Number(row.base_priority.max(0) as u64),
            11 => SortKey::Number(identity.affinity().unwrap_or(0)),
            12 => SortKey::Text(identity.description()),
            13 => SortKey::Text(identity.company()),
            14 => SortKey::Text(identity.command_line()),
            _ => SortKey::Text(identity.path().unwrap_or("")),
        }
    }

    fn matches(row: &ProcRow, filter: &str) -> bool {
        let identity = &row.identity;
        has(row.name(), filter)
            || number_contains(row.pid as u64, filter)
            || identity.user().is_some_and(|user| has(user, filter))
            || has(identity.description(), filter)
            || has(identity.company(), filter)
            || has(identity.command_line(), filter)
            || identity.path().is_some_and(|path| has(path, filter))
    }

    fn key(row: &ProcRow) -> u64 {
        process_key(row)
    }
}

struct Parts {
    left: Toolbar,
    priority: HWND,
    right: Toolbar,
    grid: Grid<DetailsModel>,
}

pub struct DetailsPage {
    hwnd: Cell<HWND>,
    parts: OnceCell<Parts>,
    /// A process to select once it is listed (Go to details).
    pending_focus: Cell<Option<u32>>,
}

impl DetailsPage {
    pub fn create(parent: HWND) -> Rc<DetailsPage> {
        let page = Rc::new(DetailsPage { hwnd: Cell::new(std::ptr::null_mut()), parts: OnceCell::new(), pending_focus: Cell::new(None) });
        let hwnd = win::create(PANEL_CLASS, "", WS_CHILD | WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, rect(0, 0, 0, 0), parent, page.clone());
        page.hwnd.set(hwnd);
        let left = Toolbar::create(
            hwnd,
            &[
                (ID_END, "End process", ButtonKind::Danger),
                (ID_OPEN_LOCATION, "Open location", ButtonKind::Tool),
                (ID_PROPERTIES, "Properties", ButtonKind::Tool),
                (ID_SEARCH_ONLINE, "Search online", ButtonKind::Tool),
            ],
        );
        let priority = create_control(w!("COMBOBOX"), "", WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32, 0, hwnd, ID_PRIORITY);
        set_font(priority, app().metrics.get().font);
        for name in PRIORITY_NAMES {
            send(priority, CB_ADDSTRING, 0, to_wide(name).as_ptr() as isize);
        }
        send(priority, CB_SETCURSEL, 2, 0); // Normal
        style_control(priority, app().theme.get().dark, ControlStyle::Field);
        let right = Toolbar::create(hwnd, &[(ID_SET_PRIORITY, "Set priority", ButtonKind::Tool), (ID_REFRESH, "Refresh", ButtonKind::Tool)]);
        let grid = Grid::create(hwnd, ID_TABLE, PageKind::Details.name());
        let _ = page.parts.set(Parts { left, priority, right, grid });
        page
    }

    fn grid(&self) -> Option<&Grid<DetailsModel>> {
        self.parts.get().map(|parts| &parts.grid)
    }

    fn layout(&self, parts: &Parts) {
        let metrics = app().metrics.get();
        let bounds = client_rect(self.hwnd.get());
        let toolbar_height = metrics.px(TOOLBAR_HEIGHT);
        let button_height = metrics.px(BUTTON_HEIGHT);
        let top = (toolbar_height - button_height) / 2;
        let mut x = parts.left.layout(metrics.px(TOOLBAR_PADDING), top, button_height);

        // A drop-down list's height is its list's; the field's own height follows the font.
        let combo_width = metrics.px(130);
        move_window(parts.priority, x, top, combo_width, metrics.px(220));
        let mut field = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe { GetWindowRect(parts.priority, &mut field) };
        let field_height = field.bottom - field.top;
        move_window(parts.priority, x, (toolbar_height - field_height) / 2, combo_width, metrics.px(220));
        x += combo_width + metrics.px(6);

        parts.right.layout(x, top, button_height);
        move_window(parts.grid.table.hwnd(), 0, toolbar_height, bounds.right, bounds.bottom - toolbar_height);
    }

    fn end_selected(&self) {
        let Some(grid) = self.grid() else {
            return;
        };
        let (rows, selected) = grid.selection();
        if selected.is_empty() {
            return;
        }

        let hwnd = self.hwnd.get();
        let has_critical = selected.iter().any(|index| is_critical(rows[*index].name()));
        let confirm = app().settings.borrow().confirm_before_end_process;
        if confirm || has_critical {
            let target = if let [index] = selected[..] { format!("{} ({})", rows[index].name(), rows[index].pid) } else { format!("{} processes", selected.len()) };
            if message_box(hwnd, &format!("End {target}?"), "End process", MB_YESNO | MB_ICONWARNING) != IDYES {
                return;
            }
        }

        for index in selected {
            if !actions::end_process(&rows[index]) {
                message_box(hwnd, &format!("Could not end {}. Access may be denied.", rows[index].name()), "End process", MB_OK | MB_ICONERROR);
            }
        }
        app().window().request_refresh();
    }

    fn end_selected_tree(&self) {
        let Some((rows, index)) = self.grid().and_then(Grid::first_selected) else {
            return;
        };
        let hwnd = self.hwnd.get();
        let row = &rows[index];
        let question = format!("End {} ({}) and all processes it started?", row.name(), row.pid);
        if message_box(hwnd, &question, "End process tree", MB_YESNO | MB_ICONWARNING) != IDYES {
            return;
        }
        let failed = actions::end_process_tree(row, &rows);
        if !failed.is_empty() {
            message_box(hwnd, &format!("Could not end {} process(es). Access may be denied.", failed.len()), "End process tree", MB_OK | MB_ICONERROR);
        }
        app().window().request_refresh();
    }

    fn set_priority(&self, name: &str) {
        let Some(grid) = self.grid() else {
            return;
        };
        let (rows, selected) = grid.selection();
        if selected.is_empty() {
            return;
        }

        let hwnd = self.hwnd.get();
        if name == "Realtime" && message_box(hwnd, "Realtime priority can make the system unstable. Continue?", "Set priority", MB_YESNO | MB_ICONWARNING) != IDYES {
            return;
        }
        for index in selected {
            if let Err(error) = actions::set_priority(rows[index].pid, rows[index].create_time, priority_class(name)) {
                message_box(hwnd, &error.message, "Set priority", MB_OK | MB_ICONERROR);
                break;
            }
        }
        app().window().request_refresh();
    }

    fn set_affinity(&self) {
        let Some((rows, index)) = self.grid().and_then(Grid::first_selected) else {
            return;
        };
        let row = &rows[index];
        if affinity::show(app().main_hwnd(), row.pid, row.create_time, row.name()) {
            // The sampler re-reads affinity every few seconds; show the new mask right away.
            app().window().invalidate_affinity(row.pid);
        }
    }

    fn with_selected(&self, title: &str, action: impl FnOnce(&ProcRow) -> ftm_core::Result<()>) {
        let Some((rows, index)) = self.grid().and_then(Grid::first_selected) else {
            return;
        };
        if let Err(error) = action(&rows[index]) {
            message_box(self.hwnd.get(), &error.message, title, MB_OK | MB_ICONERROR);
        }
    }

    fn command(&self, id: i32) {
        match id {
            ID_END => self.end_selected(),
            ID_OPEN_LOCATION => self.with_selected("Open location", |row| row.identity.path().map_or(Ok(()), shell::open_file_location)),
            ID_PROPERTIES => self.with_selected("Properties", |row| row.identity.path().map_or(Ok(()), shell::show_properties)),
            ID_SEARCH_ONLINE => self.with_selected("Search online", |row| shell::search_online(row.name())),
            ID_SET_PRIORITY => {
                if let Some(parts) = self.parts.get() {
                    let index = send(parts.priority, CB_GETCURSEL, 0, 0);
                    if let Some(name) = usize::try_from(index).ok().and_then(|index| PRIORITY_NAMES.get(index)) {
                        self.set_priority(name);
                    }
                }
            }
            ID_REFRESH => self.refresh(),
            _ => {}
        }
    }

    fn context_menu(&self, x: i32, y: i32) {
        let Some(grid) = self.grid() else {
            return;
        };
        let selected = grid.first_selected();
        let has_selection = selected.is_some();
        let has_path = selected.as_ref().is_some_and(|(rows, index)| rows[*index].identity.path().is_some_and(|path| !path.is_empty()));
        let priorities = Menu::new();
        for (index, name) in PRIORITY_NAMES.iter().enumerate() {
            priorities.item(MENU_PRIORITY_BASE + index as u32, name, true);
        }
        let menu = Menu::new();
        menu.item(MENU_END, "End process", has_selection)
            .item(MENU_END_TREE, "End process tree", has_selection)
            .submenu("Set priority", priorities, has_selection)
            .item(MENU_AFFINITY, "Set affinity", has_selection);
        let path = selected.as_ref().and_then(|(rows, index)| rows[*index].identity.path());
        cores::add_menu_item(&menu, MENU_CORES, path);
        menu.separator()
            .item(MENU_OPEN_LOCATION, "Open file location", has_path)
            .item(MENU_PROPERTIES, "Properties", has_path)
            .item(MENU_SEARCH_ONLINE, "Search online", has_selection);
        let table = grid.table.hwnd();
        let (x, y) = context_position(table, x, y, &win::client_rect(table));
        match menu.track(self.hwnd.get(), x, y) {
            MENU_END => self.end_selected(),
            MENU_END_TREE => self.end_selected_tree(),
            MENU_AFFINITY => self.set_affinity(),
            MENU_CORES => cores::toggle_program(app().main_hwnd(), path.unwrap_or("")),
            MENU_OPEN_LOCATION => self.command(ID_OPEN_LOCATION),
            MENU_PROPERTIES => self.command(ID_PROPERTIES),
            MENU_SEARCH_ONLINE => self.command(ID_SEARCH_ONLINE),
            id if (MENU_PRIORITY_BASE..MENU_PRIORITY_BASE + PRIORITY_NAMES.len() as u32).contains(&id) => {
                self.set_priority(PRIORITY_NAMES[(id - MENU_PRIORITY_BASE) as usize]);
            }
            _ => {}
        }
    }

    fn try_pending_focus(&self) {
        if let (Some(pid), Some(grid)) = (self.pending_focus.get(), self.grid()) {
            if grid.select_where(|row| row.pid == pid) {
                self.pending_focus.set(None);
            }
        }
    }
}

impl WindowProc for DetailsPage {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        if let Some(result) = common_message(hwnd, msg, wparam, lparam) {
            return Some(result);
        }
        let parts = self.parts.get()?;
        match msg {
            WM_SIZE => {
                self.layout(parts);
                Some(0)
            }
            WM_COMMAND => {
                // The priority list only reports selection changes; nothing to do until "Set priority".
                if let Some(id) = button::clicked(wparam).filter(|id| *id != ID_PRIORITY) {
                    self.command(id);
                }
                Some(0)
            }
            WM_NOTIFY => match parts.grid.notify(lparam) {
                GridEvent::Handled(result) => Some(result),
                GridEvent::DeletePressed => {
                    self.end_selected();
                    Some(0)
                }
                GridEvent::NotMine => None,
            },
            WM_CONTEXTMENU if wparam as HWND == parts.grid.table.hwnd() => {
                self.context_menu(x_of(lparam), y_of(lparam));
                Some(0)
            }
            _ => None,
        }
    }
}

impl Page for DetailsPage {
    fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    fn kind(&self) -> PageKind {
        PageKind::Details
    }

    fn apply_search(&self, text: &str) {
        if let Some(grid) = self.grid() {
            grid.set_filter(text);
        }
    }

    fn activate(&self) {
        self.changed(Change::Processes);
    }

    fn needs(&self) -> Needs {
        Needs { procs: Some(SampleOptions { resolve: true, details: true }), sessions: false }
    }

    fn changed(&self, change: Change) {
        let Some(grid) = self.grid() else {
            return;
        };
        match change {
            Change::Processes => grid.set_rows(app().rows.borrow().clone()),
            Change::Resolved => grid.rebuild(),
            _ => return,
        }
        self.try_pending_focus();
    }

    fn refresh(&self) {
        app().window().request_refresh();
    }

    fn focus_target(&self) -> HWND {
        self.parts.get().map_or(std::ptr::null_mut(), |parts| parts.grid.table.hwnd())
    }

    fn apply_theme(&self) {
        if let Some(parts) = self.parts.get() {
            parts.grid.table.apply_theme();
            style_control(parts.priority, app().theme.get().dark, ControlStyle::Field);
        }
        win::invalidate(self.hwnd.get());
    }

    fn apply_dpi(&self, old_dpi: u32, new_dpi: u32) {
        if let Some(parts) = self.parts.get() {
            parts.grid.table.apply_dpi(old_dpi, new_dpi);
            set_font(parts.priority, app().metrics.get().font);
        }
    }

    fn focus_process(&self, pid: u32) -> bool {
        self.pending_focus.set(Some(pid));
        self.try_pending_focus();
        self.pending_focus.get().is_none()
    }
}
