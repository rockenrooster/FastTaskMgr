//! Measurements for development builds (FASTTASKMGR_DEV set). Release runs never write them.

use std::io::Write;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

use ftm_core::settings::{data_dir, dev_instance};

/// A development instance can be told to lay itself out for another display scale
/// (`FASTTASKMGR_DEV_DPI=144` for 150%), to check layouts without changing the system's.
pub fn dpi_override() -> Option<u32> {
    dev_instance()?;
    std::env::var("FASTTASKMGR_DEV_DPI").ok()?.trim().parse().ok().filter(|dpi| (96..=480).contains(dpi))
}

fn ticks(time: FILETIME) -> u64 {
    ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64
}

/// Records how long the first complete frame took from process creation, and the memory
/// in use at that point.
pub fn first_frame() {
    if dev_instance().is_none() {
        return;
    }

    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut now, mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero, zero);
    let mut memory: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    memory.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    unsafe {
        GetSystemTimePreciseAsFileTime(&mut now);
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user);
        GetProcessMemoryInfo(GetCurrentProcess(), (&mut memory as *mut PROCESS_MEMORY_COUNTERS_EX).cast(), memory.cb);
    }

    let line = format!(
        "first_frame_ms={:.1} cpu_ms={:.1} private_kb={} working_set_kb={}\r\n",
        ticks(now).saturating_sub(ticks(created)) as f64 / 10_000.0,
        (ticks(kernel) + ticks(user)) as f64 / 10_000.0,
        memory.PrivateUsage / 1024,
        memory.WorkingSetSize / 1024
    );
    let _ = std::fs::create_dir_all(data_dir());
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(data_dir().join("dev-timing.log")) {
        let _ = file.write_all(line.as_bytes());
    }
}

thread_local! {
    static TIMES: std::cell::RefCell<Vec<(&'static str, u32, std::time::Duration)>> = const { std::cell::RefCell::new(Vec::new()) };
    static WINDOW_START: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| dev_instance().is_some() && std::env::var_os("FASTTASKMGR_DEV_PROFILE").is_some())
}

/// Runs `body`, adding its duration to `label` when profiling a dev build.
pub fn time<R>(label: &'static str, body: impl FnOnce() -> R) -> R {
    if !enabled() {
        return body();
    }
    let started = std::time::Instant::now();
    let result = body();
    let elapsed = started.elapsed();
    TIMES.with(|times| {
        let mut times = times.borrow_mut();
        match times.iter_mut().find(|(known, _, _)| *known == label) {
            Some((_, count, total)) => {
                *count += 1;
                *total += elapsed;
            }
            None => times.push((label, 1, elapsed)),
        }
    });
    result
}

/// Every 10 seconds, writes where the UI thread's time went and starts over.
pub fn report_if_due() {
    if !enabled() {
        return;
    }
    let now = std::time::Instant::now();
    let start = WINDOW_START.with(|start| *start.get().get_or_insert(now));
    if now.duration_since(start).as_secs() < 10 {
        if WINDOW_START.with(|cell| cell.get().is_none()) {
            WINDOW_START.with(|cell| cell.set(Some(now)));
        }
        return;
    }
    let seconds = now.duration_since(start).as_secs_f64();
    WINDOW_START.with(|cell| cell.set(Some(now)));
    let line = TIMES.with(|times| {
        let mut times = times.borrow_mut();
        let line = times
            .iter()
            .map(|(label, count, total)| format!("{label}={:.3}ms/s(n={count})", total.as_secs_f64() * 1000.0 / seconds))
            .collect::<Vec<_>>()
            .join(" ");
        times.clear();
        line
    });
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(data_dir().join("dev-profile.log")) {
        let _ = file.write_all(format!("{line}\r\n").as_bytes());
    }
}
