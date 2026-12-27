//! What is on the window must be what painting it anew gives. When Windows moves a wrong picture
//! along with a control, nothing knows that it needs painting, and it stays: scrolling up in
//! Settings smeared the check boxes like that in 0.2.0.7. This drives the real app on a desktop
//! of its own, which is never shown, and compares the two after each step.

use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GENERIC_ALL, HWND, POINT, RECT, WAIT_OBJECT_0};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLACKNESS, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC,
    GetDIBits, GetUpdateRect, PatBlt, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::StationsAndDesktops::{CreateDesktopW, SetThreadDesktop};
use windows_sys::Win32::System::Threading::{CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION, STARTUPINFOW, WaitForSingleObject};
use windows_sys::Win32::UI::Controls::{LVM_GETCOUNTPERPAGE, LVM_GETITEMCOUNT, LVM_GETNEXTITEM, LVM_GETSELECTEDCOUNT, LVM_GETTOPINDEX, LVNI_SELECTED};
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CB_GETCURSEL, FindWindowExW, GW_CHILD, GW_HWNDNEXT, GetClassNameW, GetClientRect, GetDlgCtrlID, GetScrollPos, GetWindow, GetWindowRect, IsWindowVisible, PostMessageW,
    SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_TOP, SB_VERT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SendMessageW, SetWindowPos, WHEEL_DELTA, WM_CLOSE,
    WM_COMMAND, WM_GETTEXT, WM_KEYDOWN, WM_MOUSEWHEEL, WM_NULL, WM_SETTEXT, WM_VSCROLL,
};

use ftm_core::settings::{Program, Settings, UpdateSpeed, data_dir};
use ftm_core::win::window::main_window;
use ftm_core::win::{Handle, from_wide, to_wide};

const PAGES: [&str; 7] = ["Processes", "Performance", "Startup apps", "Users", "Details", "Services", "Settings"];

#[test]
fn nothing_on_the_window_is_stale() {
    // Check every RGB channel, including the last pixel. GDI leaves the high byte undefined.
    let blank = [0; 6];
    assert_eq!(pixel_difference(3, &blank, &[0xff00_0000; 6]), None);
    assert_eq!(pixel_difference(3, &blank, &[0, 1, 0, 0x100, 0, 0x10000]).as_deref(), Some("3 wrong pixels between (0, 0) and (2, 1)"));
    let name = format!("paintingtest{}", std::process::id());
    unsafe {
        // SAFETY: this is the only test in its process, and no other thread is running yet.
        std::env::set_var("FASTTASKMGR_DEV", &name);
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let desktop = CreateDesktopW(to_wide(&name).as_ptr(), null(), null(), 0, GENERIC_ALL, null());
        assert_ne!(SetThreadDesktop(desktop), 0, "a desktop of its own: {}", std::io::Error::last_os_error());
    }

    let _folder = Folder;

    // Every window that opens or closes, seen or not, holds up the whole screen for a moment. So
    // a PC that somebody is using gets one, with the page that moves its controls. GitHub, which
    // sets CI, checks every page at two scales, and no release gets past that.
    let all = std::env::var_os("CI").is_some();
    // (display scale, width, height)
    let scales = [(96, 1000, 700), (144, 1500, 1000)];
    for &(dpi, width, height) in &scales[..if all { 2 } else { 1 }] {
        // SAFETY: as above; the app takes a copy when it starts.
        unsafe { std::env::set_var("FASTTASKMGR_DEV_DPI", dpi.to_string()) };
        let app = App::start(&name, width, height);
        // The window "Switch to" would bring forward: this one, not one of the hidden ones it has too.
        assert_eq!(main_window(app.pid), Some(app.window));
        app.sees_what_is_wrong();
        app.is_right(|| scroll_settings(&app, width, height));
        for name in PAGES.into_iter().filter(|_| all) {
            app.open(name);
            app.is_right(|| resize(&app, name, width, height));
            if matches!(name, "Processes" | "Details") {
                app.is_right(|| app.search());
            }
        }
        app.close();
    }
}

/// The app's settings folder, which goes with the test.
struct Folder;

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(data_dir());
    }
}

