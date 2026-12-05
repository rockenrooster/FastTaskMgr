//! Measurements for development builds (FASTTASKMGR_DEV set). Release runs never write them.

use std::io::Write;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

use ftm_core::settings::{data_dir, dev_instance};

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
