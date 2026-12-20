//! Settings: behaviour, Windows integration, installation and updates. Changes apply when
//! Save is pressed.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{DT_CALCRECT, DT_EDITCONTROL, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DT_VCENTER, DT_WORDBREAK, DrawTextW, GetDC, ReleaseDC, SelectObject};
use windows_sys::Win32::UI::Controls::SetScrollInfo;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_GETDROPPEDSTATE, CB_RESETCONTENT, CB_SETCURSEL, CBS_DROPDOWNLIST, GetParent, GetScrollInfo, GetWindowRect, KillTimer, MB_ICONERROR,
    MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLINFO, SIF_ALL, SIF_PAGE,
    SIF_POS, SIF_RANGE, SetTimer, WHEEL_DELTA, WM_COMMAND, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_SIZE, WM_TIMER, WM_VSCROLL, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_CONTROLPARENT, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows_sys::w;

use ftm_core::cores::{candidates, cpu_ranges};
use ftm_core::settings::{BackgroundCores, PAGES, Program, UpdateSpeed};
use ftm_core::{PRODUCT_NAME, format};
use ftm_core::update::UpdateCheckResult;
use ftm_core::win::to_wide;

use super::{Change, Page, PageKind, common_message};
use crate::app::{app, run_task};
use crate::cores::{self, State};
use crate::dialogs::programs;
use crate::integration;
use crate::ui::button::{self, ButtonKind};
use crate::ui::gdi::rgb;
use crate::ui::paint::paint_buffered;
use crate::ui::theme::{ControlStyle, style_control};
use crate::ui::win::{self, PANEL_CLASS, WindowProc, client_size, create_control, hiword, invalidate, message_box, move_window, rect, send, set_font};

const ID_DEFAULT_PAGE: i32 = 101;
const ID_UPDATE_SPEED: i32 = 102;
const ID_THEME: i32 = 103;
const ID_AWAY: i32 = 104;
const ID_ALWAYS_ON_TOP: i32 = 110;
const ID_MINIMIZE_ON_USE: i32 = 111;
const ID_HIDE_WHEN_MINIMIZED: i32 = 112;
const ID_CONFIRM_END: i32 = 113;
const ID_CONFIRM_EFFICIENCY: i32 = 114;
const ID_ALWAYS_ADMIN: i32 = 115;
const ID_REPLACE_TASK_MANAGER: i32 = 116;
const ID_CORES: i32 = 117;
const ID_START_WITH_WINDOWS: i32 = 118;
const ID_INSTALL: i32 = 120;
const ID_CHECK_UPDATES: i32 = 121;
const ID_DOWNLOAD_UPDATE: i32 = 122;
const ID_SAVE: i32 = 123;
const ID_PROGRAMS: i32 = 124;

const TIMER_SPINNER: usize = 1;
const TIMER_SAVE_STATUS: usize = 2;
const THEMES: [&str; 3] = ["System", "Light", "Dark"];
const AWAY_MINUTES: [i32; 7] = [1, 2, 5, 10, 15, 30, 60];

struct Controls {
    default_page: HWND,
    update_speed: HWND,
    theme: HWND,
    away: HWND,
    programs: HWND,
    checks: Vec<(i32, HWND)>,
    install: HWND,
    check_updates: HWND,
    download_update: HWND,
    save: HWND,
}

impl Controls {
    fn check(&self, id: i32) -> HWND {
        self.checks.iter().find(|(check_id, _)| *check_id == id).map_or(std::ptr::null_mut(), |(_, hwnd)| *hwnd)
    }
}

/// Texts painted by the page (not controls).
#[derive(Default)]
struct Texts {
    install_state: String,
    install_path: String,
    install_status: String,
    current_version: String,
    latest_version: String,
    update_status: String,
    save_status: String,
    save_success: bool,
    busy: bool,
    cores: String,
    programs: String,
    cores_now: String,
}

#[derive(Clone, Copy)]
enum Ink {
    Label,
    Dim,
    Value,
    SaveStatus,
}