/// Scrolls the longest page in every way there is.
fn scroll_settings(app: &App, width: i32, height: i32) -> Vec<String> {
    let mut wrong = Vec::new();
    app.resize(width, height);
    let page = app.page();
    app.scroll(page, SB_TOP);
    let at_top = app.places(page);

    let mut furthest = 0;
    let mut look = |step: String| {
        if let Some(difference) = app.stale() {
            wrong.push(format!("{step}: {difference}"));
        }
        // Controls move along, also those out of sight.
        let offset = app.offset(page);
        furthest = furthest.max(offset);
        for ((hwnd, x, y), now) in at_top.iter().zip(app.places(page)) {
            if now != (*hwnd, *x, y - offset) {
                wrong.push(format!("{step}: scrolled by {offset}, but control {} is at {}, {} instead of {x}, {}", id(*hwnd), now.1, now.2, y - offset));
            }
        }
    };
    for notches in [3, -1, -1, 4, -2, 1, -3, 20, -1, -2, -20] {
        app.wheel(page, notches);
        look(format!("wheel {notches}"));
    }
    for (command, name) in [(SB_BOTTOM, "end"), (SB_PAGEUP, "page up"), (SB_PAGEDOWN, "page down"), (SB_LINEUP, "line up"), (SB_LINEUP, "line up"), (SB_LINEDOWN, "line down")] {
        app.scroll(page, command);
        look(format!("scroll bar: {name}"));
    }
    // A taller window shows more of the end, so everything moves down; also by less than a row.
    app.scroll(page, SB_BOTTOM);
    for taller in [7, 60, 100, -40, 0] {
        app.resize(width, height + taller);
        look(format!("scrolled to the end, {taller} taller"));
    }
    assert!(furthest > 100, "nothing to scroll");

    // The wheel scrolls past the drop-down lists; it does not change them.
    for list in children(page).into_iter().filter(|hwnd| class(*hwnd) == "ComboBox" && visible(*hwnd)) {
        app.scroll(page, SB_TOP);
        let chosen = send(list, CB_GETCURSEL, 0, 0);
        app.wheel(list, 1);
        if app.offset(page) == 0 || send(list, CB_GETCURSEL, 0, 0) != chosen {
            wrong.push(format!("the wheel does not scroll past list {}", id(list)));
        }
    }
    wrong
}

fn resize(app: &App, page: &str, width: i32, height: i32) -> Vec<String> {
    let mut wrong = Vec::new();
    for (wider, taller) in [(40, 30), (33, 23), (200, 150), (0, 0)] {
        app.resize(width + wider, height + taller);
        if let Some(difference) = app.stale() {
            wrong.push(format!("{page}, {wider} wider and {taller} taller: {difference}"));
        }
    }
    wrong
}

struct App {
    pid: u32,
    process: Handle,
    /// Ends the app with the test, however that ends: nobody could see that it is still there.
    _job: Handle,
    window: HWND,
}

