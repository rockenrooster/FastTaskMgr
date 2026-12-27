//! Processes: every process with its CPU, memory and disk activity.

use std::cell::{Cell, OnceCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, WM_COMMAND, WM_CONTEXTMENU, WM_NOTIFY, WM_SIZE, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT};

use ftm_core::format;
use ftm_core::proc::{ProcRow, SampleOptions, actions};
use ftm_core::win::shell;

use super::process_actions::{add_efficiency_item, add_switch_item, end_selected, end_selected_tree, switch_to, toggle_efficiency, with_selected};
use super::{Change, Grid, GridEvent, GridModel, Needs, Page, PageKind, SortKey, Toolbar, common_message, has, layout_table_page, number_contains, process_key, push_gpu};
use crate::app::app;
use crate::cores;
use crate::ui::button::{self, ButtonKind};
use crate::ui::menu::{Menu, context_position};
use crate::ui::table::{Column, column, column_desc};
use crate::ui::win::{self, PANEL_CLASS, WindowProc, message_box, rect, x_of, y_of};

const ID_END: i32 = 101;
const ID_RESTART_EXPLORER: i32 = 102;
const ID_OPEN_LOCATION: i32 = 103;
const ID_PROPERTIES: i32 = 104;
const ID_SEARCH_ONLINE: i32 = 105;
const ID_REFRESH: i32 = 106;
const ID_RUN: i32 = 107;
const ID_TABLE: i32 = 200;

const END: &str = "End task";

const MENU_END: u32 = 1;
const MENU_END_TREE: u32 = 2;
const MENU_RESTART_EXPLORER: u32 = 3;
const MENU_DETAILS: u32 = 4;
const MENU_OPEN_LOCATION: u32 = 5;
const MENU_PROPERTIES: u32 = 6;
const MENU_SEARCH_ONLINE: u32 = 7;
const MENU_CORES: u32 = 8;
const MENU_SWITCH: u32 = 9;
const MENU_EFFICIENCY: u32 = 10;

static COLUMNS: [Column; 10] = [
    column("Name", 180),
    column("Status", 120),
    column_desc("CPU", 78),
    column_desc("Memory", 105),
    column_desc("Disk", 96),
    column_desc("GPU", 72),
    column("PID", 72),
    column_desc("Threads", 78),
    column_desc("Handles", 82),
    column("Path", 420),
];

pub struct ProcessesModel;

impl GridModel for ProcessesModel {
    type Row = ProcRow;
    const COLUMNS: &'static [Column] = &COLUMNS;

    fn cell(row: &ProcRow, column: usize, out: &mut String) {
        match column {
            0 => out.push_str(row.name()),
            1 => out.push_str(row.status.as_str()),
            2 => format::push_percent(out, row.cpu_percent),
            3 => format::push_bytes_u64(out, row.memory),
            4 => {
                format::push_bytes(out, row.disk_bytes_per_second as i64);
                out.push_str("/s");
            }
            5 => push_gpu(out, row),
            6 => format::push_u64(out, row.pid as u64),
            7 => format::push_u64(out, row.thread_count as u64),
            8 => format::push_u64(out, row.handle_count as u64),
            9 => out.push_str(row.identity.path().unwrap_or("")),
            _ => {}
        }
    }

    fn sort_key(row: &ProcRow, column: usize) -> SortKey<'_> {
        match column {
            0 => SortKey::Exact(&row.identity.name_key),
            1 => SortKey::Exact(row.status.as_str()),
            2 => SortKey::Real(row.cpu_percent),
            3 => SortKey::Number(row.memory),
            4 => SortKey::Real(row.disk_bytes_per_second),
            5 => SortKey::Real(row.gpu_percent.unwrap_or(0.0)),
            6 => SortKey::Number(row.pid as u64),
            7 => SortKey::Number(row.thread_count as u64),
            8 => SortKey::Number(row.handle_count as u64),
            _ => SortKey::Text(row.identity.path().unwrap_or("")),
        }
    }

    fn matches(row: &ProcRow, filter: &str) -> bool {
        row.identity.name_key.contains(filter) || number_contains(row.pid as u64, filter) || row.identity.path().is_some_and(|path| has(path, filter))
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
    toolbar: Toolbar,
    grid: Grid<ProcessesModel>,
}

pub struct ProcessesPage {
    hwnd: Cell<HWND>,
    parts: OnceCell<Parts>,
}

impl ProcessesPage {
    pub fn create(parent: HWND) -> Rc<ProcessesPage> {
        let page = Rc::new(ProcessesPage { hwnd: Cell::new(std::ptr::null_mut()), parts: OnceCell::new() });
        let hwnd = win::create(PANEL_CLASS, "", WS_CHILD | WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, rect(0, 0, 0, 0), parent, page.clone());
        page.hwnd.set(hwnd);
        let toolbar = Toolbar::create(
            hwnd,
            &[
                (ID_END, END, ButtonKind::Danger),
                (ID_RUN, "Run new task", ButtonKind::Tool),
                (ID_RESTART_EXPLORER, "Restart Explorer", ButtonKind::Tool),
                (ID_OPEN_LOCATION, "Open location", ButtonKind::Tool),
                (ID_PROPERTIES, "Properties", ButtonKind::Tool),
                (ID_SEARCH_ONLINE, "Search online", ButtonKind::Tool),
                (ID_REFRESH, "Refresh", ButtonKind::Tool),
            ],
        );
        let grid = Grid::create(hwnd, ID_TABLE, PageKind::Processes.name());
        let _ = page.parts.set(Parts { toolbar, grid });
        page
    }