/// Where everything goes, in content coordinates (before scrolling).
#[derive(Default)]
struct Layout {
    sections: Vec<(RECT, &'static str)>,
    texts: Vec<(RECT, String, Ink, bool)>,
    spinners: Vec<RECT>,
    content_height: i32,
}

pub struct SettingsPage {
    me: Weak<SettingsPage>,
    hwnd: Cell<HWND>,
    controls: OnceCell<Controls>,
    texts: RefCell<Texts>,
    layout: RefCell<Layout>,
    scroll: Cell<i32>,
    spinner_frame: Cell<u32>,
    spinner_running: Cell<bool>,
    /// The list as edited; it is used once the settings are saved.
    programs: RefCell<Vec<Program>>,
    /// Programs recommended for that list which are not on it.
    recommended: RefCell<Vec<String>>,
    /// What the away list offers.
    minutes: RefCell<Vec<i32>>,
}

impl SettingsPage {
    pub fn create(parent: HWND) -> Rc<SettingsPage> {
        let page = Rc::new_cyclic(|me| SettingsPage {
            me: me.clone(),
            hwnd: Cell::new(std::ptr::null_mut()),
            controls: OnceCell::new(),
            texts: RefCell::new(Texts::default()),
            layout: RefCell::new(Layout::default()),
            scroll: Cell::new(0),
            spinner_frame: Cell::new(0),
            spinner_running: Cell::new(false),
            programs: RefCell::new(Vec::new()),
            recommended: RefCell::new(Vec::new()),
            minutes: RefCell::new(AWAY_MINUTES.to_vec()),
        });
        let hwnd = win::create(PANEL_CLASS, "", WS_CHILD | WS_CLIPCHILDREN | WS_VSCROLL, WS_EX_CONTROLPARENT, rect(0, 0, 0, 0), parent, page.clone());
        page.hwnd.set(hwnd);

        let font = app().metrics.get().font;
        let combo = |id: i32, items: &[&str]| {
            let combo = create_control(w!("COMBOBOX"), "", WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32, 0, hwnd, id);
            set_font(combo, font);
            unsafe { SetWindowSubclass(combo, Some(combo_proc), 1, 0) };
            for item in items {
                send(combo, CB_ADDSTRING, 0, to_wide(item).as_ptr() as isize);
            }
            combo
        };
        let speeds: Vec<&str> = UpdateSpeed::ALL.iter().map(|speed| speed.name()).collect();
        let replace_task_manager = format!("Use {PRODUCT_NAME} for Task Manager shortcuts");
        let checks = [
            (ID_ALWAYS_ON_TOP, "Always on top"),
            (ID_MINIMIZE_ON_USE, "Minimize on use"),
            (ID_HIDE_WHEN_MINIMIZED, "Hide when minimized"),
            (ID_CONFIRM_END, "Confirm before ending process"),
            (ID_CONFIRM_EFFICIENCY, "Confirm before efficiency mode"),
            (ID_CORES, "Keep chosen programs on the background cores while I use the PC"),
            (ID_START_WITH_WINDOWS, "Start with Windows, in the notification area"),
            (ID_ALWAYS_ADMIN, "Always start as admin"),
            (ID_REPLACE_TASK_MANAGER, replace_task_manager.as_str()),
        ];
        let controls = Controls {
            default_page: combo(ID_DEFAULT_PAGE, &PAGES),
            update_speed: combo(ID_UPDATE_SPEED, &speeds),
            theme: combo(ID_THEME, &THEMES),
            away: combo(ID_AWAY, &[]),
            programs: button::create(hwnd, ID_PROGRAMS, "Choose programs...", ButtonKind::Tool),
            checks: checks.iter().map(|(id, text)| (*id, button::create(hwnd, *id, text, ButtonKind::Check))).collect(),
            install: button::create(hwnd, ID_INSTALL, &format!("Install {PRODUCT_NAME}"), ButtonKind::Tool),
            check_updates: button::create(hwnd, ID_CHECK_UPDATES, "Check for updates", ButtonKind::Tool),
            download_update: button::create(hwnd, ID_DOWNLOAD_UPDATE, "Download and Install Update", ButtonKind::Tool),
            save: button::create(hwnd, ID_SAVE, "Save", ButtonKind::Tool),
        };
        let _ = page.controls.set(controls);
        page.apply_theme();
        page
    }

    /// Shows the stored settings in the controls.
    fn load_controls(&self) {
        let Some(controls) = self.controls.get() else {
            return;
        };
        let app = app();
        let settings = app.settings.borrow().clone();
        let select = |combo: HWND, index: Option<usize>| {
            send(combo, CB_SETCURSEL, index.unwrap_or(0), 0);
        };
        select(controls.default_page, PAGES.iter().position(|page| page.eq_ignore_ascii_case(&settings.default_page)));
        select(controls.update_speed, UpdateSpeed::ALL.iter().position(|speed| *speed == settings.update_speed));
        select(controls.theme, THEMES.iter().position(|theme| theme.eq_ignore_ascii_case(&settings.theme)));
        let values = [
            (ID_ALWAYS_ON_TOP, settings.always_on_top),
            (ID_MINIMIZE_ON_USE, settings.minimize_on_use),
            (ID_HIDE_WHEN_MINIMIZED, settings.hide_when_minimized),
            (ID_CONFIRM_END, settings.confirm_before_end_process),
            (ID_CONFIRM_EFFICIENCY, settings.confirm_before_efficiency_mode),
            (ID_ALWAYS_ADMIN, settings.always_start_as_admin),
            (ID_CORES, settings.background_cores.enabled && app.cores.halves().is_some()),
            (ID_START_WITH_WINDOWS, integration::starts_with_windows(&app.exe_path)),
            (ID_REPLACE_TASK_MANAGER, integration::is_task_manager_replaced(&app.exe_path)),
        ];
        for (id, value) in values {
            button::set_checked(controls.check(id), value);
        }

        // A time set by hand in the file is offered too.
        let BackgroundCores { away_minutes, programs, .. } = settings.background_cores;
        let mut minutes = AWAY_MINUTES.to_vec();
        if let Err(index) = minutes.binary_search(&away_minutes) {
            minutes.insert(index, away_minutes);
        }
        send(controls.away, CB_RESETCONTENT, 0, 0);
        for minutes in &minutes {
            let text = format!("{minutes} minute{}", if *minutes == 1 { "" } else { "s" });
            send(controls.away, CB_ADDSTRING, 0, to_wide(&text).as_ptr() as isize);
        }
        select(controls.away, minutes.iter().position(|minutes| *minutes == away_minutes));
        *self.minutes.borrow_mut() = minutes;
        *self.programs.borrow_mut() = programs;
    }

