//! The main window: navigation on the left, the page title and search box on top, the
//! current page below. It also drives sampling: one timer, at most one request in flight,
//! and process sampling only while a page that shows processes is on screen.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow,
};
use windows_sys::Win32::UI::Controls::{EM_SETCUEBANNER, EM_SETMARGINS};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus, VK_ESCAPE, VK_F, VK_F5};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, DestroyWindow, EC_LEFTMARGIN, EC_RIGHTMARGIN, EN_CHANGE, EN_KILLFOCUS, EN_SETFOCUS, ES_AUTOHSCROLL, GetForegroundWindow, GetWindowRect,
    HICON, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindowVisible, IsZoomed, KillTimer, MINMAXINFO, MSG, PostQuitMessage, RegisterWindowMessageW,
    SIZE_MAXIMIZED, SIZE_MINIMIZED, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_CTLCOLOREDIT,
    WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_SYSKEYDOWN, WM_LBUTTONDBLCLK, WM_PAINT, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SIZE,
    UIS_SET, UISF_HIDEACCEL, UISF_HIDEFOCUS, WM_CHANGEUISTATE, WM_SYSCOLORCHANGE, WM_TIMER, WM_WINDOWPOSCHANGED, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
};
use windows_sys::w;

use ftm_core::proc::{ProcRow, SampleOptions};
use ftm_core::settings::UNSET_POSITION;
use ftm_core::win::{from_wide_ptr, to_wide};

use crate::app::{WM_APP_SAMPLED, WM_APP_SENSORS, WM_APP_TASK, WM_APP_TRAY, WM_APP_UPDATES, app, drain_tasks};
use crate::instance;
use crate::pages::{Change, Needs, Page, PageKind, control_colors};
use crate::sampler::{SampleRequest, SampleResult};
use crate::tray;
use crate::ui::button::{self, ButtonKind};
use crate::ui::menu::Menu;
use crate::ui::paint::{paint_buffered, release_buffer};
use crate::ui::theme::{self, ControlStyle, Metrics, Theme, style_control, style_frame};
use crate::ui::win::{self, WindowProc, client_size, create_control, hiword, invalidate, loword, move_window, rect, send, set_font};
use crate::{dev, pages};

const TIMER_TICK: usize = 1;
const TIMER_UPDATE_CHECK: usize = 2;
const ID_NAV_BASE: i32 = 1000;
const ID_SEARCH: i32 = 900;
const MENU_RESTORE: u32 = 1;
const MENU_EXIT: u32 = 2;

/// Sizes at 100%.
const NAV_WIDTH: i32 = 180;
const HEADER_HEIGHT: i32 = 58;
const TITLE_COLUMN: i32 = 260;
const MIN_WIDTH: i32 = 920;
const MIN_HEIGHT: i32 = 600;

pub struct MainWindow {
    hwnd: Cell<HWND>,
    nav: RefCell<Vec<HWND>>,
    search: Cell<HWND>,
    search_focused: Cell<bool>,
    pages: RefCell<Vec<Option<Rc<dyn Page>>>>,
    current: Cell<Option<PageKind>>,
    suspended: Cell<bool>,
    /// Restored-state bounds in screen coordinates, for saving.
    normal_bounds: Cell<RECT>,
    /// Whether the window was maximized before it was minimized.
    restore_maximized: Cell<bool>,
    in_flight: Cell<bool>,
    pending: Cell<bool>,
    paths_warm: Cell<bool>,
    details_warm: Cell<bool>,
    rows_time: Cell<Option<Instant>>,
    spare_rows: RefCell<Vec<ProcRow>>,
    affinity_pending: RefCell<Vec<u32>>,
    last_focus: Cell<HWND>,
    /// A key went to the window; focus cues may show from then on.
    keyboard_used: Cell<bool>,
    small_icon: HICON,
    taskbar_created: u32,
    tray_shown: Cell<bool>,
    exiting: Cell<bool>,
}

