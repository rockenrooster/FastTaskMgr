//! The processor affinity dialog: one check box per processor the system has.

use std::cell::Cell;
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetActiveWindow, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, GetMessageW, GetWindowRect, IDCANCEL, IDOK, IsDialogMessageW, MB_ICONERROR, MB_ICONWARNING, MB_OK, MSG, PostQuitMessage,
    SW_SHOW, ShowWindow, TranslateMessage, WM_CLOSE, WM_COMMAND, WS_CAPTION, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU,
};

use ftm_core::proc::actions;

use crate::app::app;
use crate::pages::common_message;
use crate::ui::button::{self, ButtonKind};
use crate::ui::theme::style_frame;
use crate::ui::win::{self, PANEL_CLASS, WindowProc, message_box, move_window, rect};

const ID_ALL: i32 = 50;
const ID_CPU_BASE: i32 = 100;
const PER_COLUMN: usize = 16;

struct Dialog {
    pid: u32,
    create_time: i64,
    all: Cell<HWND>,
    cpus: Vec<(u32, Cell<HWND>)>,
    done: Cell<bool>,
    applied: Cell<bool>,
}

impl Dialog {
    fn sync_all(&self) {
        let all_checked = self.cpus.iter().all(|(_, hwnd)| button::is_checked(hwnd.get()));
        button::set_checked(self.all.get(), all_checked);
    }

    fn apply(&self, hwnd: HWND) {
        let mask = self.cpus.iter().filter(|(_, check)| button::is_checked(check.get())).fold(0u64, |mask, (cpu, _)| mask | 1 << cpu);
        if mask == 0 {
            message_box(hwnd, "Select at least one processor.", "Processor affinity", MB_OK | MB_ICONWARNING);
            return;
        }
        match actions::set_affinity(self.pid, self.create_time, mask) {
            Ok(()) => {
                self.applied.set(true);
                self.done.set(true);
            }
            Err(error) => {
                message_box(hwnd, &error.message, "Processor affinity", MB_OK | MB_ICONERROR);
            }
        }
    }
}

impl WindowProc for Dialog {
    fn message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        if let Some(result) = common_message(hwnd, msg, wparam, lparam) {
            return Some(result);
        }
        match msg {
            WM_COMMAND => {
                let Some(id) = button::clicked(wparam) else {
                    return Some(0);
                };
                match id {
                    IDOK => self.apply(hwnd),
                    IDCANCEL => self.done.set(true),
                    ID_ALL => {
                        let checked = !button::is_checked(self.all.get());
                        button::set_checked(self.all.get(), checked);
                        for (_, check) in &self.cpus {
                            button::set_checked(check.get(), checked);
                        }
                    }
                    id if id >= ID_CPU_BASE => {
                        if let Some((_, check)) = self.cpus.iter().find(|(cpu, _)| ID_CPU_BASE + *cpu as i32 == id) {
                            button::toggle(check.get());
                            self.sync_all();
                        }
                    }
                    _ => {}
                }
                Some(0)
            }
            WM_CLOSE => {
                self.done.set(true);
                Some(0)
            }
            _ => None,
        }
    }
}

/// Shows the dialog for a process; returns true when a new affinity was applied.
pub fn show(owner: HWND, pid: u32, create_time: i64, name: &str) -> bool {
    let Some((process_mask, system_mask)) = actions::query_affinity_masks(pid).filter(|(_, system)| *system != 0) else {
        message_box(owner, "Could not read the processor affinity. Access may be denied.", "Processor affinity", MB_OK | MB_ICONERROR);
        return false;
    };

    let metrics = app().metrics.get();
    let cpus: Vec<u32> = (0..64).filter(|cpu| system_mask & (1 << cpu) != 0).collect();
    let dialog = Rc::new(Dialog {
        pid,
        create_time,
        all: Cell::new(std::ptr::null_mut()),
        cpus: cpus.iter().map(|cpu| (*cpu, Cell::new(std::ptr::null_mut()))).collect(),
        done: Cell::new(false),
        applied: Cell::new(false),
    });

    let px = |value: i32| metrics.px(value);
    let columns = cpus.len().div_ceil(PER_COLUMN).max(1) as i32;
    let rows = cpus.len().min(PER_COLUMN) as i32;
    let row_height = px(24);
    let column_width = px(110);
    let client_width = px(280).max(px(24) + columns * column_width);
    let client_height = px(44) + rows * row_height + px(56);

    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let ex_style = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
    let mut frame = rect(0, 0, client_width, client_height);
    unsafe { AdjustWindowRectExForDpi(&mut frame, style, 0, ex_style, metrics.dpi) };
    let (width, height) = (frame.right - frame.left, frame.bottom - frame.top);
    let mut owner_bounds = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetWindowRect(owner, &mut owner_bounds) };
    let left = owner_bounds.left + (owner_bounds.right - owner_bounds.left - width) / 2;
    let top = owner_bounds.top + (owner_bounds.bottom - owner_bounds.top - height) / 2;

    let title = format!("Processor affinity - {name} ({pid})");
    let hwnd = win::create(PANEL_CLASS, &title, style, ex_style, rect(left, top, left + width, top + height), owner, dialog.clone());
    if hwnd.is_null() {
        return false;
    }
    style_frame(hwnd, app().theme.get().dark);

    let all = button::create(hwnd, ID_ALL, "<All processors>", ButtonKind::Check);
    move_window(all, px(12), px(12), px(220), px(22));
    dialog.all.set(all);
    for (index, (cpu, check)) in dialog.cpus.iter().enumerate() {
        let hwnd_check = button::create(hwnd, ID_CPU_BASE + *cpu as i32, &format!("CPU {cpu}"), ButtonKind::Check);
        let column = (index / PER_COLUMN) as i32;
        let row = (index % PER_COLUMN) as i32;
        move_window(hwnd_check, px(12) + column * column_width, px(44) + row * row_height, column_width - px(8), row_height - px(2));
        button::set_checked(hwnd_check, process_mask & (1 << cpu) != 0);
        check.set(hwnd_check);
    }
    dialog.sync_all();

    let ok = button::create(hwnd, IDOK, "OK", ButtonKind::Tool);
    let cancel = button::create(hwnd, IDCANCEL, "Cancel", ButtonKind::Tool);
    let button_top = client_height - px(44);
    move_window(cancel, client_width - px(8) - px(88), button_top, px(88), px(30));
    move_window(ok, client_width - px(8) - px(88) * 2 - px(6), button_top, px(88), px(30));

    // Modal: the main window is disabled until the dialog closes.
    unsafe {
        EnableWindow(owner, 0);
        ShowWindow(hwnd, SW_SHOW);
        SetFocus(ok);
        let mut msg: MSG = std::mem::zeroed();
        while !dialog.done.get() {
            let status = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
            if status <= 0 {
                // WM_QUIT: pass it on to the main loop once the dialog is gone.
                PostQuitMessage(msg.wParam as i32);
                break;
            }
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // Re-enable the owner first, or Windows activates some other application.
        EnableWindow(owner, 1);
        SetActiveWindow(owner);
        DestroyWindow(hwnd);
    }
    dialog.applied.get()
}
