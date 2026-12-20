//! System memory figures and the installed-memory facts read from SMBIOS.

use windows_sys::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows_sys::Win32::System::SystemInformation::{GetSystemFirmwareTable, GlobalMemoryStatusEx, MEMORYSTATUSEX, RSMB};

use crate::win::bytes::{u16_at, u32_at};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemorySpec {
    pub speed_mtps: u32,
    pub slots_used: u32,
    pub slots_total: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryCounters {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub commit_total_bytes: u64,
    pub commit_limit_bytes: u64,
    pub system_cache_bytes: u64,
    pub paged_pool_bytes: u64,
    pub non_paged_pool_bytes: u64,
    pub process_count: u32,
    pub thread_count: u32,
    pub handle_count: u32,
}

/// Total and available physical memory. The system-wide process, thread and handle counts make
/// [`sample`] about seventy times dearer, so it is only called when they are shown.
pub fn sample_physical() -> (u64, u64) {
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    unsafe { GlobalMemoryStatusEx(&mut status) };
    (status.ullTotalPhys, status.ullAvailPhys)
}

pub fn sample() -> MemoryCounters {
    let (total_bytes, available_bytes) = sample_physical();
    let mut info: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
    info.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
    unsafe { GetPerformanceInfo(&mut info, info.cb) };
    let page = info.PageSize as u64;

    MemoryCounters {
        total_bytes,
        available_bytes,
        commit_total_bytes: info.CommitTotal as u64 * page,
        commit_limit_bytes: info.CommitLimit as u64 * page,
        system_cache_bytes: info.SystemCache as u64 * page,
        paged_pool_bytes: info.KernelPaged as u64 * page,
        non_paged_pool_bytes: info.KernelNonpaged as u64 * page,
        process_count: info.ProcessCount,
        thread_count: info.ThreadCount,
        handle_count: info.HandleCount,
    }
}

pub fn read_memory_spec() -> MemorySpec {
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    if size == 0 || size > 16 * 1024 * 1024 {
        return MemorySpec::default();
    }

    let mut raw = vec![0u8; size as usize];
    let written = unsafe { GetSystemFirmwareTable(RSMB, 0, raw.as_mut_ptr(), size) };
    if written == 0 || written > size {
        return MemorySpec::default();
    }

    raw.truncate(written as usize);
    parse_smbios(&raw)
}

/// Walks the raw SMBIOS data (an 8-byte header, then the structure table) and counts the
/// memory devices (type 17).
pub fn parse_smbios(raw: &[u8]) -> MemorySpec {
    let mut spec = MemorySpec::default();
    let Some(table_length) = u32_at(raw, 4) else {
        return spec;
    };
    let end = (8 + table_length as usize).min(raw.len());
    let mut offset = 8usize;

    while offset + 4 <= end {
        let kind = raw[offset];
        let length = raw[offset + 1] as usize;
        if length < 4 || offset + length > end {
            break;
        }

        let structure = &raw[offset..offset + length];
        if kind == 17 {
            spec.slots_total += 1;
            if device_size_mb(structure) > 0 {
                spec.slots_used += 1;
                spec.speed_mtps = spec.speed_mtps.max(device_speed_mtps(structure));
            }
        } else if kind == 127 {
            break;
        }

        // The formatted area is followed by the structure's strings, ended by a double NUL.
        let mut next = offset + length;
        while next + 1 < end && (raw[next] != 0 || raw[next + 1] != 0) {
            next += 1;
        }
        offset = next + 2;
    }

    spec
}

fn device_size_mb(structure: &[u8]) -> u64 {
    let size = u16_at(structure, 0x0C).unwrap_or(0);
    match size {
        0 | 0xFFFF => 0,
        // The real size is in the extended field.
        0x7FFF => u32_at(structure, 0x1C).unwrap_or(0) as u64,
        _ => {
            let value = (size & 0x7FFF) as u64;
            // The top bit switches the unit from megabytes to kilobytes.
            if size & 0x8000 == 0 { value } else { value / 1024 }
        }
    }
}

fn device_speed_mtps(structure: &[u8]) -> u32 {
    let configured = u16_at(structure, 0x20).unwrap_or(0);
    let speed = u16_at(structure, 0x15).unwrap_or(0);
    if configured > 0 { configured as u32 } else { speed as u32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory_device(size: u16, extended: u32, speed: u16, configured: u16) -> Vec<u8> {
        let mut structure = vec![0u8; 0x22];
        structure[0] = 17;
        structure[1] = 0x22;
        structure[0x0C..0x0E].copy_from_slice(&size.to_le_bytes());
        structure[0x15..0x17].copy_from_slice(&speed.to_le_bytes());
        structure[0x1C..0x20].copy_from_slice(&extended.to_le_bytes());
        structure[0x20..0x22].copy_from_slice(&configured.to_le_bytes());
        structure.extend_from_slice(b"DIMM 0\0\0");
        structure
    }

    fn table(structures: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = structures.concat();
        let mut raw = vec![0, 3, 3, 0];
        raw.extend_from_slice(&(body.len() as u32).to_le_bytes());
        raw.extend_from_slice(&body);
        raw
    }

    #[test]
    fn counts_populated_and_empty_slots() {
        let raw = table(&[
            memory_device(16384, 0, 3200, 3600),
            memory_device(0, 0, 0, 0),
            memory_device(0x7FFF, 65536, 4800, 0),
            memory_device(0xFFFF, 0, 0, 0),
            vec![127, 4, 0, 0, 0, 0],
        ]);
        assert_eq!(parse_smbios(&raw), MemorySpec { speed_mtps: 4800, slots_used: 2, slots_total: 4 });
    }

    #[test]
    fn truncated_tables_do_not_panic() {
        let raw = table(&[memory_device(8192, 0, 2400, 2400)]);
        for length in 0..raw.len() {
            let _ = parse_smbios(&raw[..length]);
        }
        assert_eq!(parse_smbios(&[]), MemorySpec::default());
    }

    #[test]
    fn live_counters_are_plausible() {
        let counters = sample();
        assert!(counters.total_bytes > 256 * 1024 * 1024);
        assert!(counters.available_bytes <= counters.total_bytes);
        assert!(counters.commit_limit_bytes >= counters.commit_total_bytes);
        assert!(counters.process_count > 0 && counters.thread_count > 0 && counters.handle_count > 0);
    }
}
