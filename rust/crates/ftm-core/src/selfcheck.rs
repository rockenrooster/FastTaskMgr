//! `FastTaskMgrRust.exe --self-check`: exercises the data layer against the live system and
//! reports through the exit code (0 = healthy). Used by CI and after packaging.

use std::time::Duration;

use crate::perf::gpu::busiest_engine_percent;
use crate::perf::storage_health::{parse_ata_statistic, parse_nvme_health_log};
use crate::perf::{Detail, PerfSampler};
use crate::proc::{ProcessSampler, SampleOptions};
use crate::services::ServiceRepository;
use crate::startup::StartupRepository;
use crate::update::crypto;

/// Each check by name, so a failure can be reported precisely.
pub fn checks() -> Vec<(&'static str, bool)> {
    vec![
        ("process snapshot", process_snapshot_check()),
        ("performance sample", PerfSampler::new().sample(Detail::Full).total_memory_bytes > 0),
        ("update trust", crypto::self_test()),
        ("gpu engine aggregation", gpu_engine_aggregation_check()),
        ("storage health parsing", storage_health_parsing_check()),
        ("services", !ServiceRepository::new().list().is_empty()),
        ("startup apps", {
            let _ = StartupRepository::new().list();
            true
        }),
    ]
}

pub fn run() -> i32 {
    if checks().iter().all(|(_, passed)| *passed) { 0 } else { 1 }
}

fn process_snapshot_check() -> bool {
    let mut sampler = ProcessSampler::new();
    let mut rows = Vec::new();
    let options = SampleOptions { resolve: true, details: true };
    sampler.sample(options, &mut rows);
    std::thread::sleep(Duration::from_millis(500));
    sampler.sample(options, &mut rows);

    let me = std::process::id();
    let Some(mine) = rows.iter().find(|row| row.pid == me) else {
        return false;
    };
    // Private working set: a fresh process holds only a few MB, but KB or page counts would fail.
    mine.memory > 512 * 1024
        && mine.thread_count > 0
        && mine.identity.path().is_some_and(|path| !path.is_empty())
        && mine.identity.user().is_some_and(|user| !user.is_empty())
        && !mine.identity.command_line().is_empty()
        && rows.iter().all(|row| (0.0..=100.0).contains(&row.cpu_percent))
}

fn gpu_engine_aggregation_check() -> bool {
    busiest_engine_percent([
        ("pid_1_luid_0_phys_0_eng_0_engtype_3D", 12.0),
        ("pid_2_luid_0_phys_0_eng_0_engtype_3D", 8.0),
        ("pid_3_luid_0_phys_0_eng_1_engtype_Compute_0", 55.0),
        ("pid_4_luid_0_phys_0_eng_2_engtype_Copy", -10.0),
    ]) == 55.0
}

fn storage_health_parsing_check() -> bool {
    let mut nvme_log = vec![0u8; 512];
    nvme_log[1] = (332 & 0xFF) as u8; // 332 K, little endian
    nvme_log[2] = (332 >> 8) as u8;
    nvme_log[5] = 23; // percentage used
    let health = parse_nvme_health_log(&nvme_log);
    nvme_log[5] = 120; // past rated endurance
    let mut ata_page = vec![0u8; 512];
    ata_page[8..16].copy_from_slice(&0xC000_0000_0000_0029u64.to_le_bytes()); // supported, valid, 41

    health.temperature_celsius.is_some_and(|celsius| (celsius - 58.85).abs() < 0.01)
        && health.life_remaining_percent == Some(77)
        && parse_nvme_health_log(&nvme_log).life_remaining_percent == Some(0)
        && parse_nvme_health_log(&vec![0u8; 512]).temperature_celsius.is_none()
        && parse_ata_statistic(&ata_page, 8) == Some(41)
        && parse_ata_statistic(&vec![0u8; 512], 8).is_none()
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_check_passes_on_this_machine() {
        for (name, passed) in super::checks() {
            assert!(passed, "self-check failed: {name}");
        }
    }
}
