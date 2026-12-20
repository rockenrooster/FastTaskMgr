//! CPU utilization (total and per logical processor), topology and the live clock speed.

use std::ptr::null;
use std::sync::Arc;

use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;
use windows_sys::Wdk::System::SystemServices::NtPowerInformation;
use windows_sys::Win32::System::Threading::{GetActiveProcessorCount, GetActiveProcessorGroupCount};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Power::{PROCESSOR_POWER_INFORMATION, ProcessorInformation};
use windows_sys::Win32::System::SystemInformation::{GetLogicalProcessorInformation, RelationCache, RelationProcessorCore, RelationProcessorPackage};
use windows_sys::Win32::System::Threading::{GetSystemTimes, IsProcessorFeaturePresent, PF_VIRT_FIRMWARE_ENABLED};

use crate::proc::logical_processor_count;
use crate::win::bytes::{u8_at, u32_at, u64_at};
use crate::win::registry::{Hive, RegKey, View};

const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: i32 = 8;
const SYSTEM_PROCESSOR_PERFORMANCE_DISTRIBUTION: i32 = 100;
const PROCESSOR_PERFORMANCE_SIZE: usize = 48;
const LOGICAL_PROCESSOR_INFORMATION_SIZE: usize = 32;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformationEx(class: i32, input: *const std::ffi::c_void, input_length: u32, output: *mut std::ffi::c_void, length: u32, returned: *mut u32) -> i32;
}

#[derive(Debug, Clone, PartialEq)]
pub struct CpuInfo {
    pub name: String,
    pub base_speed_ghz: f64,
    pub sockets: u32,
    pub cores: u32,
    pub logical_processors: u32,
    pub virtualization_enabled: bool,
    pub l1_cache_bytes: u64,
    pub l2_cache_bytes: u64,
    pub l3_cache_bytes: u64,
}

#[derive(Clone, Copy, Default)]
struct CoreTimes {
    idle: i64,
    kernel: i64,
    user: i64,
}

pub struct CpuSampler {
    info: Arc<CpuInfo>,
    last_idle: u64,
    last_kernel: u64,
    last_user: u64,
    last_cores: Vec<CoreTimes>,
    core_buffer: Vec<u64>,
    distribution_buffer: Vec<u64>,
    // Hit counts per processor performance state at the previous sample, in visiting order.
    last_hits: Vec<u64>,
    last_speed_percent: Option<f64>,
}

impl Default for CpuSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuSampler {
    pub fn new() -> Self {
        let logical = logical_processor_count() as usize;
        Self {
            info: Arc::new(read_cpu_info()),
            last_idle: 0,
            last_kernel: 0,
            last_user: 0,
            last_cores: Vec::new(),
            core_buffer: vec![0u64; (logical * PROCESSOR_PERFORMANCE_SIZE).div_ceil(8)],
            distribution_buffer: vec![0u64; 2048],
            last_hits: Vec::new(),
            last_speed_percent: None,
        }
    }

    pub fn info(&self) -> &Arc<CpuInfo> {
        &self.info
    }