    fn edit_programs(&self) {
        let programs = self.programs.borrow().clone();
        if let Some(changed) = programs::show(app().main_hwnd(), &programs) {
            if let Some(controls) = self.controls.get().filter(|_| !changed.is_empty() && self.programs.borrow().is_empty()) {
                button::set_checked(controls.check(ID_CORES), true); // what else is the list for
            }
            *self.programs.borrow_mut() = changed;
            self.refresh_cores_texts();
            self.relayout();
            self.look_for_programs();
        }
    }

    /// Finds out, on another thread, which running programs to recommend.
    fn look_for_programs(&self) {
        if app().cores.halves().is_none() {
            return;
        }
        let (programs, usage, me) = (self.programs.borrow().clone(), app().cores.usage(), self.me.clone());
        run_task(
            move || candidates(&programs, Some(&usage)),
            move |found| {
                let Some(page) = me.upgrade() else {
                    return;
                };
                let mut names: Vec<String> = Vec::new();
                for candidate in found.into_iter().filter(|candidate| candidate.is_recommended() && !candidate.listed) {
                    if !names.contains(&candidate.program.exe) {
                        names.push(candidate.program.exe);
                    }
                }
                *page.recommended.borrow_mut() = names;
                page.refresh_cores_texts();
                page.relayout();
            },
        );
    }

    /// Describes the background cores as they are, and the list as edited.
    fn refresh_cores_texts(&self) {
        let cores = &app().cores;
        let programs = self.programs.borrow();
        let mut texts = self.texts.borrow_mut();
        let Some(halves) = cores.halves() else {
            texts.cores = "Not available here. This needs a processor with two L3 caches and at least 6 cores on each, such as a 12- or 16-core Ryzen.".into();
            return;
        };
        let cpus = cpu_ranges(halves.background);
        texts.cores = format!("CPUs {cpus}. What these programs start runs there too, so the rest of the PC stays smooth.");
        texts.programs = if programs.is_empty() { "None chosen yet.".into() } else { programs.iter().map(|program| program.exe.as_str()).collect::<Vec<_>>().join(", ") + "." };
        let recommended = self.recommended.borrow();
        if !recommended.is_empty() {
            const SHOWN: usize = 4;
            let names = recommended.iter().take(SHOWN).map(String::as_str).collect::<Vec<_>>().join(", ");
            let more = recommended.len().saturating_sub(SHOWN);
            let more = if more > 0 { format!(" and {more} more") } else { String::new() };
            texts.programs += &format!(" {}: {names}{more}.", if programs.is_empty() { "Recommended" } else { "Also recommended" });
        }
        let status = cores.status();
        let none_saved = app().settings.borrow().background_cores.programs.is_empty();
        let now = match status.state {
            State::Off => "Off.".to_string(),
            State::Limited if none_saved && programs.is_empty() => "On, but no programs are chosen.".into(),
            State::Limited if none_saved => "On, but this list is not saved yet: press Save below.".into(),
            State::Limited => format!("On: the programs run on CPUs {cpus}."),
            State::Away => "The programs have all cores, because nobody is using the PC.".into(),
            State::Paused => "Paused: the programs have all cores for now.".into(),
            State::Elsewhere => format!("Another copy of {PRODUCT_NAME} is doing this."),
        };
        texts.cores_now = match status.denied {
            0 => now,
            denied => format!("{now} {} could not be changed: running as administrator, unlike {PRODUCT_NAME}.", cores::processes(denied)),
        };
    }

    fn selected(combo: HWND) -> usize {
        usize::try_from(send(combo, CB_GETCURSEL, 0, 0)).unwrap_or(0)
    }