impl App {
    fn start(desktop: &str, width: i32, height: i32) -> App {
        let mut settings = Settings { last_page: Some("Settings".into()), update_speed: UpdateSpeed::Paused, theme: "Light".into(), ..Settings::default() };
        (settings.window_width, settings.window_height) = (width, height);
        // A long list, where background cores are offered. They stay off.
        settings.background_cores.programs = (0..20).map(|index| Program { folder: format!(r"C:\{desktop}\{index}"), exe: "some-program.exe".into() }).collect();
        settings.save().expect("settings");

        let mut desktop = to_wide(desktop);
        let (pid, process, job) = unsafe {
            let job = Handle::new(CreateJobObjectW(null(), null()));
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            assert_ne!(SetInformationJobObject(job.raw(), JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32), 0);
            let startup = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: desktop.as_mut_ptr(), ..zeroed() };
            let mut started: PROCESS_INFORMATION = zeroed();
            let exe = to_wide(env!("CARGO_BIN_EXE_FastTaskMgrRust"));
            assert_ne!(CreateProcessW(exe.as_ptr(), null_mut(), null(), null(), 0, 0, null(), null(), &startup, &mut started), 0, "{}", std::io::Error::last_os_error());
            drop(Handle::new(started.hThread));
            assert_ne!(AssignProcessToJobObject(job.raw(), started.hProcess), 0);
            (started.dwProcessId, Handle::new(started.hProcess), job)
        };
        let window = wait_for("the window", || {
            let window = unsafe { FindWindowExW(null_mut(), null_mut(), to_wide("FastTaskMgr.Main").as_ptr(), null()) };
            (!window.is_null() && visible(window)).then_some(window)
        });
        App { pid, process, _job: job, window }
    }

    fn close(self) {
        unsafe {
            PostMessageW(self.window, WM_CLOSE, 0, 0);
            assert_eq!(WaitForSingleObject(self.process.raw(), 20_000), WAIT_OBJECT_0, "the app does not close");
            let mut code = 1;
            GetExitCodeProcess(self.process.raw(), &mut code);
            assert_eq!(code, 0);
        }
    }

    /// Runs `steps`, which says what was wrong. A page can also change by itself just while it is
    /// looked at, above all soon after it was opened. What is really wrong is wrong every time.
    fn is_right(&self, steps: impl Fn() -> Vec<String>) {
        for round in 1..=3 {
            let wrong = steps();
            if wrong.is_empty() {
                return;
            }
            assert!(round < 3, "{}", wrong.join("\n"));
            self.wait_until_quiet();
        }
    }

    /// Until nothing has changed for half a second; at most ten.
    fn wait_until_quiet(&self) {
        let (mut seen, mut since, start) = (self.read(), Instant::now(), Instant::now());
        while since.elapsed() < Duration::from_millis(500) && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(50));
            let now = self.read();
            if now != seen {
                (seen, since) = (now, Instant::now());
            }
        }
    }

    fn open(&self, page: &str) {
        let button = children(self.window).into_iter().find(|hwnd| text(*hwnd) == page).expect("page");
        send(self.window, WM_COMMAND, id(button) as usize, button as isize);
    }

    fn page(&self) -> HWND {
        children(self.window).into_iter().find(|hwnd| class(*hwnd) == "FastTaskMgr.Panel" && visible(*hwnd)).expect("page")
    }

    fn search(&self) -> Vec<String> {
        let field = children(self.window).into_iter().find(|hwnd| class(*hwnd) == "Edit" && visible(*hwnd)).expect("search box");
        let table = children(self.page()).into_iter().find(|hwnd| class(*hwnd) == "SysListView32").expect("list");
        let count = || send(table, LVM_GETITEMCOUNT, 0, 0);
        let selected = || send(table, LVM_GETSELECTEDCOUNT, 0, 0);
        let mut wrong = Vec::new();
        for (query, expected) in [("status:missing".to_string(), 0), (format!("PiD: {}", self.pid), 1)] {
            send(field, WM_SETTEXT, 0, to_wide(&query).as_ptr() as isize);
            wait_for(&query, || (count() == expected).then_some(()));
            if let Some(difference) = self.stale() {
                wrong.push(format!("{query}: {difference}"));
            }
        }
        assert_eq!(selected(), 0);
        unsafe { PostMessageW(field, WM_KEYDOWN, VK_RETURN as usize, 0) };
        wait_for("Enter to select the result", || (selected() == 1).then_some(()));
        unsafe { PostMessageW(table, WM_KEYDOWN, VK_ESCAPE as usize, 0) };
        wait_for("Esc to clear the search", || (count() > 1 && text(field).is_empty()).then_some(()));
        assert_eq!(selected(), 1, "clearing the search lost the process");
        let row = send(table, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
        let top = send(table, LVM_GETTOPINDEX, 0, 0);
        assert!((top..top + send(table, LVM_GETCOUNTPERPAGE, 0, 0)).contains(&row), "selected row {row} is out of sight from {top}");
        if let Some(difference) = self.stale() {
            wrong.push(format!("cleared: {difference}"));
        }
        wrong
    }

    fn resize(&self, width: i32, height: i32) {
        unsafe { SetWindowPos(self.window, null_mut(), 0, 0, width, height, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    /// Turns the wheel over `hwnd`, towards the user if `notches` is positive.
    fn wheel(&self, hwnd: HWND, notches: i32) {
        let turn = -notches.signum() * WHEEL_DELTA as i32;
        for _ in 0..notches.abs() {
            send(hwnd, WM_MOUSEWHEEL, (turn as u16 as usize) << 16, 0);
        }
    }

    fn scroll(&self, page: HWND, command: i32) {
        send(page, WM_VSCROLL, command as usize, 0);
    }

    fn offset(&self, page: HWND) -> i32 {
        unsafe { GetScrollPos(page, SB_VERT) }
    }

    /// The page's controls and where they are on it. Hidden ones are not kept in place.
    fn places(&self, page: HWND) -> Vec<(HWND, i32, i32)> {
        let place = |hwnd: HWND| unsafe {
            let mut bounds: RECT = zeroed();
            GetWindowRect(hwnd, &mut bounds);
            let mut place = POINT { x: bounds.left, y: bounds.top };
            ScreenToClient(page, &mut place);
            (hwnd, place.x, place.y)
        };
        children(page).into_iter().filter(|hwnd| visible(*hwnd)).map(place).collect()
    }

    /// What is on the window (its width, and the pixels), as soon as nothing waits to be painted.
    fn read(&self) -> (i32, Vec<u32>) {
        // A part counts as painted once its painting begins. An answer means that it has ended.
        wait_for("the painting", || (painted(self.window) && send(self.window, WM_NULL, 0, 0) == 0 && painted(self.window)).then_some(()));
        unsafe {
            let mut client: RECT = zeroed();
            GetClientRect(self.window, &mut client);
            let (width, height) = (client.right, client.bottom);
            let mut pixels = vec![0u32; (width * height) as usize];
            let window = GetDC(self.window);
            let memory = CreateCompatibleDC(window);
            let bitmap = CreateCompatibleBitmap(window, width, height);
            let previous = SelectObject(memory, bitmap);
            assert_ne!(BitBlt(memory, 0, 0, width, height, window, 0, 0, SRCCOPY), 0, "copy the window");
            SelectObject(memory, previous);
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..zeroed() };
            assert_eq!(GetDIBits(memory, bitmap, 0, height as u32, pixels.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS), height);
            DeleteObject(bitmap);
            DeleteDC(memory);
            ReleaseDC(self.window, window);
            (width, pixels)
        }
    }

    /// Paints everything anew. Says what was on the window before, if that was something else.
    fn stale(&self) -> Option<String> {
        let (width, seen) = self.read();
        unsafe { RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW) };
        let (new_width, right) = self.read();
        assert_eq!((width, seen.len()), (new_width, right.len()), "the repaint changed the size of the window");
        pixel_difference(width as usize, &seen, &right)
    }

    /// All the checks would pass if they could not see the window, so one has to fail first.
    fn sees_what_is_wrong(&self) {
        let page = self.page();
        let noticed = (0..3).any(|_| {
            self.wait_until_quiet(); // or the page paints over it by itself
            unsafe {
                let dc = GetDC(page);
                PatBlt(dc, 20, 20, 50, 20, BLACKNESS);
                ReleaseDC(page, dc);
                GdiFlush();
            }
            self.stale().is_some()
        });
        assert!(noticed, "a black patch on the page goes unnoticed");
    }
}

/// Compare whole scanlines first. Find the bounds and count in the same pass, even on a
/// busy page where a few live figures often change between the two pictures.
fn pixel_difference(width: usize, seen: &[u32], right: &[u32]) -> Option<String> {
    if seen == right {
        return None;
    }
    let (mut count, mut left, mut top, mut last, mut bottom) = (0, width, usize::MAX, 0, 0);
    for (y, (a, b)) in seen.chunks(width).zip(right.chunks(width)).enumerate() {
        if a == b {
            continue;
        }
        for (x, (a, b)) in a.iter().zip(b).enumerate() {
            if (a ^ b) & 0x00ff_ffff != 0 {
                count += 1;
                left = left.min(x);
                last = last.max(x);
                top = top.min(y);
                bottom = y;
            }
        }
    }
    (count != 0).then(|| format!("{count} wrong pixels between ({left}, {top}) and ({last}, {bottom})"))
}

fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "waited in vain for {what}");
        // Not more often: asking about windows holds up those of every other program.
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// True when neither the window nor anything on it has a part that waits to be painted.
fn painted(hwnd: HWND) -> bool {
    let waiting = unsafe { GetUpdateRect(hwnd, null_mut(), 0) } != 0;
    !waiting && children(hwnd).into_iter().filter(|hwnd| visible(*hwnd)).all(painted)
}

fn visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd) != 0 }
}

fn children(parent: HWND) -> Vec<HWND> {
    let window = |hwnd: HWND| (!hwnd.is_null()).then_some(hwnd);
    std::iter::successors(window(unsafe { GetWindow(parent, GW_CHILD) }), |hwnd| window(unsafe { GetWindow(*hwnd, GW_HWNDNEXT) })).collect()
}

fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    unsafe { SendMessageW(hwnd, message, wparam, lparam) }
}

fn id(hwnd: HWND) -> i32 {
    unsafe { GetDlgCtrlID(hwnd) }
}

fn class(hwnd: HWND) -> String {
    let mut buffer = [0u16; 64];
    let length = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    from_wide(&buffer[..length.max(0) as usize])
}

fn text(hwnd: HWND) -> String {
    let mut buffer = [0u16; 64];
    let length = send(hwnd, WM_GETTEXT, buffer.len(), buffer.as_mut_ptr() as isize);
    from_wide(&buffer[..length.max(0) as usize])
}
