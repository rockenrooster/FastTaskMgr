//! FastTaskMgr Rust: a fast, lightweight Task Manager for Windows. It installs and runs
//! beside the .NET FastTaskMgr, with its own settings and update channel.

#![windows_subsystem = "windows"]

mod app;
mod cores;
mod dev;
mod dialogs;
mod instance;
mod integration;
mod pages;
mod priority;
mod sampler;
mod tray;
mod ui;
mod window;

use std::ptr::null_mut;

use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW, SetDefaultDllDirectories};
use windows_sys::Win32::UI::Controls::{ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, HICON, IMAGE_ICON, IsDialogMessageW, LR_DEFAULTCOLOR, LoadImageW, MB_ICONERROR, MB_OK, MSG, MessageBoxW, SM_CXICON,
    SM_CXSMICON, TranslateMessage,
};
use windows_sys::core::PCWSTR;
use windows_sys::w;

use ftm_core::settings::Settings;
use ftm_core::{PRODUCT_NAME, errlog};
use ftm_core::perf::Detail;
use ftm_core::update::Version;
use ftm_core::win::{shell, to_wide};

use crate::app::{App, WM_APP_SAMPLED, WM_APP_SENSORS, WM_APP_UPDATES};
use crate::instance::{InstanceGuard, MAIN_CLASS};
use crate::sampler::{SampleRequest, Sampler};
use crate::ui::theme::{self, Metrics, Theme};
use crate::ui::win::{PANEL_CLASS, instance as module_instance, register_class};
use crate::window::MainWindow;

fn main() {
    // Every library this app uses is part of Windows. Never look for one beside the exe, which
    // may run elevated from a Downloads folder. (Libraries loaded before main are covered by
    // /DEPENDENTLOADFLAG, see build.rs.)
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg.eq_ignore_ascii_case("--self-check")) {
        std::process::exit(self_check());
    }
    if args.iter().any(|arg| arg.eq_ignore_ascii_case("--uninstall")) {
        std::process::exit(uninstall());
    }

    install_panic_hook();
    std::process::exit(run(&args));
}

/// Run by the uninstaller (elevated) before it deletes the program: if Task Manager shortcuts
/// open this copy, give them back to Windows, or they would point at a missing file.
fn uninstall() -> i32 {
    let exe_path = std::env::current_exe().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
    instance::close_running(&exe_path, std::time::Duration::from_secs(10));
    let starts_with_windows = integration::starts_with_windows(&exe_path);
    let removed = if starts_with_windows { integration::set_start_with_windows(&exe_path, false, false) } else { Ok(()) };
    match integration::set_task_manager_replacement(&exe_path, false).and(removed) {
        Ok(()) => 0,
        Err(error) => {
            errlog::write("Uninstall", &error.message);
            1
        }
    }
}

/// Exercises the data layer against this machine; the exit code says whether it is healthy.
fn self_check() -> i32 {
    // Report to the console the check was started from, if any.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    let checks = ftm_core::selfcheck::checks();
    for (name, passed) in &checks {
        println!("{} {name}", if *passed { "ok  " } else { "FAIL" });
    }
    if checks.iter().all(|(_, passed)| *passed) { 0 } else { 1 }
}

/// A panic is a bug: record it, tell the user once, and exit (the build aborts on panic).
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let message = info.to_string();
        errlog::write("Panic", &message);
        // Programs that are limited would stay so until they end.
        cores::release_before_crash();
        let text = format!("{PRODUCT_NAME} hit an unexpected error and has to close.\n\n{message}\n\nDetails: {}", errlog::file_path().display());
        // On a thread of its own: the box dispatches messages, and handlers run by the thread that
        // panicked would find state still borrowed, panic again and abort before anyone read it.
        let shown = std::thread::Builder::new().spawn(move || {
            unsafe { MessageBoxW(null_mut(), to_wide(&text).as_ptr(), to_wide(PRODUCT_NAME).as_ptr(), MB_OK | MB_ICONERROR) };
        });
        if let Ok(shown) = shown {
            let _ = shown.join();
        }
    }));
}