    fn save(&self) {
        let Some(controls) = self.controls.get() else {
            return;
        };
        let app = app();
        let checked = |id: i32| button::is_checked(controls.check(id));
        {
            let mut settings = app.settings.borrow_mut();
            settings.default_page = PAGES.get(Self::selected(controls.default_page)).unwrap_or(&"Processes").to_string();
            settings.update_speed = UpdateSpeed::ALL.get(Self::selected(controls.update_speed)).copied().unwrap_or_default();
            settings.theme = THEMES.get(Self::selected(controls.theme)).unwrap_or(&"System").to_string();
            settings.always_on_top = checked(ID_ALWAYS_ON_TOP);
            settings.minimize_on_use = checked(ID_MINIMIZE_ON_USE);
            settings.hide_when_minimized = checked(ID_HIDE_WHEN_MINIMIZED);
            settings.always_start_as_admin = checked(ID_ALWAYS_ADMIN);
            settings.confirm_before_end_process = checked(ID_CONFIRM_END);
            settings.confirm_before_efficiency_mode = checked(ID_CONFIRM_EFFICIENCY);
            if app.cores.halves().is_some() {
                settings.background_cores.enabled = checked(ID_CORES);
            }
            settings.background_cores.programs = self.programs.borrow().clone();
            if let Some(minutes) = self.minutes.borrow().get(Self::selected(controls.away)) {
                settings.background_cores.away_minutes = *minutes;
            }
        }
        let saved = app.window().apply_settings();
        let start_saved = self.apply_start_with_windows(checked(ID_START_WITH_WINDOWS), checked(ID_ALWAYS_ADMIN));

        // The registry key is only touched when the choice changed: writing it needs
        // elevation, and an unconditional write made every unelevated save report an error.
        let replace = checked(ID_REPLACE_TASK_MANAGER);
        let integration_saved = replace == integration::is_task_manager_replaced(&app.exe_path) || self.apply_task_manager_replacement(replace);
        if !saved {
            self.show_save_status("Could not write the settings file; changes last until exit", false);
        } else if integration_saved && start_saved {
            self.show_save_status("Saved", true);
        } else {
            self.show_save_status("Saved app settings; integration unchanged", false);
        }

        if checked(ID_ALWAYS_ADMIN) && !ftm_core::win::shell::is_administrator() {
            message_box(self.hwnd.get(), &format!("{PRODUCT_NAME} will request administrator rights the next time it starts."), PRODUCT_NAME, MB_OK | MB_ICONINFORMATION);
        }
    }

    fn apply_start_with_windows(&self, enabled: bool, as_admin: bool) -> bool {
        let exe_path = &app().exe_path;
        if !enabled && !integration::starts_with_windows(exe_path) {
            return true;
        }
        let Err(error) = integration::set_start_with_windows(exe_path, enabled, as_admin) else {
            return true;
        };
        if let Some(controls) = self.controls.get() {
            button::set_checked(controls.check(ID_START_WITH_WINDOWS), integration::starts_with_windows(exe_path));
        }
        let message = if error.is_access_denied() { format!("Run {PRODUCT_NAME} as administrator to change how it starts with Windows.") } else { error.message };
        message_box(self.hwnd.get(), &message, PRODUCT_NAME, MB_OK | MB_ICONWARNING);
        false
    }

    fn apply_task_manager_replacement(&self, enabled: bool) -> bool {
        let app = app();
        match integration::set_task_manager_replacement(&app.exe_path, enabled) {
            Ok(()) => true,
            Err(error) => {
                if let Some(controls) = self.controls.get() {
                    button::set_checked(controls.check(ID_REPLACE_TASK_MANAGER), integration::is_task_manager_replaced(&app.exe_path));
                }
                let message = if error.is_access_denied() { format!("Run {PRODUCT_NAME} as administrator to change the Task Manager shortcut setting.") } else { error.message };
                message_box(self.hwnd.get(), &message, PRODUCT_NAME, MB_OK | MB_ICONWARNING);
                false
            }
        }
    }

    fn show_save_status(&self, text: &str, success: bool) {
        {
            let mut texts = self.texts.borrow_mut();
            texts.save_status = text.to_string();
            texts.save_success = success;
        }
        unsafe { SetTimer(self.hwnd.get(), TIMER_SAVE_STATUS, 2400, None) };
        self.relayout();
    }

    fn check_for_updates(&self) {
        let updates = app().updates.clone();
        if updates.is_checking() {
            return;
        }
        let me = self.me.clone();
        run_task(
            move || {
                updates.check();
            },
            move |()| {
                if let Some(page) = me.upgrade() {
                    page.refresh_update_texts();
                }
            },
        );
    }

    fn download_and_install(&self, install_only: bool) {
        let updates = app().updates.clone();
        let me = self.me.clone();
        let title = if install_only { "Install failed" } else { "Update failed" };
        run_task(
            move || if install_only { updates.download_installer() } else { updates.download_latest() },
            move |result| {
                let outcome = result.and_then(|path| app().updates.install_downloaded_update(&path));
                match outcome {
                    // The installer closes and relaunches the app; get out of its way.
                    Ok(()) => app().window().exit(),
                    Err(error) => {
                        if let Some(page) = me.upgrade() {
                            message_box(page.hwnd.get(), &error.message, title, MB_OK | MB_ICONERROR);
                            page.refresh_update_texts();
                        }
                    }
                }
            },
        );
        self.refresh_update_texts();
    }

