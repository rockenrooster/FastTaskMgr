//! The main window: navigation on the left, the page title and search box on top, the
//! current page below. It also drives sampling: one timer, at most one request in flight for
//! each sampling thread, and process sampling only while a page that shows processes is on
//! screen.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow,
};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_sys::Win32::System::Power::{POWERBROADCAST_SETTING, RegisterPowerSettingNotification};
use windows_sys::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::Controls::{EM_SETCUEBANNER, EM_SETMARGINS, EM_SETSEL};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus, VK_ESCAPE, VK_F, VK_F5, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_WINDOW_HANDLE, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, PBT_POWERSETTINGCHANGE, WINEVENT_OUTOFCONTEXT, WM_POWERBROADCAST, CW_USEDEFAULT, DestroyWindow, ENDSESSION_CLOSEAPP, EC_LEFTMARGIN, EC_RIGHTMARGIN, EN_CHANGE, EN_KILLFOCUS, EN_SETFOCUS, ES_AUTOHSCROLL, GetForegroundWindow, GetWindowRect,
    HICON, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindowVisible, IsZoomed, KillTimer, MINMAXINFO, MSG, PostQuitMessage, RegisterWindowMessageW,
    SIZE_MAXIMIZED, SIZE_MINIMIZED, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWMINNOACTIVE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_CTLCOLOREDIT,
    WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ENDSESSION, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_SYSKEYDOWN, WM_LBUTTONDBLCLK, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SIZE,
    EVENT_SYSTEM_FOREGROUND, SC_CLOSE, WINEVENT_SKIPOWNPROCESS, WM_SYSCOMMAND, WM_WTSSESSION_CHANGE, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
    UIS_SET, UISF_HIDEACCEL, UISF_HIDEFOCUS, WM_CHANGEUISTATE, WM_SYSCOLORCHANGE, WM_TIMER, WM_WINDOWPOSCHANGED, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
};
use windows_sys::core::GUID;
use windows_sys::w;

use ftm_core::cores::program_of;
use ftm_core::perf::{Detail, PerfSample};
use ftm_core::proc::{ProcRow, SampleOptions};
use ftm_core::settings::{UNSET_POSITION, UpdateSpeed};
use ftm_core::update::{Version, is_check_due, unix_time};
use ftm_core::win::{from_wide_ptr, to_wide};

use crate::app::{WM_APP_CORES, WM_APP_SAMPLED, WM_APP_SENSORS, WM_APP_TASK, WM_APP_TRAY, WM_APP_UPDATES, app, drain_tasks};
use crate::cores::{self, State, menu_status};
use crate::instance;
use crate::pages::{Change, Needs, Page, PageKind, control_colors};
use crate::sampler::{SampleRequest, SampleResult};
use crate::{priority, tray};
use crate::ui::button::{self, ButtonKind};
use crate::ui::menu::Menu;
use crate::ui::paint::{paint_buffered, release_buffer, release_idle_buffer};
use crate::ui::theme::{self, ControlStyle, Metrics, Theme, style_control, style_frame};
use crate::ui::win::{self, WindowProc, client_size, create_control, hiword, invalidate, loword, move_window, rect, send, set_font};
use crate::{dev, pages};

const TIMER_TICK: usize = 1;
const TIMER_UPDATE_CHECK: usize = 2;
const TIMER_SETTLE: usize = 3;
const ID_NAV_BASE: i32 = 1000;
const ID_SEARCH: i32 = 900;
const MENU_RESTORE: u32 = 1;
const MENU_EXIT: u32 = 2;
const MENU_PAUSE: u32 = 3;
const MENU_STATUS: u32 = 4;

/// Whether this session's display is off, on or dimmed (0, 1, 2).
const GUID_SESSION_DISPLAY_STATUS: GUID = GUID::from_u128(0x2b84c20e_ad23_4ddf_93db_05ffbd7efca5);