    /// Total CPU utilization since the previous call, 0 to 100.
    pub fn sample_total(&mut self) -> f64 {
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut idle, mut kernel, mut user) = (zero, zero, zero);
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return 0.0;
        }

        let (idle, kernel, user) = (filetime(idle), filetime(kernel), filetime(user));
        let idle_delta = idle.wrapping_sub(self.last_idle);
        // Kernel time includes idle time.
        let total = kernel.wrapping_sub(self.last_kernel).wrapping_add(user.wrapping_sub(self.last_user));
        let has_previous = self.last_kernel != 0 || self.last_user != 0;
        self.last_idle = idle;
        self.last_kernel = kernel;
        self.last_user = user;
        if !has_previous || total == 0 {
            return 0.0;
        }

        (total.saturating_sub(idle_delta) as f64 / total as f64 * 100.0).clamp(0.0, 100.0)
    }

    /// Utilization of each logical processor since the previous call; returns the total.
    pub fn sample_cores(&mut self, out: &mut Vec<f32>) -> f64 {
        out.clear();
        // The plain call only covers the processor group the calling thread happens to be in.
        let capacity = self.core_buffer.len() * 8;
        let mut filled = 0usize;
        for group in 0..unsafe { GetActiveProcessorGroupCount() } {
            let wanted = unsafe { GetActiveProcessorCount(group) } as usize * PROCESSOR_PERFORMANCE_SIZE;
            let length = wanted.min(capacity - filled);
            let mut returned = 0u32;
            // SAFETY: `filled + length` never exceeds the buffer.
            let status = unsafe {
                NtQuerySystemInformationEx(SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION, (&group as *const u16).cast(), 2, self.core_buffer.as_mut_ptr().cast::<u8>().add(filled).cast(), length as u32, &mut returned)
            };
            if status < 0 {
                break;
            }
            filled += (returned as usize).min(length);
        }
        if filled < PROCESSOR_PERFORMANCE_SIZE {
            return 0.0;
        }

        // SAFETY: the kernel wrote `filled` bytes, clamped to the buffer's size.
        let data = unsafe { std::slice::from_raw_parts(self.core_buffer.as_ptr().cast::<u8>(), filled) };
        let mut current = Vec::with_capacity(data.len() / PROCESSOR_PERFORMANCE_SIZE);
        for entry in data.chunks_exact(PROCESSOR_PERFORMANCE_SIZE) {
            current.push(CoreTimes {
                idle: u64_at(entry, 0).unwrap_or(0) as i64,
                kernel: u64_at(entry, 8).unwrap_or(0) as i64,
                user: u64_at(entry, 16).unwrap_or(0) as i64,
            });
        }

        let (mut idle_sum, mut total_sum) = (0i64, 0i64);
        for (index, now) in current.iter().enumerate() {
            let percent = self.last_cores.get(index).map_or(0.0, |last| {
                let idle = now.idle - last.idle;
                let total = (now.kernel - last.kernel) + (now.user - last.user);
                idle_sum += idle;
                total_sum += total;
                if total <= 0 { 0.0 } else { ((total - idle) as f64 / total as f64 * 100.0).clamp(0.0, 100.0) }
            });
            out.push(percent as f32);
        }

        self.last_cores = current;
        if total_sum <= 0 { 0.0 } else { ((total_sum - idle_sum) as f64 / total_sum as f64 * 100.0).clamp(0.0, 100.0) }
    }

    /// The real clock in GHz, boost included, as Task Manager shows it.
    ///
    /// The kernel keeps a histogram of how long each processor spent at each performance
    /// level (percent of nominal frequency, above 100 when boosting). Averaging the hits
    /// since the previous sample gives the same figure as the "% Processor Performance"
    /// counter without loading the performance-counter library.
    pub fn speed_ghz(&mut self) -> f64 {
        let percent = self.sample_speed_percent().or(self.last_speed_percent);
        if let Some(percent) = percent.filter(|percent| *percent > 0.0) {
            self.last_speed_percent = Some(percent);
            return self.info.base_speed_ghz * percent / 100.0;
        }

        // Before two samples exist: the power API's figure, which stops at base speed.
        let current_mhz = average_current_mhz();
        if current_mhz == 0 { self.info.base_speed_ghz } else { current_mhz as f64 / 1000.0 }
    }

    fn sample_speed_percent(&mut self) -> Option<f64> {
        let capacity = self.distribution_buffer.len() * 8;
        let mut returned = 0u32;
        let status =
            unsafe { NtQuerySystemInformation(SYSTEM_PROCESSOR_PERFORMANCE_DISTRIBUTION, self.distribution_buffer.as_mut_ptr().cast(), capacity as u32, &mut returned) };
        if status < 0 {
            if returned as usize > capacity {
                // Many processors with many performance states; fits from the next sample on.
                self.distribution_buffer = vec![0u64; returned as usize / 4];
            }
            return None;
        }

        // SAFETY: clamped to the buffer's size.
        let data = unsafe { std::slice::from_raw_parts(self.distribution_buffer.as_ptr().cast::<u8>(), (returned as usize).min(capacity)) };
        // ProcessorCount, then one offset per processor to its state distribution:
        // ProcessorNumber, StateCount, then { Hits: u64, PercentFrequency: u8 } per state.
        let processor_count = u32_at(data, 0)? as usize;
        let mut hits = Vec::with_capacity(self.last_hits.len());
        let mut frequencies = Vec::with_capacity(self.last_hits.len());
        for processor in 0..processor_count {
            let offset = u32_at(data, 4 + processor * 4)? as usize;
            let state_count = u32_at(data, offset.checked_add(4)?)? as usize;
            for state in 0..state_count {
                let entry = offset.checked_add(8 + state * 16)?;
                hits.push(u64_at(data, entry)?);
                frequencies.push(u8_at(data, entry + 8)?);
            }
        }

        let mut result = None;
        if hits.len() == self.last_hits.len() {
            let mut total = 0u64;
            let mut weighted = 0u64;
            for index in 0..hits.len() {
                let delta = hits[index].saturating_sub(self.last_hits[index]);
                total += delta;
                weighted += delta * frequencies[index] as u64;
            }
            if total > 0 {
                result = Some(weighted as f64 / total as f64);
            }
        }

        self.last_hits = hits;
        result
    }
}

