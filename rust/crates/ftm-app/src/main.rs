//! FastTaskMgr Rust: a fast, lightweight Task Manager for Windows. It installs and runs
//! beside the .NET FastTaskMgr, with its own settings and update channel.

#![windows_subsystem = "windows"]

mod app;
mod dev;
mod dialogs;
mod instance;
mod integration;
mod pages;
mod sampler;
mod tray;
mod ui;
mod window;

use std::ptr::null_mut;

use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows_sys::Win32::UI::Controls::{ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, HICON, IMAGE_ICON, IsDialogMessageW, LR_DEFAULTCOLOR, LoadImageW, MB_ICONERROR, MB_OK, MSG, MessageBoxW, SM_CXICON,
    SM_CXSMICON, TranslateMessage,
};

use ftm_core::settings::Settings;
use ftm_core::{PRODUCT_NAME, errlog};
use ftm_core::update::Version;
use ftm_core::win::{shell, to_wide};

use crate::app::{App, WM_APP_SENSORS, WM_APP_UPDATES};
use crate::instance::{InstanceGuard, MAIN_CLASS};
use crate::pages::PageKind;
use crate::sampler::Sampler;
use crate::ui::theme::{self, Metrics, Theme};
use crate::ui::win::{PANEL_CLASS, instance as module_instance, register_class};
use crate::window::MainWindow;

fn main() {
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
    match integration::set_task_manager_replacement(&exe_path, false) {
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
        let text = format!("{PRODUCT_NAME} hit an unexpected error and has to close.\n\n{message}\n\nDetails: {}", errlog::file_path().display());
        unsafe { MessageBoxW(null_mut(), to_wide(&text).as_ptr(), to_wide(PRODUCT_NAME).as_ptr(), MB_OK | MB_ICONERROR) };
    }));
}

fn run(args: &[String]) -> i32 {
    let Some(guard) = InstanceGuard::acquire() else {
        instance::activate_existing();
        return 0;
    };

    let settings = Settings::load();
    let is_admin = shell::is_administrator();
    if settings.always_start_as_admin && !is_admin {
        // Free the slot first: the elevated copy can reach its own check before this one exits.
        guard.release();
        if relaunch_elevated(args) {
            return 0;
        }
        // Elevation was declined: carry on unelevated, unless another copy took the slot.
        if !guard.reacquire() {
            instance::activate_existing();
            return 0;
        }
    }

    // The first snapshot is taken on the sampler thread while the window is being built.
    let start_page = settings
        .last_page
        .as_deref()
        .filter(|page| !page.trim().is_empty())
        .and_then(PageKind::from_name)
        .or_else(|| PageKind::from_name(&settings.default_page))
        .unwrap_or(PageKind::Processes);
    let sampler = Sampler::start();
    sampler.send(window::first_request(start_page));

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
    let app = App::new(version, exe_path, is_admin, settings, theme, metrics, sampler).install();

    let window = MainWindow::create(small_icon);
    let _ = app.window.set(window.clone());
    let main = window.hwnd() as usize;
    app.sampler.set_target(window.hwnd());
    app.sensors.set_update_callback(move || post(main, WM_APP_SENSORS));
    app.updates.set_status_callback(move || post(main, WM_APP_UPDATES));

    window.take_first_sample();
    window.start(start_page);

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
    drop(guard);
    0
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