/// The longest a page switch waits for fresh rows, and when the title says they are not coming.
const SAMPLE_WAIT: Duration = Duration::from_millis(300);
const PERF_WAIT: Duration = Duration::from_millis(100);
const STALL: Duration = Duration::from_secs(3);
/// Between the first rows after a break and the ones that have real rates (the sampler wants a
/// quarter of a second between measurements).
const SETTLE_MS: u32 = 300;
const DISKS_PENDING_MS: u32 = 1000;
/// How often to see whether the daily look for updates is due. The app can run for weeks, and there
/// is often no network yet when it starts with Windows.
const UPDATE_CHECK_MS: u32 = 3600 * 1000;
/// The oldest that figures in the notification area icon's tooltip may be.
const TIP_AGE: Duration = Duration::from_secs(1);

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
    display_off: Cell<bool>,
    /// Restored-state bounds in screen coordinates, for saving.
    normal_bounds: Cell<RECT>,
    /// Whether the window was maximized before it was minimized.
    restore_maximized: Cell<bool>,
    /// When the process request in flight was sent.
    in_flight: Cell<Option<Instant>>,
    /// The same for the performance thread.
    perf_in_flight: Cell<Option<Instant>>,
    pending: Cell<bool>,
    /// The process thread keeps a snapshot buffer (a megabyte or more) for the next request.
    buffer_held: Cell<bool>,
    /// The page's figures have not arrived for a while; the title says so.
    stalled: Cell<bool>,
    paths_warm: Cell<bool>,
    details_warm: Cell<bool>,
    /// The sampler has been asked to fill in the Details facts.
    details_requested: Cell<bool>,
    /// A page is about to be shown, which brings it up to date: no need to tell it of results.
    opening: Cell<bool>,
    rows_time: Cell<Option<Instant>>,
    spare_rows: RefCell<Vec<ProcRow>>,
    /// Processes this app has changed since the last request.
    changed_processes: RefCell<Vec<u32>>,
    last_focus: Cell<HWND>,
    /// A key went to the window; focus cues may show from then on.
    keyboard_used: Cell<bool>,
    small_icon: HICON,
    taskbar_created: u32,
    tray_shown: Cell<bool>,
    tip_updated: Cell<Option<Instant>>,
    /// Started with Windows, and the window has not been asked for yet.
    waits_in_tray: Cell<bool>,
    /// Running at background priority, because the window is hidden.
    background: Cell<bool>,
    /// Tells which window comes to the front, while programs are limited.
    front_hook: Cell<HWINEVENTHOOK>,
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
            display_off: Cell::new(false),
            normal_bounds: Cell::new(rect(0, 0, 0, 0)),
            restore_maximized: Cell::new(false),
            in_flight: Cell::new(None),
            perf_in_flight: Cell::new(None),
            pending: Cell::new(false),
            buffer_held: Cell::new(false),
            stalled: Cell::new(false),
            paths_warm: Cell::new(false),
            details_warm: Cell::new(false),
            details_requested: Cell::new(false),
            opening: Cell::new(false),
            rows_time: Cell::new(None),
            spare_rows: RefCell::new(Vec::new()),
            changed_processes: RefCell::new(Vec::new()),
            last_focus: Cell::new(std::ptr::null_mut()),
            keyboard_used: Cell::new(false),
            small_icon,
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            tray_shown: Cell::new(false),
            tip_updated: Cell::new(None),
            waits_in_tray: Cell::new(false),
            background: Cell::new(false),
            front_hook: Cell::new(std::ptr::null_mut()),
            exiting: Cell::new(false),
        });

        let bounds = initial_bounds();
        let class = to_wide(instance::MAIN_CLASS);
        let hwnd = win::create(class.as_ptr(), &instance::window_title(), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, bounds, std::ptr::null_mut(), window.clone());
        window.hwnd.set(hwnd);
        instance::allow_activation(hwnd);
        // Explorer runs unelevated: an elevated copy would never hear that it restarted.
        instance::allow_message(hwnd, window.taskbar_created);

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

    /// Opens the window for the first time.
    pub fn start(&self, kind: PageKind) {
        self.open(kind);
        self.begin_watching();
    }

    /// Started with Windows: only the notification area icon, until the window is asked for.
    pub fn start_in_tray(&self) {
        self.waits_in_tray.set(true);
        self.apply_settings_to_window(); // shows the icon
        self.begin_watching();
        self.update_suspended();
        self.run_in_background(true);
    }

    /// Builds the start page, puts its first data in, and shows the window.
    fn open(&self, kind: PageKind) {
        self.expect_first_samples(kind);
        self.layout();
        self.show_page(kind);
        let maximized = app().settings.borrow().window_maximized;
        unsafe {
            ShowWindow(self.hwnd(), if maximized { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL });
            // Paint everything now rather than from the message loop, so the first frame is complete.
            RedrawWindow(self.hwnd(), std::ptr::null(), std::ptr::null_mut(), RDW_UPDATENOW | RDW_ALLCHILDREN);
        }
        dev::first_frame();
    }

    fn begin_watching(&self) {
        self.watch_visibility();
        self.update_timer();
        self.update_marker();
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
        let starting = self.current.get().is_none(); // its first sample was already waited for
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
        let hint = match kind {
            PageKind::Processes | PageKind::Details | PageKind::Services => "Search (Ctrl+F)   Try pid:1234 or status:running",
            PageKind::Startup => "Search (Ctrl+F)   Try status:disabled",
            PageKind::Users => "Search (Ctrl+F)   Try status:active",
            _ => "",
        };
        send(self.search.get(), EM_SETCUEBANNER, 1, to_wide(hint).as_ptr() as isize);
        win::set_text(self.search.get(), "");
        self.update_stalled();
        invalidate(self.hwnd());

        // Rows older than a tick would show processes that have exited, so get fresh ones
        // first; a page that shows process details also starts filling those in.
        self.opening.set(true);
        let needs = page.needs();
        let details_missing = needs.procs.is_some_and(|options| options.details) && !self.details_requested.get();
        if starting {
            // Requested at startup and measured while the page was being built.
            self.take_first_sample(kind);
        } else if needs.procs.is_some() && (!self.rows_fresh() || details_missing || needs.sessions) {
            if waited_longer_than(&self.in_flight, SAMPLE_WAIT) {
                self.tick(true); // already late: waiting again would only freeze the window
            } else {
                self.sample_blocking();
            }
        }
        if kind == PageKind::Performance && !starting && !waited_longer_than(&self.perf_in_flight, PERF_WAIT) {
            self.perf_blocking();
        }
        self.opening.set(false);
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

    pub fn go_to_details(&self, target: pages::details::ProcessTarget) {
        self.show_page(PageKind::Details);
        if let Some(page) = self.current_page() {
            page.focus_process(target);
        }
    }

    /// Samples now, and reads again what is otherwise only looked at every few seconds about these
    /// processes, because this app has just changed it.
    pub fn refresh_processes(&self, pids: impl IntoIterator<Item = u32>) {
        self.changed_processes.borrow_mut().extend(pids);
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
        // One request at a time for each thread.
        let shown = self.current.get() == Some(PageKind::Performance) && !self.suspended.get();
        self.request_perf(if shown { Detail::Full } else { Detail::History });
        self.update_stalled();
        if self.in_flight.get().is_some() {
            self.pending.set(self.pending.get() || forced);
            return;
        }

        let needs = if self.suspended.get() { Needs::default() } else { self.current_page().map(|page| page.needs()).unwrap_or_default() };
        if needs == Needs::default() {
            if self.buffer_held.replace(false) {
                app().sampler.send(SampleRequest::default()); // gives it back; not answered
            }
            return;
        }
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
            perf: None,
            procs,
            sessions: needs.sessions,
            resolve_after,
            rows: std::mem::take(&mut *self.spare_rows.borrow_mut()),
            invalidate: std::mem::take(&mut *self.changed_processes.borrow_mut()),
        };
        if resolve_after == Some(true) {
            self.details_requested.set(true);
        }
        if app().sampler.send(request) {
            self.in_flight.set(Some(Instant::now()));
            self.buffer_held.set(true);
        }
    }

    fn request_perf(&self, detail: Detail) {
        if self.perf_in_flight.get().is_none() && app().perf_sampler.send(SampleRequest { perf: Some(detail), ..SampleRequest::default() }) {
            self.perf_in_flight.set(Some(Instant::now()));
        }
    }

    /// Gets a full performance sample before the Performance page is shown: those taken for
    /// other pages repeat the figures only this page has. A sample takes a millisecond or two.
    fn perf_blocking(&self) {
        let deadline = Instant::now() + PERF_WAIT;
        let wait = |window: &MainWindow| {
            while window.perf_in_flight.get().is_some() {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return;
                };
                match app().perf_sampler.receive_timeout(remaining) {
                    Some(result) => window.handle_result(result),
                    None => return,
                }
            }
        };
        wait(self);
        self.request_perf(Detail::Full);
        wait(self);
    }

    /// Says in the title when the thread behind the current page has stopped answering.
    fn update_stalled(&self) {
        let source = match self.current_page() {
            Some(page) if page.needs().procs.is_some() => Some(&self.in_flight),
            Some(page) if page.kind() == PageKind::Performance => Some(&self.perf_in_flight),
            _ => None,
        };
        let stalled = source.is_some_and(|since| waited_longer_than(since, STALL));
        if self.stalled.replace(stalled) != stalled {
            invalidate(self.hwnd());
        }
    }

    /// Waits (briefly) for a sample with the current page's data, without the message loop.
    fn sample_blocking(&self) {
        let deadline = Instant::now() + SAMPLE_WAIT;
        let wait = |window: &MainWindow| {
            while window.in_flight.get().is_some() {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return;
                };
                match app().sampler.receive_timeout(remaining) {
                    Some(result) => window.handle_result(result),
                    None => return,
                }
            }
        };
        wait(self);
        self.tick(true);
        wait(self);
    }

    /// Notes which samples were requested before the window existed.
    fn expect_first_samples(&self, kind: PageKind) {
        self.perf_in_flight.set(Some(Instant::now()));
        if first_request(kind).is_some() {
            self.in_flight.set(Some(Instant::now()));
            self.buffer_held.set(true);
            self.details_requested.set(kind == PageKind::Details);
        }
    }

    /// Takes the sample the first frame shows, waiting (briefly) if it is not ready yet. Pages
    /// that show none of it do not wait.
    fn take_first_sample(&self, kind: PageKind) {
        let source = match kind {
            PageKind::Performance => &app().perf_sampler,
            _ if self.in_flight.get().is_some() => &app().sampler,
            _ => return,
        };
        if let Some(result) = source.receive_timeout(Duration::from_millis(250)) {
            self.handle_result(result);
        }
    }

    fn on_sampled(&self) {
        while let Some(result) = app().perf_sampler.try_receive().or_else(|| app().sampler.try_receive()) {
            self.handle_result(result);
        }
    }

    fn handle_result(&self, result: SampleResult) {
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

        if let Some(perf) = result.perf {
            self.perf_in_flight.set(None);
            self.update_stalled();
            if !perf.repeated {
                app.history.borrow_mut().record(&perf);
            }
            if perf.disks_pending && !self.suspended.get() {
                // Their layout is still being read (a drive is waking up, say), and with updates
                // paused nothing else would ask again.
                unsafe { SetTimer(self.hwnd(), TIMER_SETTLE, DISKS_PENDING_MS, None) };
            }
            *app.perf.borrow_mut() = Some(Rc::new(perf));
            if let Some(page) = self.current_page().filter(|_| !self.opening.get()) {
                page.changed(Change::Perf);
            }
            return;
        }

        self.in_flight.set(None);
        self.update_stalled();
        if let Some(sessions) = result.sessions {
            *app.sessions.borrow_mut() = Rc::new(sessions);
        }
        let mut old_rows = None;
        if let Some(mut rows) = result.rows {
            add_gpu_use(&mut rows, app.perf.borrow().as_deref());
            if !self.rows_fresh() {
                // The first rows ever have no rates, and the first after a break (another page, a
                // hidden window) have averages over all of it: measure again shortly.
                unsafe { SetTimer(self.hwnd(), TIMER_SETTLE, SETTLE_MS, None) };
            }
            old_rows = Some(app.rows.replace(Rc::new(rows)));
            self.rows_time.set(Some(Instant::now()));
        }

        if old_rows.is_some() {
            if let Some(page) = self.current_page().filter(|_| !self.opening.get()) {
                page.changed(Change::Processes);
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
        let (on_top, hide, background_cores) = {
            let settings = app().settings.borrow();
            (settings.always_on_top, settings.hide_when_minimized, settings.background_cores.clone())
        };
        unsafe {
            SetWindowPos(self.hwnd(), if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST }, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        let cores = &app().cores;
        cores.apply(self.hwnd(), &background_cores);
        self.watch_use(cores.is_on());
        self.set_tray(hide || cores.is_on() || self.waits_in_tray.get());
    }

    fn set_tray(&self, shown: bool) {
        if self.tray_shown.replace(shown) == shown {
            return;
        }
        if shown {
            self.show_tray();
        } else {
            tray::remove(self.hwnd());
        }
    }

    /// Shows the icon, or brings its tooltip up to date. False when there is no notification area.
    fn show_tray(&self) -> bool {
        let app = app();
        // While updates are paused, the figures would be from whenever that was.
        let live = app.settings.borrow().update_speed != UpdateSpeed::Paused;
        let figures = app.perf.borrow().as_ref().filter(|_| live).map(|perf| (perf.cpu_percent, perf.memory_percent()));
        self.tip_updated.set(Some(Instant::now()));
        tray::show(self.hwnd(), self.small_icon, &tray::tip(&instance::window_title(), figures, cores::tooltip(app.cores.status().state)))
    }

    /// Follows what the background cores depend on: whether the session is locked, and whose
    /// window is in front.
    fn watch_use(&self, watch: bool) {
        unsafe extern "system" fn came_to_front(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
            if let Some(pid) = program_of(hwnd) {
                app().cores.in_front(pid);
            }
        }

        let hook = self.front_hook.get();
        if watch != hook.is_null() {
            return; // nothing changes
        }
        unsafe {
            if watch {
                self.front_hook.set(SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, std::ptr::null_mut(), Some(came_to_front), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS));
                WTSRegisterSessionNotification(self.hwnd(), NOTIFY_FOR_THIS_SESSION);
                app().cores.display_off(self.display_off.get());
            } else {
                UnhookWinEvent(hook);
                self.front_hook.set(std::ptr::null_mut());
                WTSUnRegisterSessionNotification(self.hwnd());
            }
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
        self.current_page().is_some_and(|page| page.list().is_some())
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
        let name = self.current.get().map_or("", PageKind::name);
        let title = if self.stalled.get() { &format!("{name} (not updating)") } else { name };
        let page = self.current_page();
        let list = page.as_ref().and_then(|page| page.list());
        let results = list.and_then(|list| list.results());
        let uses_search = list.is_some();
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
            let flags = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
            let title_bottom = metrics.px(if results.is_some() { 36 } else { HEADER_HEIGHT });
            surface.draw_text(&rect(title_left, 0, title_right, title_bottom), title, metrics.title, theme.fore, flags);
            if let Some((shown, total)) = results {
                let summary = if shown == 0 { "No matches".to_string() } else { format!("{shown} of {total} shown") };
                let bounds = rect(title_left, metrics.px(33), title_right, metrics.px(HEADER_HEIGHT - 5));
                surface.draw_text(&bounds, &summary, metrics.font, theme.dim, flags);
            }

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

    /// Reports when the window moves to or from a virtual desktop that is not on screen, and
    /// when the display turns off (which a locked session also ends in).
    fn watch_visibility(&self) {
        unsafe extern "system" fn cloak_changed(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
            let window = app().window();
            if hwnd == window.hwnd() {
                window.update_suspended();
            }
        }
        unsafe {
            SetWinEventHook(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, std::ptr::null_mut(), Some(cloak_changed), GetCurrentProcessId(), GetCurrentThreadId(), WINEVENT_OUTOFCONTEXT);
            RegisterPowerSettingNotification(self.hwnd(), &GUID_SESSION_DISPLAY_STATUS, DEVICE_NOTIFY_WINDOW_HANDLE);
        }
    }

    fn update_suspended(&self) {
        let hwnd = self.hwnd();
        let suspended = unsafe { IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 } || self.display_off.get() || is_cloaked(hwnd);
        if self.suspended.replace(suspended) == suspended {
            return;
        }
        if !suspended && self.current.get() == Some(PageKind::Performance) && !waited_longer_than(&self.perf_in_flight, PERF_WAIT) {
            self.perf_blocking(); // as when the page is opened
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

    /// Leaves only the notification area icon. False when there is none to come back from.
    fn hide_to_tray(&self) -> bool {
        if !self.show_tray() {
            return false;
        }
        self.tray_shown.set(true);
        unsafe { ShowWindow(self.hwnd(), SW_HIDE) };
        self.run_in_background(true);
        true
    }

    /// Gets out of the way of the window that has just got the focus, without taking it back.
    pub fn minimize(&self) {
        unsafe { ShowWindow(self.hwnd(), SW_SHOWMINNOACTIVE) };
    }

    fn run_in_background(&self, background: bool) {
        if self.background.replace(background) != background {
            priority::set_background(background);
        }
    }

    fn restore(&self) {
        let hwnd = self.hwnd();
        self.run_in_background(false);
        if self.waits_in_tray.replace(false) {
            request_first_samples(start_page());
            self.open(start_page());
            self.apply_settings_to_window(); // the icon may not be wanted from now on
        }
        self.bring_on_screen();
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, if self.restore_maximized.get() { SW_SHOWMAXIMIZED } else { SW_RESTORE });
            }
            SetForegroundWindow(hwnd);
        }
        self.update_suspended();
    }

    /// The monitor it was on can have gone while it was hidden, for weeks perhaps.
    fn bring_on_screen(&self) {
        let (hwnd, bounds) = (self.hwnd(), self.normal_bounds.get());
        if unsafe { IsIconic(hwnd) != 0 || IsZoomed(hwnd) != 0 } || bounds.right <= bounds.left || title_bar_on_screen(&bounds) {
            return;
        }
        let work = monitor_work_area(hwnd); // of the nearest monitor there is
        let (width, height) = ((bounds.right - bounds.left).min(work.right - work.left), (bounds.bottom - bounds.top).min(work.bottom - work.top));
        let (left, top) = (work.left + (work.right - work.left - width) / 2, work.top + (work.bottom - work.top - height) / 2);
        unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), left, top, width, height, SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    fn save_window_state(&self) {
        let hwnd = self.hwnd();
        let bounds = self.normal_bounds.get();
        let maximized = unsafe { IsZoomed(hwnd) != 0 || (IsIconic(hwnd) != 0 && self.restore_maximized.get()) };
        // Never opened, the window has no state to remember: what was saved still holds.
        if !self.waits_in_tray.get() {
            let mut settings = app().settings.borrow_mut();
            if bounds.right > bounds.left {
                settings.window_left = bounds.left;
                settings.window_top = bounds.top;
                settings.window_width = bounds.right - bounds.left;
                settings.window_height = bounds.bottom - bounds.top;
            }
            settings.window_maximized = maximized;
        }
        // Gone from the screen first: the save waits for the disk. The borrow above must have
        // ended, because hiding runs this window's handlers and they read the settings.
        unsafe { ShowWindow(hwnd, SW_HIDE) };
        app().settings.borrow().try_save();
    }

    fn tray_menu(&self) {
        let menu = Menu::new();
        let background_cores = &app().cores;
        let state = background_cores.status().state;
        if matches!(state, State::Limited | State::Away | State::Paused) {
            if let Some(text) = menu_status(state, background_cores.count()) {
                menu.item(MENU_STATUS, &text, false);
            }
            menu.item(MENU_PAUSE, if state == State::Paused { "Limit them again" } else { "Pause for 1 hour" }, true);
            menu.separator();
        }
        menu.item(MENU_RESTORE, "Restore", true).item(MENU_EXIT, "Exit", true);
        let (x, y) = win::cursor_screen();
        match menu.track(self.hwnd(), x, y) {
            MENU_PAUSE => background_cores.pause(state != State::Paused),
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
        if !matches!(key, VK_F | VK_ESCAPE | VK_RETURN) {
            return false;
        }
        let Some(page) = self.current_page() else { return false };
        let Some(list) = page.list() else { return false };
        let search = self.search.get();
        if key == VK_F && win::ctrl_down() {
            unsafe { SetFocus(search) };
            send(search, EM_SETSEL, 0, -1);
            return true;
        }
        if key == VK_ESCAPE && (msg.hwnd == search || (msg.hwnd == list.table().hwnd() && list.results().is_some())) {
            win::set_text(search, "");
            // The same process can be hundreds of rows away in the unfiltered list.
            if let Some(row) = list.table().first_selected() {
                list.table().reveal(row);
            }
            return true;
        }
        if key == VK_RETURN && msg.hwnd == search {
            if list.results().is_some_and(|(shown, _)| shown > 0) {
                list.table().select_row(0);
                unsafe { SetFocus(list.table().hwnd()) };
            }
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
                    if let Some(page) = self.current_page() && let Some(list) = page.list() {
                        list.set_filter(&text);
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
        let updates = &app().updates;
        // A finished check is remembered (and saved at exit); a failed one is repeated in an hour.
        if let Some((at, result)) = updates.last_check().filter(|(_, result)| result.latest_version.is_some()) {
            let mut settings = app().settings.borrow_mut();
            settings.last_update_check = at;
            settings.newer_version = result.is_update_available.then(|| result.latest_version_text.clone());
        }
        let available = app().settings.borrow().newer_version.as_deref().and_then(Version::parse).is_some_and(|newer| newer > updates.current_version());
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
            // Explorer (re)started: the notification area forgot the icon, or was not there yet.
            self.show_tray();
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
                        let hide = app().settings.borrow().hide_when_minimized;
                        if hide {
                            self.hide_to_tray();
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
                    TIMER_TICK => {
                        release_idle_buffer();
                        self.update_suspended(); // should an event about it have been missed
                        // Normally nothing is left to collect; a lost WM_APP_SAMPLED (a full
                        // message queue refuses posts) would otherwise stop updates for good.
                        self.on_sampled();
                        self.tick(false);
                    }
                    TIMER_SETTLE => {
                        unsafe { KillTimer(hwnd, TIMER_SETTLE) };
                        self.tick(true);
                    }
                    TIMER_UPDATE_CHECK => {
                        unsafe { SetTimer(hwnd, TIMER_UPDATE_CHECK, UPDATE_CHECK_MS, None) };
                        let updates = app().updates.clone();
                        // Once a day: the network and TLS libraries a check loads stay for good.
                        if is_check_due(app().settings.borrow().last_update_check, unix_time()) && !updates.is_checking() && !updates.is_downloading() {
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
            WM_APP_CORES => {
                if self.tray_shown.get() {
                    self.show_tray();
                }
                if let Some(page) = self.current_page() {
                    page.changed(Change::Cores);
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
                    // The pointer is on the icon. Only then are the figures in its tooltip looked at.
                    // (Or was, before the icon was taken away: that must not bring it back.)
                    WM_MOUSEMOVE if self.tray_shown.get() && self.tip_updated.get().is_none_or(|at| at.elapsed() >= TIP_AGE) => {
                        self.show_tray();
                    }
                    _ => {}
                }
                Some(0)
            }
            WM_POWERBROADCAST if wparam == PBT_POWERSETTINGCHANGE as usize && lparam != 0 => {
                // SAFETY: PBT_POWERSETTINGCHANGE carries a POWERBROADCAST_SETTING; this setting's data is a DWORD.
                let setting = unsafe { &*(lparam as *const POWERBROADCAST_SETTING) };
                if setting.PowerSetting.data1 == GUID_SESSION_DISPLAY_STATUS.data1 && setting.DataLength >= 4 {
                    self.display_off.set(setting.Data[0] == 0);
                    app().cores.display_off(self.display_off.get());
                    self.update_suspended();
                }
                Some(1)
            }
            WM_WTSSESSION_CHANGE => {
                // Also when another user's session is on the screen. Its end and unlocking come
                // with codes of their own, which all mean that somebody is back.
                app().cores.locked(matches!(wparam as u32, WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT));
                Some(0)
            }
            // The close button, Alt+F4 and the window's menu. While programs are limited the app has
            // to stay, so these only hide the window. WM_CLOSE itself still ends it: the
            // uninstaller and Exit use that.
            WM_SYSCOMMAND if wparam & 0xFFF0 == SC_CLOSE as usize && app().cores.is_on() => self.hide_to_tray().then_some(0),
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
                // A copy started from now on must wait for this one, not bring it forward.
                win::set_text(hwnd, "");
                if let Some(page) = self.current_page() {
                    page.deactivate();
                }
                self.save_window_state();
                unsafe { DestroyWindow(hwnd) };
                Some(0)
            }
            // Sign-out, shutdown, or an installer that needs the file: the process may end as soon as
            // this returns, so it is the last chance to save.
            WM_ENDSESSION => {
                if wparam != 0 && !self.exiting.get() {
                    self.save_window_state();
                    // An installer needs the file free now; at sign-out Windows ends the process.
                    if lparam & ENDSESSION_CLOSEAPP as isize != 0 {
                        self.exiting.set(true);
                        unsafe { DestroyWindow(hwnd) };
                    }
                }
                Some(0)
            }
            WM_DESTROY => {
                self.watch_use(false);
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

fn waited_longer_than(since: &Cell<Option<Instant>>, time: Duration) -> bool {
    since.get().is_some_and(|at| at.elapsed() > time)
}

/// Drawn by nobody although "visible": on another virtual desktop, for one.
fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as u32, (&mut cloaked as *mut u32).cast(), 4) };
    cloaked != 0
}

/// The process snapshot knows nothing of the GPU, but the performance sample of the same tick does.
fn add_gpu_use(rows: &mut [ProcRow], perf: Option<&PerfSample>) {
    if let Some(busy) = perf.and_then(|perf| perf.gpu_processes.as_ref()) {
        for row in rows {
            row.gpu_percent = Some(busy.iter().find(|(pid, _)| *pid == row.pid).map_or(0.0, |(_, percent)| *percent));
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

/// The page to open first.
pub fn start_page() -> PageKind {
    let settings = app().settings.borrow();
    page_to_open(settings.last_page.as_deref(), &settings.default_page)
}

/// The last page, if it is known, or else the one chosen in the settings.
pub fn page_to_open(last: Option<&str>, default: &str) -> PageKind {
    last.filter(|page| !page.trim().is_empty()).and_then(PageKind::from_name).or_else(|| PageKind::from_name(default)).unwrap_or(PageKind::Processes)
}

/// Asks for what the first frame shows, when the window is opened some time after the start.
fn request_first_samples(kind: PageKind) {
    if let Some(request) = first_request(kind) {
        app().sampler.send(request);
    }
    app().perf_sampler.send(SampleRequest { perf: Some(Detail::Full), ..SampleRequest::default() });
}

/// The sample request sent before the window exists, so the first snapshot is taken while
/// the window is being built.
pub fn first_request(kind: PageKind) -> Option<SampleRequest> {
    let procs = match kind {
        PageKind::Processes | PageKind::Details => Some(SampleOptions { resolve: false, details: false }),
        PageKind::Users => Some(SampleOptions::default()),
        _ => return None,
    };
    Some(SampleRequest {
        procs,
        sessions: kind == PageKind::Users,
        resolve_after: matches!(kind, PageKind::Processes | PageKind::Details).then_some(kind == PageKind::Details),
        ..SampleRequest::default()
    })
}