    fn grid(&self) -> Option<&Grid<ProcessesModel>> {
        self.parts.get().map(|parts| &parts.grid)
    }

    fn restart_explorer(&self) {
        let Some(grid) = self.grid() else {
            return;
        };
        if let Err(error) = actions::restart_explorer(&grid.rows()) {
            message_box(self.hwnd.get(), &error.message, "Restart Explorer", MB_OK | MB_ICONERROR);
        }
        app().window().request_refresh();
    }

    fn run_new_task(&self) {
        if let Err(error) = shell::show_run_dialog(app().main_hwnd(), "Run new task") {
            message_box(self.hwnd.get(), &error.message, "Run new task", MB_OK | MB_ICONERROR);
        }
        app().window().request_refresh();
    }

    fn command(&self, id: i32) {
        let (hwnd, Some(grid)) = (self.hwnd.get(), self.grid()) else {
            return;
        };
        match id {
            ID_END => end_selected(hwnd, grid, END),
            ID_RUN => self.run_new_task(),
            ID_RESTART_EXPLORER => self.restart_explorer(),
            ID_OPEN_LOCATION => with_selected(hwnd, grid, "Open location", |row| row.identity.path().map_or(Ok(()), shell::open_file_location)),
            ID_PROPERTIES => with_selected(hwnd, grid, "Properties", |row| row.identity.path().map_or(Ok(()), shell::show_properties)),
            ID_SEARCH_ONLINE => with_selected(hwnd, grid, "Search online", |row| shell::search_online(row.name())),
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
        let menu = Menu::new();
        add_switch_item(&menu, MENU_SWITCH, row);
        menu.item(MENU_END, END, has_selection)
            .item(MENU_END_TREE, "End process tree", has_selection)
            .item(MENU_RESTART_EXPLORER, "Restart Explorer", true);
        add_efficiency_item(&menu, MENU_EFFICIENCY, row);
        let path = row.filter(|row| row.identity.is_accessible()).and_then(|row| row.identity.path());
        cores::add_menu_item(&menu, MENU_CORES, path);
        menu.separator()
            .item(MENU_DETAILS, "Go to details", has_selection)
            .item(MENU_OPEN_LOCATION, "Open file location", has_path)
            .item(MENU_PROPERTIES, "Properties", has_path)
            .item(MENU_SEARCH_ONLINE, "Search online", has_selection);
        let table = grid.table.hwnd();
        let (x, y) = context_position(table, x, y, &win::client_rect(table));
        match menu.track(self.hwnd.get(), x, y) {
            MENU_SWITCH => {
                if let Some(row) = row {
                    switch_to(row);
                }
            }
            MENU_END => self.command(ID_END),
            MENU_END_TREE => end_selected_tree(self.hwnd.get(), grid),
            MENU_RESTART_EXPLORER => self.restart_explorer(),
            MENU_EFFICIENCY => toggle_efficiency(self.hwnd.get(), grid),
            MENU_CORES => cores::toggle_program(app().main_hwnd(), path.unwrap_or("")),
            MENU_DETAILS => {
                if let Some(row) = row {
                    app().window().go_to_details(super::details::ProcessTarget::Process { pid: row.pid, create_time: row.create_time });
                }
            }
            MENU_OPEN_LOCATION => self.command(ID_OPEN_LOCATION),
            MENU_PROPERTIES => self.command(ID_PROPERTIES),
            MENU_SEARCH_ONLINE => self.command(ID_SEARCH_ONLINE),
            _ => {}
        }
    }
}

impl WindowProc for ProcessesPage {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        if let Some(result) = common_message(hwnd, msg, wparam, lparam) {
            return Some(result);
        }
        let parts = self.parts.get()?;
        match msg {
            WM_SIZE => {
                layout_table_page(hwnd, &parts.toolbar, &parts.grid.table);
                Some(0)
            }
            WM_COMMAND => {
                if let Some(id) = button::clicked(wparam) {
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

impl Page for ProcessesPage {
    fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    fn kind(&self) -> PageKind {
        PageKind::Processes
    }

    fn list(&self) -> Option<&dyn super::PageList> {
        self.grid().map(|grid| grid as &dyn super::PageList)
    }

    fn activate(&self) {
        // Show what is already known at once; the next sample follows immediately.
        self.changed(Change::Processes);
    }

    fn needs(&self) -> Needs {
        Needs { procs: Some(SampleOptions { resolve: true, details: false }), sessions: false }
    }

    fn changed(&self, change: Change) {
        let Some(grid) = self.grid() else {
            return;
        };
        match change {
            Change::Processes => grid.set_rows(app().rows.borrow().clone()),
            Change::Resolved => grid.rebuild(),
            _ => {}
        }
    }

    fn refresh(&self) {
        app().window().request_refresh();
    }

    fn apply_theme(&self) {
        if let Some(grid) = self.grid() {
            grid.table.apply_theme();
        }
        win::invalidate(self.hwnd.get());
    }

    fn apply_dpi(&self, old_dpi: u32, new_dpi: u32) {
        if let Some(grid) = self.grid() {
            grid.table.apply_dpi(old_dpi, new_dpi);
        }
    }
}
