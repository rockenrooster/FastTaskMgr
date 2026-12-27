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
use ftm_core::proc::actions::{self, PRIORITY_NAMES, priority_class};
use ftm_core::proc::{ProcRow, SampleOptions, push_priority_name};
use ftm_core::win::{shell, to_wide};

use super::process_actions::{add_efficiency_item, end_selected, end_selected_tree, toggle_efficiency, with_selected};
use super::{
    BUTTON_HEIGHT, Change, Grid, GridEvent, GridModel, Needs, Page, PageKind, SortKey, TOOLBAR_HEIGHT, TOOLBAR_PADDING, Toolbar, common_message, has, number_contains, process_key, push_gpu,
};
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
const MENU_EFFICIENCY: u32 = 8;
const MENU_PRIORITY_BASE: u32 = 100;

static COLUMNS: [Column; 17] = [
    column("Name", 170),
    column("PID", 72),
    column("Status", 112),
    column("User", 170),
    column_desc("CPU", 72),
    column_desc("GPU", 72),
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
            5 => push_gpu(out, row),
            6 => format::push_bytes_u64(out, row.memory),
            7 => format::push_bytes_u64(out, row.working_set),
            8 => format::push_bytes_u64(out, row.private_working_set),
            9 => format::push_bytes_u64(out, row.private_bytes),
            10 => out.push_str(identity.architecture()),
            11 => push_priority_name(out, row.base_priority),
            12 => {
                if let Some(mask) = identity.affinity() {
                    let _ = write!(out, "0x{mask:X}");
                }
            }
            13 => out.push_str(identity.description()),
            14 => out.push_str(identity.company()),
            15 => out.push_str(identity.command_line()),
            16 => out.push_str(identity.path().unwrap_or("")),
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
            5 => SortKey::Real(row.gpu_percent.unwrap_or(0.0)),
            6 => SortKey::Number(row.memory),
            7 => SortKey::Number(row.working_set),
            8 => SortKey::Number(row.private_working_set),
            9 => SortKey::Number(row.private_bytes),
            10 => SortKey::Exact(identity.architecture()),
            11 => SortKey::Number(row.base_priority.max(0) as u64),
            12 => SortKey::Number(identity.affinity().unwrap_or(0)),
            13 => SortKey::Text(identity.description()),
            14 => SortKey::Text(identity.company()),
            15 => SortKey::Text(identity.command_line()),
            _ => SortKey::Text(identity.path().unwrap_or("")),
        }
    }

    fn matches(row: &ProcRow, filter: &str) -> bool {
        let identity = &row.identity;
        identity.name_key.contains(filter)
            || number_contains(row.pid as u64, filter)
            || identity.user().is_some_and(|user| has(user, filter))
            || has(identity.description(), filter)
            || has(identity.company(), filter)
            || identity.architecture().eq_ignore_ascii_case(filter)
            || has(identity.command_line(), filter)
            || identity.path().is_some_and(|path| has(path, filter))
    }

    fn status(row: &ProcRow) -> &str {
        row.status.as_str()
    }

    fn pid(row: &ProcRow) -> Option<u32> {
        Some(row.pid)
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
    pending_focus: Cell<Option<ProcessTarget>>,
}

#[derive(Clone, Copy)]
pub enum ProcessTarget {
    Process { pid: u32, create_time: i64 },
    /// The service manager gives only a PID. Reject processes born after that listing.
    Service { pid: u32, listed_at: i64 },
}