    /// Re-reads the update and installation state into the texts and buttons.
    fn refresh_update_texts(&self) {
        let Some(controls) = self.controls.get() else {
            return;
        };
        let app = app();
        let updates = &app.updates;
        let checking = updates.is_checking();
        let downloading = updates.is_downloading();
        let progress = updates.download_progress();
        let result: Option<std::sync::Arc<UpdateCheckResult>> = updates.last_result();
        let installed_path = integration::installed_path();
        let installed_here = installed_path.as_deref().is_some_and(|path| integration::paths_equal(path, &app.exe_path));
        let can_install = result.as_ref().is_some_and(|result| result.can_install);
        let newer_than_release = result.as_ref().and_then(|result| result.latest_version).is_some_and(|latest| latest < updates.current_version());

        {
            let mut texts = self.texts.borrow_mut();
            texts.current_version = format!("v{}", updates.current_version());
            texts.latest_version = if checking {
                "Checking...".into()
            } else {
                result.as_ref().map_or_else(|| "Not checked".to_string(), |result| result.latest_version_text.clone())
            };
            texts.update_status = if downloading {
                format!("Downloading {}%", format::fixed(progress, 0))
            } else {
                result.as_ref().map_or_else(|| "Update status has not been checked.".to_string(), |result| result.message.clone())
            };
            texts.install_state = if installed_here { "Installed".into() } else { "Portable mode".into() };
            texts.install_path = if installed_here { installed_path.clone().unwrap_or_else(|| app.exe_path.clone()) } else { app.exe_path.clone() };
            texts.install_status = if installed_here {
                format!("{PRODUCT_NAME} is installed.")
            } else if downloading {
                format!("Downloading installer {}%", format::fixed(progress, 0))
            } else if checking {
                "Checking installer...".into()
            } else if can_install {
                "Signed installer is ready.".into()
            } else if newer_than_release {
                "This build is newer than the latest release.".into()
            } else {
                "Signed installer has not been checked.".into()
            };
            texts.busy = checking || downloading;
        }

        let enable = |hwnd: HWND, enabled: bool| unsafe {
            EnableWindow(hwnd, enabled as i32);
        };
        enable(controls.check_updates, !checking && !downloading);
        enable(controls.download_update, !checking && !downloading && result.as_ref().is_some_and(|result| result.can_download));
        enable(controls.install, !installed_here && !checking && !downloading && can_install);
        self.set_spinner(checking || downloading);
        self.relayout();
    }

    fn set_spinner(&self, running: bool) {
        if self.spinner_running.replace(running) == running {
            return;
        }
        let hwnd = self.hwnd.get();
        if running {
            unsafe { SetTimer(hwnd, TIMER_SPINNER, 80, None) };
        } else {
            unsafe { KillTimer(hwnd, TIMER_SPINNER) };
        }
        self.invalidate_spinners();
    }

    fn invalidate_spinners(&self) {
        let scroll = self.scroll.get();
        for spinner in &self.layout.borrow().spinners {
            win::invalidate_rect(self.hwnd.get(), &rect(spinner.left, spinner.top - scroll, spinner.right, spinner.bottom - scroll));
        }
    }

    // ---- layout ---------------------------------------------------------------------

    fn relayout(&self) {
        self.layout_controls();
        invalidate(self.hwnd.get());
    }

    fn text_height(&self, text: &str, width: i32) -> i32 {
        let metrics = app().metrics.get();
        let hwnd = self.hwnd.get();
        if text.is_empty() {
            return metrics.line;
        }
        let mut bounds = rect(0, 0, width.max(1), 0);
        let wide = to_wide(text);
        unsafe {
            let hdc = GetDC(hwnd);
            let previous = SelectObject(hdc, metrics.font);
            DrawTextW(hdc, wide.as_ptr(), wide.len() as i32 - 1, &mut bounds, DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX);
            SelectObject(hdc, previous);
            ReleaseDC(hwnd, hdc);
        }
        (bounds.bottom - bounds.top).max(metrics.line)
    }

    fn combo_height(combo: HWND) -> i32 {
        let mut bounds = rect(0, 0, 0, 0);
        unsafe { GetWindowRect(combo, &mut bounds) };
        bounds.bottom - bounds.top
    }

    fn layout_controls(&self) {
        let Some(controls) = self.controls.get() else {
            return;
        };
        let metrics = app().metrics.get();
        let px = |value: i32| metrics.px(value);
        let (client_width, client_height) = client_size(self.hwnd.get());
        let scroll = self.scroll.get();
        let padding = px(14);
        let width = px(520).max(client_width - padding * 2 - px(6));
        let left = padding;
        let inner_left = left + px(18);
        let mut layout = Layout::default();
        let mut y = padding;
        let texts = self.texts.borrow();

        let place = |hwnd: HWND, x: i32, top: i32, w: i32, h: i32| move_window(hwnd, x, top - scroll, w, h);

        // A section: a titled frame around rows laid out by `rows`.
        let section = |title: &'static str, y: &mut i32, layout: &mut Layout, rows: &mut dyn FnMut(&mut i32, &mut Layout)| {
            let top = *y;
            let mut row_y = top + metrics.bold_line + px(10);
            rows(&mut row_y, layout);
            let bottom = row_y + px(8);
            layout.sections.push((rect(left, top, left + width, bottom), title));
            *y = bottom + px(12);
        };

