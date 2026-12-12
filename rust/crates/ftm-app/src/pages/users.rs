//! Users: signed-in sessions with each one's processes, CPU and memory.

use std::cell::{Cell, OnceCell};
use std::cmp::Ordering;
use std::rc::{Rc, Weak};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_YESNO, WM_COMMAND, WM_NOTIFY, WM_SIZE, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT};

use ftm_core::format;
use ftm_core::proc::SampleOptions;
use ftm_core::users::{self, UserSessionRow};

use super::{Change, Grid, GridEvent, GridModel, Needs, Page, PageKind, Toolbar, cmp_f64, cmp_text, common_message, has, layout_table_page};
use crate::app::{app, run_task};
use crate::ui::button::{self, ButtonKind};
use crate::ui::table::{Column, column, column_desc};
use crate::ui::win::{self, PANEL_CLASS, WindowProc, message_box, rect};

const ID_DISCONNECT: i32 = 101;
const ID_SIGN_OFF: i32 = 102;
const ID_REFRESH: i32 = 103;
const ID_TABLE: i32 = 200;

static COLUMNS: [Column; 6] = [column("User", 240), column("Session", 84), column("Status", 130), column("Processes", 92), column_desc("CPU", 78), column_desc("Memory", 105)];

pub struct UsersModel;

impl GridModel for UsersModel {
    type Row = UserSessionRow;
    const COLUMNS: &'static [Column] = &COLUMNS;

    fn cell(row: &UserSessionRow, column: usize, out: &mut String) {
        match column {
            0 => out.push_str(&row.user_name),
            1 => format::push_u64(out, row.session_id as u64),
            2 => out.push_str(row.state),
            3 => format::push_u64(out, row.process_count as u64),
            4 => format::push_percent(out, row.cpu_percent),
            5 => format::push_bytes_u64(out, row.memory),
            _ => {}
        }
    }

    fn compare(a: &UserSessionRow, b: &UserSessionRow, column: usize) -> Ordering {
        match column {
            0 => cmp_text(&a.user_name, &b.user_name),
            1 => a.session_id.cmp(&b.session_id),
            2 => a.state.cmp(b.state),
            3 => a.process_count.cmp(&b.process_count),
            4 => cmp_f64(a.cpu_percent, b.cpu_percent),
            5 => a.memory.cmp(&b.memory),
            _ => Ordering::Equal,
        }
    }

    fn matches(row: &UserSessionRow, filter: &str) -> bool {
        has(&row.user_name, filter)
    }

    fn key(row: &UserSessionRow) -> u64 {
        row.session_id as u64
    }
}

struct Parts {
    toolbar: Toolbar,
    grid: Grid<UsersModel>,
}

pub struct UsersPage {
    me: Weak<UsersPage>,
    hwnd: Cell<HWND>,
    parts: OnceCell<Parts>,
}

impl UsersPage {
    pub fn create(parent: HWND) -> Rc<UsersPage> {
        let page = Rc::new_cyclic(|me| UsersPage { me: me.clone(), hwnd: Cell::new(std::ptr::null_mut()), parts: OnceCell::new() });
        let hwnd = win::create(PANEL_CLASS, "", WS_CHILD | WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, rect(0, 0, 0, 0), parent, page.clone());
        page.hwnd.set(hwnd);
        let toolbar = Toolbar::create(hwnd, &[(ID_DISCONNECT, "Disconnect", ButtonKind::Tool), (ID_SIGN_OFF, "Sign off", ButtonKind::Tool), (ID_REFRESH, "Refresh", ButtonKind::Tool)]);
        let grid = Grid::create(hwnd, ID_TABLE, PageKind::Users.name());
        let _ = page.parts.set(Parts { toolbar, grid });
        page
    }

    fn grid(&self) -> Option<&Grid<UsersModel>> {
        self.parts.get().map(|parts| &parts.grid)
    }

    fn act(&self, sign_off: bool) {
        let Some((rows, index)) = self.grid().and_then(Grid::first_selected) else {
            return;
        };
        let row = &rows[index];
        let (title, question) = if sign_off {
            ("Sign off", format!("Sign off {} (session {})? Unsaved work will be lost.", row.user_name, row.session_id))
        } else {
            ("Disconnect", format!("Disconnect {} (session {})?", row.user_name, row.session_id))
        };
        if message_box(self.hwnd.get(), &question, title, MB_YESNO | MB_ICONWARNING) != IDYES {
            return;
        }

        let session = row.session_id;
        let me = self.me.clone();
        run_task(
            move || if sign_off { users::logoff(session) } else { users::disconnect(session) },
            move |result| {
                if let (Err(error), Some(page)) = (result, me.upgrade()) {
                    message_box(page.hwnd.get(), &error.message, title, MB_OK | MB_ICONERROR);
                }
                app().window().request_refresh();
            },
        );
    }
}

impl WindowProc for UsersPage {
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
                match button::clicked(wparam) {
                    Some(ID_DISCONNECT) => self.act(false),
                    Some(ID_SIGN_OFF) => self.act(true),
                    Some(ID_REFRESH) => self.refresh(),
                    _ => {}
                }
                Some(0)
            }
            WM_NOTIFY => match parts.grid.notify(lparam) {
                GridEvent::Handled(result) => Some(result),
                GridEvent::DeletePressed | GridEvent::NotMine => None,
            },
            _ => None,
        }
    }
}

impl Page for UsersPage {
    fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    fn kind(&self) -> PageKind {
        PageKind::Users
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
        // The rollup needs no per-process facts, so no process is opened for it.
        Needs { procs: Some(SampleOptions { resolve: false, details: false }), sessions: true }
    }

    fn changed(&self, change: Change) {
        if change != Change::Processes {
            return;
        }
        if let Some(grid) = self.grid() {
            let app = app();
            let rows = users::build_rows(&app.sessions.borrow(), &app.rows.borrow());
            grid.set_rows(Rc::new(rows));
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