fn filetime(time: FILETIME) -> u64 {
    ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64
}

fn read_cpu_info() -> CpuInfo {
    let logical = logical_processor_count();
    let mut sockets = 0u32;
    let mut cores = 0u32;
    let mut caches = [0u64; 4];

    let mut length = 0u32;
    unsafe { GetLogicalProcessorInformation(std::ptr::null_mut(), &mut length) };
    if length > 0 {
        let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
        if unsafe { GetLogicalProcessorInformation(buffer.as_mut_ptr().cast(), &mut length) } != 0 {
            // SAFETY: the system wrote `length` bytes, clamped to the buffer's size.
            let data = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), (length as usize).min(buffer.len() * 8)) };
            for entry in data.chunks_exact(LOGICAL_PROCESSOR_INFORMATION_SIZE) {
                // ProcessorMask (8), Relationship (4), padding (4), then a 16-byte union.
                let relationship = u32_at(entry, 8).unwrap_or(u32::MAX) as i32;
                if relationship == RelationProcessorPackage {
                    sockets += 1;
                } else if relationship == RelationProcessorCore {
                    cores += 1;
                } else if relationship == RelationCache {
                    // CACHE_DESCRIPTOR: Level (1), Associativity (1), LineSize (2), Size (4).
                    let level = entry[16] as usize;
                    if (1..=3).contains(&level) {
                        caches[level] += u32_at(entry, 20).unwrap_or(0) as u64;
                    }
                }
            }
        }
    }

    let mut max_mhz = power_information().first().map_or(0, |info| info.MaxMhz);
    let key = RegKey::open(Hive::LocalMachine, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", View::Default, false);
    if max_mhz == 0 {
        max_mhz = key.as_ref().and_then(|key| key.get_u32("~MHz")).unwrap_or(0);
    }
    let name = key.and_then(|key| key.get_string("ProcessorNameString")).map(|name| name.trim().to_string()).filter(|name| !name.is_empty());

    CpuInfo {
        name: name.unwrap_or_else(|| "CPU".into()),
        base_speed_ghz: max_mhz as f64 / 1000.0,
        sockets: sockets.max(1),
        cores: cores.max(1),
        logical_processors: logical,
        virtualization_enabled: unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) } != 0,
        l1_cache_bytes: caches[1],
        l2_cache_bytes: caches[2],
        l3_cache_bytes: caches[3],
    }
}

fn power_information() -> Vec<PROCESSOR_POWER_INFORMATION> {
    let count = logical_processor_count() as usize;
    // Only the calling thread's processor group is filled in; the rest stays zero (not running).
    let mut info = vec![PROCESSOR_POWER_INFORMATION::default(); count];
    let size = (count * size_of::<PROCESSOR_POWER_INFORMATION>()) as u32;
    // CallNtPowerInformation is a wrapper around this that lives in two more DLLs.
    let status = unsafe { NtPowerInformation(ProcessorInformation, null(), 0, info.as_mut_ptr().cast(), size) };
    if status != 0 {
        return Vec::new();
    }

    info
}

fn average_current_mhz() -> u32 {
    let info = power_information();
    let (total, samples) = info.iter().filter(|entry| entry.CurrentMhz > 0).fold((0u64, 0u64), |(total, samples), entry| (total + entry.CurrentMhz as u64, samples + 1));
    if samples == 0 { 0 } else { (total / samples) as u32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_info_is_plausible() {
        let info = read_cpu_info();
        assert!(!info.name.is_empty());
        assert!(info.base_speed_ghz > 0.5 && info.base_speed_ghz < 10.0, "{}", info.base_speed_ghz);
        assert!(info.logical_processors >= info.cores && info.cores >= info.sockets);
        assert!(info.l1_cache_bytes > 0 && info.l2_cache_bytes > 0);
    }

    #[test]
    fn utilization_and_speed_stay_in_range() {
        let mut sampler = CpuSampler::new();
        let mut cores = Vec::new();
        assert_eq!(sampler.sample_cores(&mut cores), 0.0);
        let _ = sampler.sample_total();
        let first_speed = sampler.speed_ghz();
        assert!(first_speed > 0.0);
        std::thread::sleep(std::time::Duration::from_millis(250));
        let (system, total) = (sampler.sample_total(), sampler.sample_cores(&mut cores));
        assert!((0.0..=100.0).contains(&total) && (system - total).abs() < 5.0, "{system} {total}");
        assert_eq!(cores.len(), sampler.info().logical_processors as usize);
        assert!(cores.iter().all(|value| (0.0..=100.0).contains(value)));
        let speed = sampler.speed_ghz();
        assert!(speed > 0.2 && speed < 10.0, "{speed}");
    }
}
