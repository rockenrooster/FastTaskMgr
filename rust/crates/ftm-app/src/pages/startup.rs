//! Startup apps: the Run keys, startup folders and packaged app startup tasks.

use std::cell::{Cell, OnceCell};
use std::rc::{Rc, Weak};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_ICONWARNING, MB_OK, WM_COMMAND, WM_CONTEXTMENU, WM_NOTIFY, WM_SIZE, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT};

use ftm_core::startup::{self, StartupItem, StartupScope};
use ftm_core::win::shell;

use super::{Grid, GridEvent, GridModel, Page, PageKind, SortKey, Toolbar, common_message, has, layout_table_page};
use crate::app::{app, run_task};
use crate::ui::button::{self, ButtonKind};
use crate::ui::menu::{Menu, context_position};
use crate::ui::table::{Column, column, key_of};
use crate::ui::win::{self, PANEL_CLASS, WindowProc, message_box, rect, x_of, y_of};

const ID_ENABLE: i32 = 101;
const ID_DISABLE: i32 = 102;
const ID_OPEN_LOCATION: i32 = 103;
const ID_PROPERTIES: i32 = 104;
const ID_SEARCH_ONLINE: i32 = 105;
const ID_REFRESH: i32 = 106;
const ID_TABLE: i32 = 200;

static COLUMNS: [Column; 5] = [column("Name", 210), column("Publisher", 180), column("Status", 90), column("Command", 420), column("Source", 260)];

pub struct StartupModel;

impl GridModel for StartupModel {
    type Row = StartupItem;
    const COLUMNS: &'static [Column] = &COLUMNS;

    fn cell(row: &StartupItem, column: usize, out: &mut String) {
        match column {
            0 => out.push_str(&row.name),
            1 => out.push_str(&row.publisher),
            2 => out.push_str(if row.enabled { "Enabled" } else { "Disabled" }),
            3 => out.push_str(&row.command),
            4 => out.push_str(&row.source),
            _ => {}
        }
    }

    fn sort_key(row: &StartupItem, column: usize) -> SortKey<'_> {
        match column {
            0 => SortKey::Text(&row.name),
            1 => SortKey::Text(&row.publisher),
            2 => SortKey::Number(row.enabled as u64),
            3 => SortKey::Text(&row.command),
            _ => SortKey::Text(&row.source),
        }
    }

    fn matches(row: &StartupItem, filter: &str) -> bool {
        has(&row.name, filter) || has(&row.entry_name, filter) || has(&row.publisher, filter) || has(&row.command, filter) || has(&row.source, filter)
    }

    fn key(row: &StartupItem) -> u64 {
        key_of(&row.source) ^ key_of(&row.entry_name).rotate_left(17)
    }
}

struct Parts {
    toolbar: Toolbar,
    grid: Grid<StartupModel>,
}

pub struct StartupPage {
    me: Weak<StartupPage>,
    hwnd: Cell<HWND>,
    parts: OnceCell<Parts>,
    loading: Cell<bool>,
    reload: Cell<bool>,
}

impl StartupPage {
    pub fn create(parent: HWND) -> Rc<StartupPage> {
        let page = Rc::new_cyclic(|me| StartupPage {
            me: me.clone(),
            hwnd: Cell::new(std::ptr::null_mut()),
            parts: OnceCell::new(),
            loading: Cell::new(false),
            reload: Cell::new(false),
        });
        let hwnd = win::create(PANEL_CLASS, "", WS_CHILD | WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, rect(0, 0, 0, 0), parent, page.clone());
        page.hwnd.set(hwnd);
        let toolbar = Toolbar::create(
            hwnd,
            &[
                (ID_ENABLE, "Enable", ButtonKind::Tool),
                (ID_DISABLE, "Disable", ButtonKind::Tool),
                (ID_OPEN_LOCATION, "Open location", ButtonKind::Tool),
                (ID_PROPERTIES, "Properties", ButtonKind::Tool),
                (ID_SEARCH_ONLINE, "Search online", ButtonKind::Tool),
                (ID_REFRESH, "Refresh", ButtonKind::Tool),
            ],
        );
        let grid = Grid::create(hwnd, ID_TABLE, PageKind::Startup.name());
        let _ = page.parts.set(Parts { toolbar, grid });
        page
    }

