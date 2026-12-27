//! Services: Win32 services from the Service Control Manager, with start, stop and restart.

use std::cell::{Cell, OnceCell};
use std::rc::{Rc, Weak};

use windows_sys::Win32::Foundation::{FILETIME, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, MB_ICONERROR, MB_OK, SetTimer, WM_COMMAND, WM_CONTEXTMENU, WM_NOTIFY, WM_SIZE, WM_TIMER, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT};

use ftm_core::format;
use ftm_core::services::{self, ServiceRow};
use ftm_core::settings::UpdateSpeed;
use ftm_core::win::shell;

use super::{Change, Grid, GridEvent, GridModel, Page, PageKind, SortKey, Toolbar, common_message, has, layout_table_page, number_contains};
use crate::app::{SERVICE_ACTIONS, app, run_task};
use crate::ui::button::{self, ButtonKind};
use crate::ui::menu::{Menu, context_position};
use crate::ui::table::{Column, column, key_of};
use crate::ui::win::{self, PANEL_CLASS, WindowProc, message_box, rect, x_of, y_of};

const ID_START: i32 = 101;
const ID_STOP: i32 = 102;
const ID_RESTART: i32 = 103;
const ID_OPEN_SERVICES: i32 = 104;
const ID_SEARCH_ONLINE: i32 = 105;
const ID_REFRESH: i32 = 106;
const ID_TABLE: i32 = 200;
const TIMER_PENDING: usize = 1;
const TIMER_REFRESH: usize = 2;
/// How often the list is read again while it is on screen.
const REFRESH_MS: u32 = 5000;

const MENU_START: u32 = 1;
const MENU_STOP: u32 = 2;
const MENU_RESTART: u32 = 3;
const MENU_DETAILS: u32 = 4;
const MENU_SEARCH_ONLINE: u32 = 5;

static COLUMNS: [Column; 6] = [column("Name", 180), column("PID", 74), column("Description", 360), column("Status", 120), column("Display name", 260), column("Group", 120)];

pub struct ServicesModel;

impl GridModel for ServicesModel {
    type Row = ServiceRow;
    const COLUMNS: &'static [Column] = &COLUMNS;

    fn cell(row: &ServiceRow, column: usize, out: &mut String) {
        match column {
            0 => out.push_str(&row.name),
            1 if row.pid != 0 => format::push_u64(out, row.pid as u64),
            2 => out.push_str(&row.description),
            3 => out.push_str(row.status),
            4 => out.push_str(&row.display_name),
            5 => out.push_str(&row.group),
            _ => {}
        }
    }

    fn sort_key(row: &ServiceRow, column: usize) -> SortKey<'_> {
        match column {
            0 => SortKey::Text(&row.name),
            1 => SortKey::Number(row.pid as u64),
            2 => SortKey::Text(&row.description),
            3 => SortKey::Exact(row.status),
            4 => SortKey::Text(&row.display_name),
            _ => SortKey::Text(&row.group),
        }
    }

    fn matches(row: &ServiceRow, filter: &str) -> bool {
        has(&row.name, filter)
            || Self::pid(row).is_some_and(|pid| number_contains(pid as u64, filter))
            || has(&row.display_name, filter)
            || has(&row.description, filter)
            || has(row.status, filter)
            || has(&row.group, filter)
    }

    fn status(row: &ServiceRow) -> &str {
        row.status
    }

    fn pid(row: &ServiceRow) -> Option<u32> {
        (row.pid != 0).then_some(row.pid)
    }

    fn key(row: &ServiceRow) -> u64 {
        key_of(&row.name)
    }
}

#[derive(Clone, Copy)]
enum Action {
    Start,
    Stop,
    Restart,
}

struct Parts {
    toolbar: Toolbar,
    grid: Grid<ServicesModel>,
}

pub struct ServicesPage {
    me: Weak<ServicesPage>,
    hwnd: Cell<HWND>,
    parts: OnceCell<Parts>,
    loading: Cell<bool>,
    listed_at: Cell<i64>,
    reload: Cell<bool>,
    active: Cell<bool>,
    suspended: Cell<bool>,
}

impl ServicesPage {
    pub fn create(parent: HWND) -> Rc<ServicesPage> {
        let page = Rc::new_cyclic(|me| ServicesPage {
            me: me.clone(),
            hwnd: Cell::new(std::ptr::null_mut()),
            parts: OnceCell::new(),
            loading: Cell::new(false),
            listed_at: Cell::new(0),
            reload: Cell::new(false),
            active: Cell::new(false),
            suspended: Cell::new(false),
        });
        let hwnd = win::create(PANEL_CLASS, "", WS_CHILD | WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, rect(0, 0, 0, 0), parent, page.clone());
        page.hwnd.set(hwnd);
        let toolbar = Toolbar::create(
            hwnd,
            &[
                (ID_START, "Start", ButtonKind::Tool),
                (ID_STOP, "Stop", ButtonKind::Tool),
                (ID_RESTART, "Restart", ButtonKind::Tool),
                (ID_OPEN_SERVICES, "Open Services", ButtonKind::Tool),
                (ID_SEARCH_ONLINE, "Search online", ButtonKind::Tool),
                (ID_REFRESH, "Refresh", ButtonKind::Tool),
            ],
        );
        let grid = Grid::create(hwnd, ID_TABLE, PageKind::Services.name());
        let _ = page.parts.set(Parts { toolbar, grid });
        page
    }

    fn grid(&self) -> Option<&Grid<ServicesModel>> {
        self.parts.get().map(|parts| &parts.grid)
    }