        let combo_row = |hwnd: HWND, label: &str, row_y: &mut i32, layout: &mut Layout| {
            let row_height = px(32);
            let field = Self::combo_height(hwnd).max(metrics.line + px(6));
            place(hwnd, inner_left + px(190), *row_y + (row_height - field) / 2, px(220), px(220));
            layout.texts.push((rect(inner_left, *row_y, inner_left + px(186), *row_y + row_height), label.to_string(), Ink::Label, false));
            *row_y += row_height;
        };

        let check_row = |hwnd: HWND, row_y: &mut i32| {
            let row_height = px(30);
            place(hwnd, inner_left, *row_y + px(4), button::preferred_width(hwnd).min(width - px(36)), row_height - px(8));
            *row_y += row_height;
        };

        let value_width = px(420).min(width - px(36) - px(112));
        let info_row = |label: &str, value: &str, row_y: &mut i32, layout: &mut Layout| {
            let height = self.text_height(value, value_width);
            layout.texts.push((rect(inner_left, *row_y + px(3), inner_left + px(108), *row_y + px(3) + metrics.line), label.to_string(), Ink::Dim, false));
            layout.texts.push((rect(inner_left + px(112), *row_y + px(3), inner_left + px(112) + value_width, *row_y + px(3) + height), value.to_string(), Ink::Value, true));
            *row_y += height + px(6);
        };

        section("General", &mut y, &mut layout, &mut |row_y, layout| {
            combo_row(controls.default_page, "Default start page", row_y, layout);
            combo_row(controls.update_speed, "Real-time update speed", row_y, layout);
            combo_row(controls.theme, "Theme", row_y, layout);
        });

        section("Behavior", &mut y, &mut layout, &mut |row_y, _| {
            for id in [ID_ALWAYS_ON_TOP, ID_MINIMIZE_ON_USE, ID_HIDE_WHEN_MINIMIZED, ID_CONFIRM_END, ID_CONFIRM_EFFICIENCY] {
                check_row(controls.check(id), row_y);
            }
        });

        let button_height = px(32);
        let offered = app().cores.halves().is_some();
        win::show(controls.programs, offered);
        win::show(controls.away, offered);
        unsafe { EnableWindow(controls.check(ID_CORES), offered as i32) };
        section("Background cores", &mut y, &mut layout, &mut |row_y, layout| {
            check_row(controls.check(ID_CORES), row_y);
            info_row("Cores", &texts.cores, row_y, layout);
            if !offered {
                return;
            }
            info_row("Programs", &texts.programs, row_y, layout);
            place(controls.programs, inner_left + px(112), *row_y, button::preferred_width(controls.programs), button_height);
            *row_y += button_height + px(4);
            combo_row(controls.away, "All cores once I'm away for", row_y, layout);
            info_row("Now", &texts.cores_now, row_y, layout);
            info_row("Window", "While this is on, closing the window leaves the app running in the notification area.", row_y, layout);
        });

        section("Windows Integration", &mut y, &mut layout, &mut |row_y, _| {
            for id in [ID_START_WITH_WINDOWS, ID_ALWAYS_ADMIN, ID_REPLACE_TASK_MANAGER] {
                check_row(controls.check(id), row_y);
            }
        });

        let spinner_size = px(20);
        section("Installation", &mut y, &mut layout, &mut |row_y, layout| {
            info_row("State", &texts.install_state, row_y, layout);
            info_row("Path", &texts.install_path, row_y, layout);
            info_row("Status", &texts.install_status, row_y, layout);
            *row_y += px(4);
            let width = button::preferred_width(controls.install);
            place(controls.install, inner_left + px(112), *row_y, width, button_height);
            let spinner_left = inner_left + px(112) + width + px(8);
            layout.spinners.push(rect(spinner_left, *row_y + (button_height - spinner_size) / 2, spinner_left + spinner_size, *row_y + (button_height + spinner_size) / 2));
            *row_y += button_height;
        });

        section("Updates", &mut y, &mut layout, &mut |row_y, layout| {
            info_row("Current", &texts.current_version, row_y, layout);
            info_row("Latest", &texts.latest_version, row_y, layout);
            info_row("Status", &texts.update_status, row_y, layout);
            *row_y += px(4);
            let mut x = inner_left + px(112);
            let width = button::preferred_width(controls.check_updates);
            place(controls.check_updates, x, *row_y, width, button_height);
            x += width + px(8);
            layout.spinners.push(rect(x, *row_y + (button_height - spinner_size) / 2, x + spinner_size, *row_y + (button_height + spinner_size) / 2));
            x += spinner_size + px(8);
            let width = button::preferred_width(controls.download_update);
            place(controls.download_update, x, *row_y, width, button_height);
            *row_y += button_height;
        });