impl ProcessTarget {
    fn matches(self, pid: u32, create_time: i64) -> bool {
        match self {
            Self::Process { pid: expected, create_time: born } => pid == expected && create_time == born,
            Self::Service { pid: expected, listed_at } => pid == expected && create_time <= listed_at,
        }
    }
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
            app().window().refresh_processes([row.pid]);
        }
    }

    fn command(&self, id: i32) {
        let (hwnd, Some(grid)) = (self.hwnd.get(), self.grid()) else {
            return;
        };
        match id {
            ID_END => end_selected(hwnd, grid, "End process"),
            ID_OPEN_LOCATION => with_selected(hwnd, grid, "Open location", |row| row.identity.path().map_or(Ok(()), shell::open_file_location)),
            ID_PROPERTIES => with_selected(hwnd, grid, "Properties", |row| row.identity.path().map_or(Ok(()), shell::show_properties)),
            ID_SEARCH_ONLINE => with_selected(hwnd, grid, "Search online", |row| shell::search_online(row.name())),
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
        let row = selected.as_ref().map(|(rows, index)| &rows[*index]);
        let has_selection = row.is_some();
        let has_path = row.is_some_and(|row| row.identity.path().is_some_and(|path| !path.is_empty()));
        let mut current = String::new();
        if let Some(row) = row {
            push_priority_name(&mut current, row.base_priority);
        }
        let priorities = Menu::new();
        for (index, name) in PRIORITY_NAMES.iter().enumerate() {
            priorities.check(MENU_PRIORITY_BASE + index as u32, name, *name == current, true);
        }
        let menu = Menu::new();
        menu.item(MENU_END, "End process", has_selection)
            .item(MENU_END_TREE, "End process tree", has_selection)
            .submenu("Set priority", priorities, has_selection)
            .item(MENU_AFFINITY, "Set affinity", has_selection);
        add_efficiency_item(&menu, MENU_EFFICIENCY, row);
        let path = row.filter(|row| row.identity.is_accessible()).and_then(|row| row.identity.path());
        cores::add_menu_item(&menu, MENU_CORES, path);
        menu.separator()
            .item(MENU_OPEN_LOCATION, "Open file location", has_path)
            .item(MENU_PROPERTIES, "Properties", has_path)
            .item(MENU_SEARCH_ONLINE, "Search online", has_selection);
        let table = grid.table.hwnd();
        let (x, y) = context_position(table, x, y, &win::client_rect(table));
        match menu.track(self.hwnd.get(), x, y) {
            MENU_END => self.command(ID_END),
            MENU_END_TREE => end_selected_tree(self.hwnd.get(), grid),
            MENU_AFFINITY => self.set_affinity(),
            MENU_EFFICIENCY => toggle_efficiency(self.hwnd.get(), grid),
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
        if let (Some(target), Some(grid)) = (self.pending_focus.get(), self.grid())
            && grid.select_where(|row| target.matches(row.pid, row.create_time))
        {
            self.pending_focus.set(None);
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
                    self.command(ID_END);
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

    fn list(&self) -> Option<&dyn super::PageList> {
        self.grid().map(|grid| grid as &dyn super::PageList)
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
        if change == Change::Processes && self.pending_focus.get().is_some() {
            if grid.table.first_selected().is_none() {
                self.try_pending_focus();
            }
            // Not in the newest list: it has ended. Waiting on would select the next process to get
            // its PID, whenever that is and whatever the user is doing then.
            self.pending_focus.set(None);
        }
    }

    fn refresh(&self) {
        app().window().request_refresh();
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

    fn deactivate(&self) {
        self.pending_focus.set(None);
    }

    fn focus_process(&self, target: ProcessTarget) {
        self.pending_focus.set(Some(target));
        self.try_pending_focus();
        if self.pending_focus.get().is_some() && let Some(grid) = self.grid() {
            grid.table.clear_selection();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_to_details_does_not_follow_a_reused_process_id() {
        let process = ProcessTarget::Process { pid: 24, create_time: 108 };
        assert!(process.matches(24, 108));
        assert!(!process.matches(24, 109));
        assert!(!process.matches(25, 108));
        let service = ProcessTarget::Service { pid: 24, listed_at: 110 };
        assert!(service.matches(24, 108));
        assert!(service.matches(24, 110));
        assert!(!service.matches(24, 111));
        assert!(!service.matches(25, 108));
    }
}