    /// Keeps the list current while somebody can see it.
    fn update_timer(&self) {
        let hwnd = self.hwnd.get();
        if self.active.get() && !self.suspended.get() && app().settings.borrow().update_speed != UpdateSpeed::Paused {
            unsafe { SetTimer(hwnd, TIMER_REFRESH, REFRESH_MS, None) };
        } else {
            unsafe { KillTimer(hwnd, TIMER_REFRESH) };
        }
    }

    /// Lists the services on a worker thread. A request while one is running is queued, so
    /// the result of an action is never missed.
    fn load(&self) {
        if self.loading.replace(true) {
            self.reload.set(true);
            return;
        }
        let repository = app().services.clone();
        let me = self.me.clone();
        let started = run_task(
            move || {
                let mut now = FILETIME::default();
                unsafe { GetSystemTimeAsFileTime(&mut now) };
                let listed_at = ((now.dwHighDateTime as i64) << 32) | now.dwLowDateTime as i64;
                (listed_at, repository.lock().map(|mut repository| repository.list()).unwrap_or_default())
            },
            move |(listed_at, rows)| {
                let Some(page) = me.upgrade() else {
                    return;
                };
                page.loading.set(false);
                // Start and Stop return while the service is still on its way: look again until it settles.
                if rows.iter().any(|row| row.status.ends_with("pending")) && win::is_visible(page.hwnd.get()) {
                    unsafe { SetTimer(page.hwnd.get(), TIMER_PENDING, 1000, None) };
                }
                if let Some(grid) = page.grid() {
                    page.listed_at.set(listed_at);
                    crate::dev::time("services_list", || grid.set_rows(Rc::new(rows)));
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

    fn act(&self, action: Action) {
        let Some((rows, index)) = self.grid().and_then(Grid::first_selected) else {
            return;
        };
        let name = rows[index].name.clone();
        let me = self.me.clone();
        run_task(
            move || {
                SERVICE_ACTIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let result = match action {
                    Action::Start => services::start(&name),
                    Action::Stop => services::stop(&name),
                    Action::Restart => services::restart(&name),
                };
                SERVICE_ACTIONS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                result
            },
            move |result| {
                let Some(page) = me.upgrade() else {
                    return;
                };
                if let Err(error) = result {
                    message_box(page.hwnd.get(), &error.message, "Service action", MB_OK | MB_ICONERROR);
                }
                page.load();
            },
        );
        // A restart can take a while; show the states it goes through.
        unsafe { SetTimer(self.hwnd.get(), TIMER_PENDING, 1000, None) };
    }

    fn command(&self, id: i32) {
        match id {
            ID_START => self.act(Action::Start),
            ID_STOP => self.act(Action::Stop),
            ID_RESTART => self.act(Action::Restart),
            ID_OPEN_SERVICES => {
                if let Err(error) = shell::shell_execute("services.msc", None, None) {
                    message_box(self.hwnd.get(), &error.message, "Open Services", MB_OK | MB_ICONERROR);
                }
            }
            ID_SEARCH_ONLINE => {
                if let Some((rows, index)) = self.grid().and_then(Grid::first_selected) {
                    if let Err(error) = shell::search_online(&rows[index].name) {
                        message_box(self.hwnd.get(), &error.message, "Search online", MB_OK | MB_ICONERROR);
                    }
                }
            }
            ID_REFRESH => self.load(),
            _ => {}
        }
    }

    fn context_menu(&self, x: i32, y: i32) {
        let Some(grid) = self.grid() else {
            return;
        };
        let selected = grid.first_selected();
        let has_selection = selected.is_some();
        let (status, pid) = selected.as_ref().map_or(("", 0), |(rows, index)| (rows[*index].status, rows[*index].pid));
        let listed_at = self.listed_at.get(); // another list can arrive while the menu is open
        let is_running = matches!(status, "Running" | "Paused");
        let menu = Menu::new();
        menu.item(MENU_START, "Start", status == "Stopped")
            .item(MENU_STOP, "Stop", is_running)
            .item(MENU_RESTART, "Restart", is_running)
            .separator()
            .item(MENU_DETAILS, "Go to details", pid > 0)
            .item(MENU_SEARCH_ONLINE, "Search online", has_selection);
        let table = grid.table.hwnd();
        let (x, y) = context_position(table, x, y, &win::client_rect(table));
        match menu.track(self.hwnd.get(), x, y) {
            MENU_START => self.act(Action::Start),
            MENU_STOP => self.act(Action::Stop),
            MENU_RESTART => self.act(Action::Restart),
            MENU_DETAILS if pid > 0 => app().window().go_to_details(super::details::ProcessTarget::Service { pid, listed_at }),
            MENU_SEARCH_ONLINE => self.command(ID_SEARCH_ONLINE),
            _ => {}
        }
    }
}

impl WindowProc for ServicesPage {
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
            WM_TIMER if wparam == TIMER_PENDING => {
                unsafe { KillTimer(hwnd, TIMER_PENDING) };
                self.load();
                Some(0)
            }
            WM_TIMER if wparam == TIMER_REFRESH => {
                if !self.loading.get() {
                    self.load();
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

impl Page for ServicesPage {
    fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    fn kind(&self) -> PageKind {
        PageKind::Services
    }

    fn list(&self) -> Option<&dyn super::PageList> {
        self.grid().map(|grid| grid as &dyn super::PageList)
    }

    fn activate(&self) {
        self.active.set(true);
        self.load();
        self.update_timer();
    }

    fn deactivate(&self) {
        self.active.set(false);
        self.update_timer();
    }

    fn set_suspended(&self, suspended: bool) {
        self.suspended.set(suspended);
        if self.active.get() {
            if !suspended {
                self.load();
            }
            self.update_timer();
        }
    }

    fn changed(&self, change: Change) {
        if change == Change::Settings {
            self.update_timer();
        }
    }

    fn refresh(&self) {
        self.load();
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