        section("Save", &mut y, &mut layout, &mut |row_y, layout| {
            let width = button::preferred_width(controls.save);
            place(controls.save, inner_left, *row_y, width, button_height);
            let status_left = inner_left + width + px(10);
            layout.texts.push((rect(status_left, *row_y, left + px(700).min(width_limit(client_width, padding)), *row_y + button_height), texts.save_status.clone(), Ink::SaveStatus, false));
            *row_y += button_height;
        });

        layout.content_height = y;
        drop(texts);
        *self.layout.borrow_mut() = layout;
        self.update_scroll(client_height);
    }

    fn update_scroll(&self, client_height: i32) {
        let content = self.layout.borrow().content_height;
        let maximum = (content - client_height).max(0);
        if self.scroll.get() > maximum {
            self.scroll.set(maximum);
            // Positions were computed with the old offset; place everything again.
            self.layout_controls();
            return;
        }
        let info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: (content - 1).max(0),
            nPage: client_height.max(0) as u32,
            nPos: self.scroll.get(),
            nTrackPos: 0,
        };
        unsafe { SetScrollInfo(self.hwnd.get(), SB_VERT, &info, 1) };
    }

    fn scroll_by(&self, delta: i32) {
        let (_, client_height) = client_size(self.hwnd.get());
        let maximum = (self.layout.borrow().content_height - client_height).max(0);
        let before = self.scroll.get();
        let next = (before + delta).clamp(0, maximum);
        if next != before {
            self.scroll.set(next);
            win::scroll_contents(self.hwnd.get(), before - next);
            self.update_scroll(client_height);
        }
    }

    fn paint(&self, hwnd: HWND) {
        let theme = app().theme.get();
        let metrics = app().metrics.get();
        let layout = self.layout.borrow();
        let texts = self.texts.borrow();
        let scroll = self.scroll.get();
        let frame = self.spinner_frame.get();
        let spinning = self.spinner_running.get();
        paint_buffered(hwnd, theme.back, |surface| {
            for (bounds, title) in &layout.sections {
                let bounds = rect(bounds.left, bounds.top - scroll, bounds.right, bounds.bottom - scroll);
                // A group box: the frame starts at the title's middle, the title sits on it.
                let frame_top = bounds.top + metrics.bold_line / 2;
                surface.frame(&rect(bounds.left, frame_top, bounds.right, bounds.bottom), theme.border);
                let title_width = {
                    let hdc = GetDCScope::new(hwnd, metrics.bold);
                    crate::ui::gdi::text_width(hdc.0, title)
                };
                let title_left = bounds.left + metrics.px(10);
                surface.fill(&rect(title_left - metrics.px(4), bounds.top, title_left + title_width + metrics.px(4), bounds.top + metrics.bold_line), theme.back);
                surface.text(title_left, bounds.top, title, metrics.bold, theme.fore);
            }

            for (bounds, text, ink, wrap) in &layout.texts {
                let bounds = rect(bounds.left, bounds.top - scroll, bounds.right, bounds.bottom - scroll);
                let (font, color) = match ink {
                    Ink::Label | Ink::Value => (metrics.font, theme.fore),
                    Ink::Dim => (metrics.font, theme.dim),
                    Ink::SaveStatus => (metrics.font, if texts.save_success { if theme.dark { rgb(110, 200, 120) } else { rgb(34, 139, 34) } } else { rgb(255, 140, 0) }),
                };
                let flags = if *wrap { DT_LEFT | DT_TOP | DT_WORDBREAK | DT_EDITCONTROL } else { DT_LEFT | DT_VCENTER | DT_SINGLELINE };
                surface.draw_text(&bounds, text, font, color, flags);
            }

            if spinning {
                for spinner in &layout.spinners {
                    let center_x = (spinner.left + spinner.right) as f32 / 2.0;
                    let center_y = (spinner.top + spinner.bottom) as f32 / 2.0 - scroll as f32;
                    let dot = metrics.px(4) as f32;
                    let radius = ((spinner.right - spinner.left) as f32 / 2.0 - dot).max(dot);
                    for index in 0..8u32 {
                        let alpha = (50 + ((index + frame) % 8) * 25).min(230);
                        let angle = std::f32::consts::TAU / 8.0 * index as f32;
                        surface.circle(center_x + angle.cos() * radius, center_y + angle.sin() * radius, dot / 2.0, theme.accent, alpha);
                    }
                }
            }
        });
    }
}

/// The wheel scrolls the page, whatever the pointer is over. A closed drop-down list would
/// change its value instead, and nobody notices that while scrolling past it.
unsafe extern "system" fn combo_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEWHEEL if send(hwnd, CB_GETDROPPEDSTATE, 0, 0) == 0 => return send(GetParent(hwnd), msg, wparam, lparam),
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(combo_proc), 1);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

fn width_limit(client_width: i32, padding: i32) -> i32 {
    client_width - padding
}