fn run(args: &[String]) -> i32 {
    // Started with Windows: nothing is shown but the notification area icon.
    let in_tray = args.iter().any(|arg| arg.eq_ignore_ascii_case(integration::TRAY_SWITCH));
    let Some(guard) = InstanceGuard::acquire(in_tray) else {
        return 0;
    };

    if !in_tray {
        warm_up();
    }

    let settings = Settings::load();
    // The slot stays taken while the question is on screen, so starting the app again does not ask
    // a second time. The elevated copy waits for this one to be gone. When elevation is declined,
    // carry on without.
    if settings.always_start_as_admin && !shell::is_administrator() && relaunch_elevated(args) {
        return 0;
    }

    // The first snapshot is taken on the sampler thread while the window is being built.
    let start_page = window::page_to_open(settings.last_page.as_deref(), &settings.default_page);
    let sampler = Sampler::start("processes");
    let perf_sampler = Sampler::start("performance");
    if !in_tray {
        if let Some(request) = window::first_request(start_page) {
            sampler.send(request);
        }
        perf_sampler.send(SampleRequest { perf: Some(Detail::Full), ..SampleRequest::default() });
    }

    let controls = INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES | ICC_TAB_CLASSES };
    unsafe { InitCommonControlsEx(&controls) };

    let dpi = dev::dpi_override().unwrap_or_else(|| unsafe { GetDpiForSystem() });
    let icon = load_icon(unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) });
    let small_icon = load_icon(unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) });
    register_class(PANEL_CLASS, null_mut());
    register_class(to_wide(MAIN_CLASS).as_ptr(), icon);

    theme::set_app_mode(&settings.theme);
    let theme = Theme::resolve(&settings.theme);
    let metrics = Metrics::create(dpi);
    let version = Version::parse(env!("FTM_VERSION")).unwrap_or_default();
    let exe_path = std::env::current_exe().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
    let app = App::new(version, exe_path, settings, theme, metrics, sampler, perf_sampler).install();

    let window = MainWindow::create(small_icon);
    let _ = app.window.set(window.clone());
    let main = window.hwnd() as usize;
    app.sampler.set_target(window.hwnd());
    app.perf_sampler.set_target(window.hwnd());
    // Samples that were ready before the window could not be announced.
    post(main, WM_APP_SAMPLED);
    app.sensors.set_update_callback(move || post(main, WM_APP_SENSORS));
    app.updates.set_status_callback(move || post(main, WM_APP_UPDATES));

    if in_tray {
        window.start_in_tray();
    } else {
        window.start(start_page);
    }
    integration::finish_start_with_windows();

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        if window.translate_key(&msg) {
            continue;
        }
        unsafe {
            if IsDialogMessageW(window.hwnd(), &msg) != 0 {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    app.cores.stop();
    drop(guard);
    app::finish_service_actions();
    0
}

/// Creating, focusing and painting the first window makes Windows load these libraries and set
/// up text layout, one after the other on the UI thread. Doing it once on a helper thread
/// overlaps it with the rest of the start. It is only a head start: whatever this Windows
/// version does not have or need changes nothing.
fn warm_up() {
    const LIBRARIES: [PCWSTR; 7] =
        [w!("msctf.dll"), w!("textshaping.dll"), w!("shlwapi.dll"), w!("shcore.dll"), w!("kernel.appcore.dll"), w!("oleaut32.dll"), w!("textinputframework.dll")];
    let _ = std::thread::Builder::new().name("warm-up".into()).spawn(|| {
        for library in LIBRARIES {
            unsafe { LoadLibraryExW(library, null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        }
        theme::warm_up_text();
    });
}

fn post(hwnd: usize, message: u32) {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd as _, message, 0, 0) };
}

fn load_icon(size: i32) -> HICON {
    // Resource 1 is the application icon (see build.rs).
    unsafe { LoadImageW(module_instance(), 1 as _, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) as HICON }
}

fn relaunch_elevated(args: &[String]) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let quoted: Vec<String> = args
        .iter()
        .map(|arg| if arg.contains(' ') || arg.contains('"') || arg.is_empty() { format!("\"{}\"", arg.replace('"', "\\\"")) } else { arg.clone() })
        .collect();
    let parameters = quoted.join(" ");
    shell::shell_execute(&exe.to_string_lossy(), (!parameters.is_empty()).then_some(parameters.as_str()), Some("runas")).is_ok()
}