impl MainWindow {
    pub fn create(small_icon: HICON) -> Rc<MainWindow> {
        let window = Rc::new(MainWindow {
            hwnd: Cell::new(std::ptr::null_mut()),
            nav: RefCell::new(Vec::new()),
            search: Cell::new(std::ptr::null_mut()),
            search_focused: Cell::new(false),
            pages: RefCell::new(vec![None, None, None, None, None, None, None]),
            current: Cell::new(None),
            suspended: Cell::new(false),
            normal_bounds: Cell::new(rect(0, 0, 0, 0)),
            restore_maximized: Cell::new(false),
            in_flight: Cell::new(false),
            pending: Cell::new(false),
            paths_warm: Cell::new(false),
            details_warm: Cell::new(false),
            rows_time: Cell::new(None),
            spare_rows: RefCell::new(Vec::new()),
            affinity_pending: RefCell::new(Vec::new()),
            last_focus: Cell::new(std::ptr::null_mut()),
            keyboard_used: Cell::new(false),
            small_icon,
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            tray_shown: Cell::new(false),
            exiting: Cell::new(false),
        });

        let bounds = initial_bounds();
        let class = to_wide(instance::MAIN_CLASS);
        let hwnd = win::create(class.as_ptr(), &instance::window_title(), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, bounds, std::ptr::null_mut(), window.clone());
        window.hwnd.set(hwnd);
        instance::allow_activation(hwnd);

        // The window can land on a monitor with another scale than the system's.
        let dpi = dev::dpi_override().unwrap_or_else(|| unsafe { GetDpiForWindow(hwnd) });
        if dpi != 0 && dpi != app().metrics.get().dpi {
            let previous = app().metrics.replace(Metrics::create(dpi));
            previous.destroy();
        }

        let mut nav = Vec::new();
        for (index, kind) in PageKind::ALL.iter().enumerate() {
            nav.push(button::create(hwnd, ID_NAV_BASE + index as i32, kind.name(), ButtonKind::Nav));
        }
        *window.nav.borrow_mut() = nav;

        let search = create_control(w!("EDIT"), "", WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32, 0, hwnd, ID_SEARCH);
        set_font(search, app().metrics.get().font);
        send(search, EM_SETCUEBANNER, 1, to_wide("Search").as_ptr() as isize);
        send(search, EM_SETMARGINS, (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize, 0);
        window.search.set(search);

        window.apply_theme();
        window.apply_settings_to_window();
        // Focus rectangles and access keys show once the keyboard is used, as in dialogs.
        send(hwnd, WM_CHANGEUISTATE, UIS_SET as usize | ((UISF_HIDEFOCUS | UISF_HIDEACCEL) as usize) << 16, 0);
        window
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    /// Builds the start page, puts its first data in, and shows the window.
    pub fn start(&self, kind: PageKind) {
        self.layout();
        self.show_page(kind);
        let maximized = app().settings.borrow().window_maximized;
        unsafe {
            ShowWindow(self.hwnd(), if maximized { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL });
            // Paint everything now rather than from the message loop, so the first frame is complete.
            RedrawWindow(self.hwnd(), std::ptr::null(), std::ptr::null_mut(), RDW_UPDATENOW | RDW_ALLCHILDREN);
        }
        dev::first_frame();
        self.update_timer();
        // A quiet check for updates once the window is up. Not in a development instance: it is
        // never updated, and each check spends GitHub's hourly allowance of requests, which is
        // shared with the installed copies on this machine.
        if ftm_core::settings::dev_instance().is_none() {
            unsafe { SetTimer(self.hwnd(), TIMER_UPDATE_CHECK, 1500, None) };
        }
    }

    fn page(&self, kind: PageKind) -> Rc<dyn Page> {
        if let Some(page) = self.pages.borrow()[kind.index()].clone() {
            return page;
        }
        let hwnd = self.hwnd();
        let page: Rc<dyn Page> = match kind {
            PageKind::Processes => pages::processes::ProcessesPage::create(hwnd),
            PageKind::Performance => pages::performance::PerformancePage::create(hwnd),
            PageKind::Startup => pages::startup::StartupPage::create(hwnd),
            PageKind::Users => pages::users::UsersPage::create(hwnd),
            PageKind::Details => pages::details::DetailsPage::create(hwnd),
            PageKind::Services => pages::services::ServicesPage::create(hwnd),
            PageKind::Settings => pages::settings::SettingsPage::create(hwnd),
        };
        self.pages.borrow_mut()[kind.index()] = Some(page.clone());
        let host = self.page_rect();
        move_window(page.hwnd(), host.left, host.top, host.right - host.left, host.bottom - host.top);
        page
    }

    fn current_page(&self) -> Option<Rc<dyn Page>> {
        let kind = self.current.get()?;
        self.pages.borrow()[kind.index()].clone()
    }

    pub fn show_page(&self, kind: PageKind) {
        let page = self.page(kind);
        if let Some(previous) = self.current_page() {
            if previous.kind() != kind {
                previous.deactivate();
                win::show(previous.hwnd(), false);
            }
        }
        self.current.set(Some(kind));
        app().settings.borrow_mut().last_page = Some(kind.name().to_string());

        for (index, button) in self.nav.borrow().iter().enumerate() {
            button::set_checked(*button, index == kind.index());
        }
        self.layout();
        win::set_text(self.search.get(), "");
        invalidate(self.hwnd());

        // Rows older than a tick would show processes that have exited, so get fresh ones
        // first; a page that shows process details also starts filling those in.
        let needs = page.needs();
        let details_missing = needs.procs.is_some_and(|options| options.details) && !self.details_warm.get();
        if needs.procs.is_some() && (!self.rows_fresh() || details_missing || needs.sessions) {
            self.sample_blocking();
        }
        win::show(page.hwnd(), true);
        page.set_suspended(self.suspended.get());
        page.activate();
        let focus = page.focus_target();
        if !focus.is_null() {
            unsafe { SetFocus(focus) };
        }
    }

    fn rows_fresh(&self) -> bool {
        let interval = app().settings.borrow().update_speed.milliseconds().max(1000) as u64;
        self.rows_time.get().is_some_and(|time| time.elapsed() < Duration::from_millis(interval * 2))
    }

    pub fn go_to_details(&self, pid: u32) {
        self.show_page(PageKind::Details);
        if let Some(page) = self.current_page() {
            page.focus_process(pid);
        }
    }

    pub fn invalidate_affinity(&self, pid: u32) {
        self.affinity_pending.borrow_mut().push(pid);
        self.request_refresh();
    }

    /// Samples now (after a user action or for a page that has just been shown).
    pub fn request_refresh(&self) {
        self.tick(true);
    }

    pub fn exit(&self) {
        send(self.hwnd(), WM_CLOSE, 0, 0);
    }

    // ---- sampling -------------------------------------------------------------------

    fn tick(&self, forced: bool) {
        let hwnd = self.hwnd();
        // Holding Ctrl in the app freezes live updates, like Task Manager.
        if !forced && unsafe { GetForegroundWindow() } == hwnd && win::ctrl_down() {
            return;
        }
        if self.in_flight.get() {
            self.pending.set(self.pending.get() || forced);
            return;
        }

        let needs = if self.suspended.get() { Needs::default() } else { self.current_page().map(|page| page.needs()).unwrap_or_default() };
        let mut resolve_after = None;
        let procs = needs.procs.map(|options| {
            let mut options = options;
            if options.resolve && !self.paths_warm.get() {
                // The first sample opens no process, so it is ready at once; paths follow.
                options.resolve = false;
                resolve_after = Some(false);
            }
            if options.details && !self.details_warm.get() {
                options.details = false;
                resolve_after = Some(true);
            }
            options
        });
        let request = SampleRequest {
            perf: true,
            procs,
            sessions: needs.sessions,
            resolve_after,
            rows: std::mem::take(&mut *self.spare_rows.borrow_mut()),
            invalidate_affinity: std::mem::take(&mut *self.affinity_pending.borrow_mut()),
        };
        if app().sampler.send(request) {
            self.in_flight.set(true);
        }
    }

    /// Waits (briefly) for a sample with the current page's data, without the message loop.
    fn sample_blocking(&self) {
        let deadline = Instant::now() + Duration::from_millis(300);
        let wait = |window: &MainWindow| {
            while window.in_flight.get() {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return;
                };
                match app().sampler.receive_timeout(remaining) {
                    Some(result) => window.handle_result(result, false),
                    None => return,
                }
            }
        };
        wait(self);
        self.tick(true);
        wait(self);
    }

    /// Takes one sample synchronously for the first frame (the request was sent at startup).
    pub fn take_first_sample(&self) {
        self.in_flight.set(true);
        if let Some(result) = app().sampler.receive_timeout(Duration::from_millis(250)) {
            self.handle_result(result, false);
        }
    }

    fn on_sampled(&self) {
        while let Some(result) = app().sampler.try_receive() {
            self.handle_result(result, true);
        }
    }

    fn handle_result(&self, result: SampleResult, notify: bool) {
        let app = app();
        if let Some(details) = result.resolved {
            self.paths_warm.set(true);
            if details {
                self.details_warm.set(true);
            }
            if let Some(page) = self.current_page() {
                page.changed(Change::Resolved);
            }
            return;
        }

        self.in_flight.set(false);
        if let Some(perf) = result.perf {
            app.history.borrow_mut().record(&perf);
            *app.perf.borrow_mut() = Some(Rc::new(perf));
        }
        if let Some(sessions) = result.sessions {
            *app.sessions.borrow_mut() = Rc::new(sessions);
        }
        let mut old_rows = None;
        if let Some(rows) = result.rows {
            old_rows = Some(app.rows.replace(Rc::new(rows)));
            self.rows_time.set(Some(Instant::now()));
        }

        if notify || old_rows.is_some() {
            if let Some(page) = self.current_page() {
                if old_rows.is_some() {
                    page.changed(Change::Processes);
                }
                if app.perf.borrow().is_some() {
                    page.changed(Change::Perf);
                }
            }
        }

        // The previous buffer goes back to the sampler when nothing else holds it.
        if let Some(old) = old_rows {
            if let Ok(mut rows) = Rc::try_unwrap(old) {
                rows.clear();
                *self.spare_rows.borrow_mut() = rows;
            }
        }

        if self.pending.replace(false) {
            self.tick(true);
        }
    }

    fn update_timer(&self) {
        let interval = app().settings.borrow().update_speed.milliseconds();
        unsafe {
            if interval == 0 {
                KillTimer(self.hwnd(), TIMER_TICK);
            } else {
                SetTimer(self.hwnd(), TIMER_TICK, interval, None);
            }
        }
    }

    // ---- settings, theme, scale -----------------------------------------------------

    /// Saves the settings and applies them. Returns false when the file could not be written.
    pub fn apply_settings(&self) -> bool {
        let saved = app().settings.borrow().try_save();
        self.apply_settings_to_window();
        self.apply_theme();
        self.update_timer();
        for page in self.pages.borrow().iter().flatten() {
            page.changed(Change::Settings);
        }
        saved
    }

    fn apply_settings_to_window(&self) {
        let (on_top, tray) = {
            let settings = app().settings.borrow();
            (settings.always_on_top, settings.hide_when_minimized)
        };
        unsafe {
            SetWindowPos(self.hwnd(), if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST }, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        self.set_tray(tray);
    }

    fn set_tray(&self, shown: bool) {
        if self.tray_shown.replace(shown) == shown {
            return;
        }
        if shown {
            tray::add(self.hwnd(), self.small_icon, &instance::window_title());
        } else {
            tray::remove(self.hwnd());
        }
    }

    fn apply_theme(&self) {
        let app = app();
        let setting = app.settings.borrow().theme.clone();
        theme::set_app_mode(&setting);
        let previous = app.theme.replace(Theme::resolve(&setting));
        let dark = app.theme.get().dark;
        style_frame(self.hwnd(), dark);
        style_control(self.search.get(), dark, ControlStyle::Field);
        for page in self.pages.borrow().iter().flatten() {
            page.apply_theme();
        }
        unsafe { RedrawWindow(self.hwnd(), std::ptr::null(), std::ptr::null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN) };
        previous.destroy();
    }

    fn on_dpi_changed(&self, dpi: u32, suggested: &RECT) {
        let app = app();
        let previous = app.metrics.replace(Metrics::create(dpi));
        set_font(self.search.get(), app.metrics.get().font);
        for page in self.pages.borrow().iter().flatten() {
            page.apply_dpi(previous.dpi, dpi);
        }
        unsafe {
            SetWindowPos(self.hwnd(), std::ptr::null_mut(), suggested.left, suggested.top, suggested.right - suggested.left, suggested.bottom - suggested.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.layout();
        invalidate(self.hwnd());
        previous.destroy();
    }

    // ---- layout and painting ------------------------------------------------------

    fn page_rect(&self) -> RECT {
        let metrics = app().metrics.get();
        let (width, height) = client_size(self.hwnd());
        rect(metrics.px(NAV_WIDTH), metrics.px(HEADER_HEIGHT), width, height)
    }

    fn search_frame(&self) -> RECT {
        let metrics = app().metrics.get();
        let (width, _) = client_size(self.hwnd());
        let left = metrics.px(NAV_WIDTH) + metrics.px(10) + metrics.px(TITLE_COLUMN) + metrics.px(4);
        let height = metrics.line + metrics.px(12);
        let top = (metrics.px(HEADER_HEIGHT) - height) / 2;
        rect(left, top, (width - metrics.px(10)).max(left + metrics.px(80)), top + height)
    }

    fn uses_search(&self) -> bool {
        self.current_page().is_some_and(|page| page.uses_search())
    }

    fn layout(&self) {
        let metrics = app().metrics.get();
        let padding = metrics.px(8) + metrics.px(3);
        let mut y = padding + metrics.px(42) + metrics.px(6);
        for button in self.nav.borrow().iter() {
            move_window(*button, padding, y, metrics.px(156), metrics.px(34));
            y += metrics.px(34) + metrics.px(6);
        }

        let frame = self.search_frame();
        let search = self.search.get();
        let inner_left = frame.left + metrics.px(8);
        let inner_right = frame.right - metrics.px(8) - metrics.line;
        move_window(search, inner_left, frame.top + (frame.bottom - frame.top - metrics.line) / 2, inner_right - inner_left, metrics.line);
        win::show(search, self.uses_search());

        let host = self.page_rect();
        if let Some(page) = self.current_page() {
            move_window(page.hwnd(), host.left, host.top, host.right - host.left, host.bottom - host.top);
        }
    }

    fn paint(&self, hwnd: HWND) {
        let app = app();
        let theme = app.theme.get();
        let metrics = app.metrics.get();
        let title = self.current.get().map_or("", PageKind::name);
        let uses_search = self.uses_search();
        let frame = self.search_frame();
        let search_focused = self.search_focused.get();
        let (width, _) = client_size(hwnd);
        paint_buffered(hwnd, theme.back, |surface| {
            let padding = metrics.px(8) + metrics.px(3);
            surface.draw_text(
                &rect(padding, padding, padding + metrics.px(156), padding + metrics.px(42)),
                ftm_core::PRODUCT_NAME,
                metrics.bold,
                theme.fore,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );

            let title_left = metrics.px(NAV_WIDTH) + metrics.px(13);
            let title_right = if uses_search { frame.left - metrics.px(8) } else { width - metrics.px(10) };
            surface.draw_text(&rect(title_left, 0, title_right, metrics.px(HEADER_HEIGHT)), title, metrics.title, theme.fore, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

            if uses_search {
                surface.fill(&frame, theme.panel);
                surface.frame(&frame, if search_focused { theme.accent } else { theme.border });
                if search_focused {
                    // A thicker bottom edge marks the focused field, as in Windows 11.
                    surface.fill(&rect(frame.left + 1, frame.bottom - 2, frame.right - 1, frame.bottom - 1), theme.accent);
                }
                let icon = rect(frame.right - metrics.px(8) - metrics.line, frame.top, frame.right - metrics.px(6), frame.bottom);
                // U+E721 is the search glyph of the system's icon font.
                surface.draw_text(&icon, "\u{E721}", metrics.icon, theme.dim, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
        });
    }

    // ---- window state -------------------------------------------------------------

    fn update_suspended(&self) {
        let hwnd = self.hwnd();
        let suspended = unsafe { IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 };
        if self.suspended.replace(suspended) == suspended {
            return;
        }
        if let Some(page) = self.current_page() {
            page.set_suspended(suspended);
        }
        if suspended {
            // Nothing is painted while hidden; give the paint buffer back.
            release_buffer();
        } else {
            self.tick(true);
        }
    }

    fn restore(&self) {
        let hwnd = self.hwnd();
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, if self.restore_maximized.get() { SW_SHOWMAXIMIZED } else { SW_RESTORE });
            }
            SetForegroundWindow(hwnd);
        }
        self.update_suspended();
    }

    fn save_window_state(&self) {
        let hwnd = self.hwnd();
        let bounds = self.normal_bounds.get();
        let maximized = unsafe { IsZoomed(hwnd) != 0 || (IsIconic(hwnd) != 0 && self.restore_maximized.get()) };
        let mut settings = app().settings.borrow_mut();
        if bounds.right > bounds.left {
            settings.window_left = bounds.left;
            settings.window_top = bounds.top;
            settings.window_width = bounds.right - bounds.left;
            settings.window_height = bounds.bottom - bounds.top;
        }
        settings.window_maximized = maximized;
        settings.try_save();
    }

    fn tray_menu(&self) {
        let menu = Menu::new();
        menu.item(MENU_RESTORE, "Restore", true).item(MENU_EXIT, "Exit", true);
        let (x, y) = win::cursor_screen();
        match menu.track(self.hwnd(), x, y) {
            MENU_RESTORE => self.restore(),
            MENU_EXIT => self.exit(),
            _ => {}
        }
    }

    /// Keyboard shortcuts that work anywhere in the window. True when the key was used.
    pub fn translate_key(&self, msg: &MSG) -> bool {
        if msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN {
            self.keyboard_used.set(true);
        }
        if msg.message != WM_KEYDOWN {
            return false;
        }
        let key = msg.wParam as u16;
        if key == VK_F5 {
            if let Some(page) = self.current_page() {
                page.refresh();
            }
            return true;
        }
        if key == VK_F && win::ctrl_down() && self.uses_search() {
            unsafe { SetFocus(self.search.get()) };
            return true;
        }
        if key == VK_ESCAPE && msg.hwnd == self.search.get() {
            win::set_text(self.search.get(), "");
            return true;
        }
        false
    }

    fn on_command(&self, id: i32, code: u32) {
        if (ID_NAV_BASE..ID_NAV_BASE + PageKind::ALL.len() as i32).contains(&id) {
            let kind = PageKind::ALL[(id - ID_NAV_BASE) as usize];
            if self.current.get() != Some(kind) {
                self.show_page(kind);
            }
            return;
        }
        if id == ID_SEARCH {
            match code {
                EN_CHANGE => {
                    let text = win::get_text(self.search.get());
                    if let Some(page) = self.current_page() {
                        page.apply_search(&text);
                    }
                }
                EN_SETFOCUS | EN_KILLFOCUS => {
                    self.search_focused.set(code == EN_SETFOCUS);
                    win::invalidate_rect(self.hwnd(), &self.search_frame());
                }
                _ => {}
            }
        }
    }

    fn update_marker(&self) {
        let available = app().updates.is_update_available();
        if let Some(settings) = self.nav.borrow().get(PageKind::Settings.index()) {
            button::set_marker(*settings, available);
        }
    }
}

impl WindowProc for MainWindow {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        if msg == instance::activation_message() && msg != 0 {
            self.restore();
            return Some(0);
        }
        if msg == self.taskbar_created && msg != 0 && self.tray_shown.get() {
            // Explorer restarted: the notification area forgot the icon.
            tray::add(hwnd, self.small_icon, &instance::window_title());
            return Some(0);
        }

        match msg {
            WM_ERASEBKGND => Some(1),
            WM_PAINT => {
                crate::dev::time("paint_main", || self.paint(hwnd));
                Some(0)
            }
            WM_SIZE => {
                match wparam as u32 {
                    SIZE_MINIMIZED => {
                        if app().settings.borrow().hide_when_minimized {
                            unsafe { ShowWindow(hwnd, SW_HIDE) };
                        }
                    }
                    SIZE_MAXIMIZED => self.restore_maximized.set(true),
                    _ => self.restore_maximized.set(false),
                }
                self.layout();
                self.update_suspended();
                invalidate(hwnd);
                Some(0)
            }
            WM_WINDOWPOSCHANGED => {
                // A minimized window sits at -32000; only restored bounds are the user's.
                unsafe {
                    if IsIconic(hwnd) == 0 && IsZoomed(hwnd) == 0 {
                        let mut bounds = rect(0, 0, 0, 0);
                        GetWindowRect(hwnd, &mut bounds);
                        self.normal_bounds.set(bounds);
                    }
                }
                self.update_suspended();
                None
            }
            WM_GETMINMAXINFO => {
                let metrics = app().metrics.get();
                let work = monitor_work_area(hwnd);
                // SAFETY: WM_GETMINMAXINFO carries a MINMAXINFO.
                let info = unsafe { &mut *(lparam as *mut MINMAXINFO) };
                // Clamped to the screen: at high scaling the minimum can exceed a small display.
                info.ptMinTrackSize = POINT { x: metrics.px(MIN_WIDTH).min(work.right - work.left), y: metrics.px(MIN_HEIGHT).min(work.bottom - work.top) };
                if dev::dpi_override().is_some() {
                    // Checking another scale may need a window larger than this screen.
                    info.ptMaxTrackSize = POINT { x: 8192, y: 8192 };
                }
                Some(0)
            }
            WM_DPICHANGED => {
                // SAFETY: WM_DPICHANGED carries the suggested window rectangle.
                let suggested = unsafe { *(lparam as *const RECT) };
                self.on_dpi_changed(hiword(wparam), &suggested);
                Some(0)
            }
            WM_COMMAND => {
                self.on_command(loword(wparam) as i32, hiword(wparam));
                Some(0)
            }
            // A button set up later (pages are built on first use) resets the focus cues from
            // the system's last input, which may be a key pressed in another window or the
            // Ctrl+Shift+Esc that started the app. Cues only show once keys are used here.
            WM_CHANGEUISTATE if loword(wparam) != UIS_SET && !self.keyboard_used.get() => Some(0),
            WM_DRAWITEM => crate::pages::common_message(hwnd, msg, wparam, lparam),
            WM_CTLCOLOREDIT => Some(control_colors(wparam as HDC, true)),
            WM_ACTIVATE => {
                if loword(wparam) == WA_INACTIVE {
                    self.last_focus.set(unsafe { GetFocus() });
                } else {
                    let saved = self.last_focus.get();
                    let target = if !saved.is_null() && unsafe { IsWindowVisible(saved) } != 0 { saved } else { self.current_page().map_or(std::ptr::null_mut(), |page| page.focus_target()) };
                    if !target.is_null() {
                        unsafe { SetFocus(target) };
                        return Some(0);
                    }
                }
                None
            }
            WM_TIMER => {
                match wparam {
                    TIMER_TICK => self.tick(false),
                    TIMER_UPDATE_CHECK => {
                        unsafe { KillTimer(hwnd, TIMER_UPDATE_CHECK) };
                        let updates = app().updates.clone();
                        if updates.last_result().is_none() && !updates.is_checking() {
                            crate::app::run_task(
                                move || {
                                    updates.check();
                                },
                                |()| {},
                            );
                        }
                    }
                    _ => {}
                }
                Some(0)
            }
            WM_APP_SAMPLED => {
                crate::dev::time("on_sampled", || self.on_sampled());
                crate::dev::report_if_due();
                Some(0)
            }
            WM_APP_SENSORS => {
                if let Some(page) = self.current_page() {
                    page.changed(Change::Sensors);
                }
                Some(0)
            }
            WM_APP_UPDATES => {
                self.update_marker();
                if let Some(page) = self.current_page() {
                    page.changed(Change::Updates);
                }
                Some(0)
            }
            WM_APP_TASK => {
                drain_tasks();
                Some(0)
            }
            WM_APP_TRAY => {
                match (lparam & 0xFFFF) as u32 {
                    WM_LBUTTONDBLCLK => self.restore(),
                    WM_RBUTTONUP | WM_CONTEXTMENU => self.tray_menu(),
                    _ => {}
                }
                Some(0)
            }
            WM_SETTINGCHANGE => {
                // SAFETY: when set, lParam names the changed setting area.
                let area = if lparam == 0 { String::new() } else { unsafe { from_wide_ptr(lparam as *const u16) } };
                if area == "ImmersiveColorSet" && app().settings.borrow().theme.eq_ignore_ascii_case("System") {
                    self.apply_theme();
                }
                None
            }
            WM_SYSCOLORCHANGE => {
                self.apply_theme();
                None
            }
            WM_CLOSE => {
                if self.exiting.replace(true) {
                    return Some(0);
                }
                if let Some(page) = self.current_page() {
                    page.deactivate();
                }
                self.save_window_state();
                unsafe { DestroyWindow(hwnd) };
                Some(0)
            }
            WM_DESTROY => {
                if self.tray_shown.get() {
                    tray::remove(hwnd);
                }
                unsafe { PostQuitMessage(0) };
                Some(0)
            }
            _ => None,
        }
    }
}

/// The work area of the monitor a window is on.
fn monitor_work_area(hwnd: HWND) -> RECT {
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) };
    info.rcWork
}

/// The window's first position: where it was last time, if that is still on a monitor.
fn initial_bounds() -> RECT {
    let settings = app().settings.borrow();
    let (width, height) = (settings.window_width, settings.window_height);
    let saved = settings.window_left != UNSET_POSITION || settings.window_top != UNSET_POSITION;
    let bounds = rect(settings.window_left, settings.window_top, settings.window_left + width, settings.window_top + height);
    if saved && title_bar_on_screen(&bounds) {
        return bounds;
    }
    rect(CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT.saturating_add(width), CW_USEDEFAULT.saturating_add(height))
}

// A monitor can be unplugged between runs; only reuse a position whose title bar can still
// be reached.
fn title_bar_on_screen(bounds: &RECT) -> bool {
    unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        unsafe {
            let (title_bar, found) = &mut *(data as *mut (RECT, bool));
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 && win::intersects(&info.rcWork, title_bar) {
                *found = true;
                return 0;
            }
        }
        1
    }

    let title_bar = rect(bounds.left + 40, bounds.top, bounds.left + 40 + (bounds.right - bounds.left - 80).max(1), bounds.top + 30);
    let mut state = (title_bar, false);
    unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(visit), &mut state as *mut (RECT, bool) as LPARAM) };
    state.1
}

/// The sample request sent before the window exists, so the first snapshot is taken while
/// the window is being built.
pub fn first_request(kind: PageKind) -> SampleRequest {
    let procs = match kind {
        PageKind::Processes | PageKind::Details => Some(SampleOptions { resolve: false, details: false }),
        PageKind::Users => Some(SampleOptions::default()),
        _ => None,
    };
    SampleRequest {
        perf: true,
        procs,
        sessions: kind == PageKind::Users,
        resolve_after: matches!(kind, PageKind::Processes | PageKind::Details).then_some(kind == PageKind::Details),
        ..SampleRequest::default()
    }
}