/// A screen DC with a font selected, for measuring text while painting.
struct GetDCScope(windows_sys::Win32::Graphics::Gdi::HDC, HWND, windows_sys::Win32::Graphics::Gdi::HGDIOBJ);

impl GetDCScope {
    fn new(hwnd: HWND, font: windows_sys::Win32::Graphics::Gdi::HFONT) -> Self {
        unsafe {
            let hdc = GetDC(hwnd);
            let previous = SelectObject(hdc, font);
            GetDCScope(hdc, hwnd, previous)
        }
    }
}

impl Drop for GetDCScope {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.0, self.2);
            ReleaseDC(self.1, self.0);
        }
    }
}

impl WindowProc for SettingsPage {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_PAINT => {
                self.paint(hwnd);
                Some(0)
            }
            WM_SIZE => {
                self.layout_controls();
                invalidate(hwnd);
                Some(0)
            }
            WM_COMMAND => {
                match button::clicked(wparam) {
                    Some(ID_SAVE) => self.save(),
                    Some(ID_CHECK_UPDATES) => self.check_for_updates(),
                    Some(ID_DOWNLOAD_UPDATE) => self.download_and_install(false),
                    Some(ID_INSTALL) => self.download_and_install(true),
                    Some(ID_PROGRAMS) => self.edit_programs(),
                    Some(id) => {
                        if let Some(controls) = self.controls.get() {
                            let check = controls.check(id);
                            if !check.is_null() {
                                button::toggle(check);
                            }
                        }
                    }
                    None => {}
                }
                Some(0)
            }
            WM_TIMER => {
                match wparam {
                    TIMER_SPINNER => {
                        self.spinner_frame.set((self.spinner_frame.get() + 1) % 8);
                        self.invalidate_spinners();
                    }
                    TIMER_SAVE_STATUS => {
                        unsafe { KillTimer(hwnd, TIMER_SAVE_STATUS) };
                        self.texts.borrow_mut().save_status.clear();
                        self.relayout();
                    }
                    _ => {}
                }
                Some(0)
            }
            WM_VSCROLL => {
                let line = app().metrics.get().px(40);
                let (_, page) = client_size(hwnd);
                let current = self.scroll.get();
                let target = match (wparam & 0xFFFF) as i32 {
                    SB_LINEUP => current - line,
                    SB_LINEDOWN => current + line,
                    SB_PAGEUP => current - page,
                    SB_PAGEDOWN => current + page,
                    SB_TOP => 0,
                    SB_BOTTOM => i32::MAX / 2,
                    SB_THUMBTRACK => {
                        let mut info: SCROLLINFO = unsafe { std::mem::zeroed() };
                        info.cbSize = size_of::<SCROLLINFO>() as u32;
                        info.fMask = SIF_ALL;
                        unsafe { GetScrollInfo(hwnd, SB_VERT, &mut info) };
                        info.nTrackPos
                    }
                    _ => current,
                };
                self.scroll_by(target - current);
                Some(0)
            }
            WM_MOUSEWHEEL => {
                let delta = hiword(wparam) as u16 as i16 as i32;
                self.scroll_by(-delta * 3 * app().metrics.get().line / WHEEL_DELTA as i32);
                Some(0)
            }
            _ => common_message(hwnd, msg, wparam, lparam),
        }
    }
}

impl Page for SettingsPage {
    fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    fn kind(&self) -> PageKind {
        PageKind::Settings
    }

    fn uses_search(&self) -> bool {
        false
    }

    fn activate(&self) {
        self.load_controls();
        self.refresh_cores_texts();
        self.look_for_programs();
        self.texts.borrow_mut().save_status.clear();
        self.refresh_update_texts();
        let updates = &app().updates;
        // Not by itself in a development instance; see MainWindow::start.
        if updates.last_result().is_none() && !updates.is_checking() && ftm_core::settings::dev_instance().is_none() {
            self.check_for_updates();
        }
    }

    fn deactivate(&self) {
        self.set_spinner(false);
    }

    fn changed(&self, change: Change) {
        match change {
            Change::Updates => self.refresh_update_texts(),
            // The list in use is the one that was just saved.
            Change::Cores | Change::Settings => {
                self.refresh_cores_texts();
                self.relayout();
            }
            _ => {}
        }
    }

    fn apply_theme(&self) {
        if let Some(controls) = self.controls.get() {
            let dark = app().theme.get().dark;
            for combo in [controls.default_page, controls.update_speed, controls.theme, controls.away] {
                style_control(combo, dark, ControlStyle::Field);
            }
        }
        style_control(self.hwnd.get(), app().theme.get().dark, ControlStyle::Explorer);
        invalidate(self.hwnd.get());
    }

    fn apply_dpi(&self, _old_dpi: u32, _new_dpi: u32) {
        if let Some(controls) = self.controls.get() {
            let font = app().metrics.get().font;
            for combo in [controls.default_page, controls.update_speed, controls.theme, controls.away] {
                set_font(combo, font);
            }
        }
        self.relayout();
    }
}
