//! Processes: every process with its CPU, memory and disk activity.

use std::cell::{Cell, OnceCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_YESNO, WM_COMMAND, WM_CONTEXTMENU, WM_NOTIFY, WM_SIZE, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT,
};

use ftm_core::format;
use ftm_core::proc::actions::{self, is_critical};
use ftm_core::proc::{ProcRow, SampleOptions};
use ftm_core::win::shell;

use super::{Change, Grid, GridEvent, GridModel, Needs, Page, PageKind, SortKey, Toolbar, common_message, has, layout_table_page, number_contains, process_key};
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
const ID_TABLE: i32 = 200;

const MENU_END: u32 = 1;
const MENU_END_TREE: u32 = 2;
const MENU_RESTART_EXPLORER: u32 = 3;
const MENU_DETAILS: u32 = 4;
const MENU_OPEN_LOCATION: u32 = 5;
const MENU_PROPERTIES: u32 = 6;
const MENU_SEARCH_ONLINE: u32 = 7;
const MENU_CORES: u32 = 8;

static COLUMNS: [Column; 9] = [
    column("Name", 180),
    column("Status", 120),
    column_desc("CPU", 78),
    column_desc("Memory", 105),
    column_desc("Disk", 96),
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
            5 => format::push_u64(out, row.pid as u64),
            6 => format::push_u64(out, row.thread_count as u64),
            7 => format::push_u64(out, row.handle_count as u64),
            8 => out.push_str(row.identity.path().unwrap_or("")),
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
            5 => SortKey::Number(row.pid as u64),
            6 => SortKey::Number(row.thread_count as u64),
            7 => SortKey::Number(row.handle_count as u64),
            _ => SortKey::Text(row.identity.path().unwrap_or("")),
        }
    }

    fn matches(row: &ProcRow, filter: &str) -> bool {
        has(row.name(), filter) || number_contains(row.pid as u64, filter) || row.identity.path().is_some_and(|path| has(path, filter))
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
                (ID_END, "End task", ButtonKind::Danger),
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
            if message_box(hwnd, &format!("End {target}?"), "End task", MB_YESNO | MB_ICONWARNING) != IDYES {
                return;
            }
        }

        for index in selected {
            if !actions::end_process(&rows[index]) {
                message_box(hwnd, &format!("Could not end {}. Access may be denied.", rows[index].name()), "End task", MB_OK | MB_ICONERROR);
            }
        }
        app().window().request_refresh();
    }

    fn end_selected_tree(&self) {
        let Some(grid) = self.grid() else {
            return;
        };
        let Some((rows, index)) = grid.first_selected() else {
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

    fn restart_explorer(&self) {
        let Some(grid) = self.grid() else {
            return;
        };
        if let Err(error) = actions::restart_explorer(&grid.rows()) {
            message_box(self.hwnd.get(), &error.message, "Restart Explorer", MB_OK | MB_ICONERROR);
        }
        app().window().request_refresh();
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
            ID_RESTART_EXPLORER => self.restart_explorer(),
            ID_OPEN_LOCATION => self.with_selected("Open location", |row| row.identity.path().map_or(Ok(()), shell::open_file_location)),
            ID_PROPERTIES => self.with_selected("Properties", |row| row.identity.path().map_or(Ok(()), shell::show_properties)),
            ID_SEARCH_ONLINE => self.with_selected("Search online", |row| shell::search_online(row.name())),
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
        let menu = Menu::new();
        menu.item(MENU_END, "End task", has_selection)
            .item(MENU_END_TREE, "End process tree", has_selection)
            .item(MENU_RESTART_EXPLORER, "Restart Explorer", true);
        let path = selected.as_ref().and_then(|(rows, index)| rows[*index].identity.path());
        cores::add_menu_item(&menu, MENU_CORES, path);
        menu.separator()
            .item(MENU_DETAILS, "Go to details", has_selection)
            .item(MENU_OPEN_LOCATION, "Open file location", has_path)
            .item(MENU_PROPERTIES, "Properties", has_path)
            .item(MENU_SEARCH_ONLINE, "Search online", has_selection);
        let table = grid.table.hwnd();
        let (x, y) = context_position(table, x, y, &win::client_rect(table));
        match menu.track(self.hwnd.get(), x, y) {
            MENU_END => self.end_selected(),
            MENU_END_TREE => self.end_selected_tree(),
            MENU_RESTART_EXPLORER => self.restart_explorer(),
            MENU_CORES => cores::toggle_program(app().main_hwnd(), path.unwrap_or("")),
            MENU_DETAILS => {
                if let Some((rows, index)) = selected {
                    app().window().go_to_details(rows[index].pid);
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

impl Page for ProcessesPage {
    fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    fn kind(&self) -> PageKind {
        PageKind::Processes
    }

    fn apply_search(&self, text: &str) {
        if let Some(grid) = self.grid() {
            grid.set_filter(text);
        }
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

    fn focus_target(&self) -> HWND {
        self.parts.get().map_or(std::ptr::null_mut(), |parts| parts.grid.table.hwnd())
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