    fn grid(&self) -> Option<&Grid<StartupModel>> {
        self.parts.get().map(|parts| &parts.grid)
    }

    /// Lists the entries on a worker thread (names come from version resources on disk).
    fn load(&self) {
        if self.loading.replace(true) {
            self.reload.set(true);
            return;
        }
        let repository = app().startup.clone();
        let me = self.me.clone();
        let started = run_task(
            move || repository.lock().map(|mut repository| repository.list()).unwrap_or_default(),
            move |rows| {
                let Some(page) = me.upgrade() else {
                    return;
                };
                page.loading.set(false);
                if let Some(grid) = page.grid() {
                    grid.set_rows(Rc::new(rows));
                }
                if page.reload.replace(false) {
                    page.load();
                }
            },
        );
        if !started {
            self.loading.set(false);
        }
    }

    fn toggle(&self, enabled: bool) {
        let Some((rows, index)) = self.grid().and_then(Grid::first_selected) else {
            return;
        };
        let item = &rows[index];
        if item.enabled == enabled {
            return;
        }
        match startup::set_enabled(item, enabled) {
            Ok(()) => self.load(),
            Err(error) if error.is_access_denied() && item.scope != StartupScope::CurrentUser => {
                message_box(self.hwnd.get(), &format!("Run {} as administrator to change startup apps that run for all users.", ftm_core::PRODUCT_NAME), "Startup apps", MB_OK | MB_ICONWARNING);
            }
            Err(error) => {
                message_box(self.hwnd.get(), &error.message, "Startup apps", MB_OK | MB_ICONERROR);
            }
        }
    }

    fn with_selected(&self, title: &str, action: impl FnOnce(&StartupItem) -> ftm_core::Result<()>) {
        let Some((rows, index)) = self.grid().and_then(Grid::first_selected) else {
            return;
        };
        if let Err(error) = action(&rows[index]) {
            message_box(self.hwnd.get(), &error.message, title, MB_OK | MB_ICONERROR);
        }
    }

    fn command(&self, id: i32) {
        match id {
            ID_ENABLE => self.toggle(true),
            ID_DISABLE => self.toggle(false),
            ID_OPEN_LOCATION => self.with_selected("Open location", |item| item.file_path.as_deref().map_or(Ok(()), shell::open_file_location)),
            ID_PROPERTIES => self.with_selected("Properties", |item| item.file_path.as_deref().map_or(Ok(()), shell::show_properties)),
            ID_SEARCH_ONLINE => self.with_selected("Search online", |item| shell::search_online(&item.name)),
            ID_REFRESH => self.load(),
            _ => {}
        }
    }

    fn context_menu(&self, x: i32, y: i32) {
        let Some(grid) = self.grid() else {
            return;
        };
        let selected = grid.first_selected();
        let enabled = selected.as_ref().map(|(rows, index)| rows[*index].enabled);
        let has_path = selected.as_ref().is_some_and(|(rows, index)| rows[*index].file_path.is_some());
        let menu = Menu::new();
        menu.item(ID_ENABLE as u32, "Enable", enabled == Some(false))
            .item(ID_DISABLE as u32, "Disable", enabled == Some(true))
            .separator()
            .item(ID_OPEN_LOCATION as u32, "Open file location", has_path)
            .item(ID_PROPERTIES as u32, "Properties", has_path)
            .item(ID_SEARCH_ONLINE as u32, "Search online", selected.is_some());
        let table = grid.table.hwnd();
        let (x, y) = context_position(table, x, y, &win::client_rect(table));
        let chosen = menu.track(self.hwnd.get(), x, y);
        if chosen != 0 {
            self.command(chosen as i32);
        }
    }
}

impl WindowProc for StartupPage {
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
                GridEvent::DeletePressed | GridEvent::NotMine => None,
            },
            WM_CONTEXTMENU if wparam as HWND == parts.grid.table.hwnd() => {
                self.context_menu(x_of(lparam), y_of(lparam));
                Some(0)
            }
            _ => None,
        }
    }
}

impl Page for StartupPage {
    fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    fn kind(&self) -> PageKind {
        PageKind::Startup
    }

    fn apply_search(&self, text: &str) {
        if let Some(grid) = self.grid() {
            grid.set_filter(text);
        }
    }

    fn activate(&self) {
        self.load();
    }

    fn refresh(&self) {
        self.load();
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
