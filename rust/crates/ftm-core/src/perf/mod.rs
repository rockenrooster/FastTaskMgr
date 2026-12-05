//! System performance sampling. One [`PerfSampler::sample`] costs well under a millisecond
//! and loads no performance-counter library, so it runs from startup, whichever page is
//! shown, to keep the graph history current.

pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod history;
pub mod memory;
pub mod net;
pub mod sensors;
pub mod storage_health;

use std::sync::Arc;

use windows_sys::Win32::System::SystemInformation::GetTickCount64;

pub use cpu::CpuInfo;
pub use history::{HISTORY_LENGTH, History, Series};
pub use sensors::{HardwareReadings, Sensors};
pub use storage_health::StorageHealth;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MemoryDetails {
    pub paged_pool_bytes: u64,
    pub non_paged_pool_bytes: u64,
    /// Not available without elevation; shown as "Unavailable".
    pub compressed_bytes: Option<u64>,
    pub speed_mtps: u32,
    pub slots_used: u32,
    pub slots_total: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiskSample {
    /// "disk:N", the physical disk number. Also the history and hidden-tile key.
    pub key: String,
    pub name: String,
    /// Model and file systems.
    pub kind: String,
    pub active_percent: f64,
    pub read_bytes_per_second: f64,
    pub write_bytes_per_second: f64,
    pub used_bytes: i64,
    pub free_bytes: i64,
    pub total_bytes: i64,
    pub disk_index: u32,
    /// Member disks, when this tile is a drive pool.
    pub members: Vec<DiskSample>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NetSample {
    /// "net:{adapter GUID}"
    pub key: String,
    /// "Wi-Fi" or "Ethernet".
    pub name: String,
    /// The connection's friendly name.
    pub description: String,
    pub ip_address: String,
    pub link_speed_bits_per_second: i64,
    pub send_bytes_per_second: f64,
    pub receive_bytes_per_second: f64,
    pub utilization_percent: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuSample {
    pub key: String,
    pub name: String,
    pub description: String,
    pub utilization_percent: f64,
    pub dedicated_memory_bytes: i64,
    pub dedicated_memory_total_bytes: i64,
    pub shared_memory_bytes: i64,
}

#[derive(Debug, Clone)]
pub struct PerfSample {
    pub cpu_percent: f64,
    pub cpu_core_percents: Vec<f32>,
    pub cpu_info: Arc<CpuInfo>,
    pub cpu_speed_ghz: f64,
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    pub commit_total_bytes: u64,
    pub commit_limit_bytes: u64,
    pub system_cache_bytes: u64,
    pub memory_details: MemoryDetails,
    pub process_count: u32,
    pub thread_count: u32,
    pub handle_count: u32,
    pub uptime_ms: u64,
    pub disks: Vec<DiskSample>,
    pub networks: Vec<NetSample>,
    pub gpus: Vec<GpuSample>,
}

impl PerfSample {
    pub fn memory_percent(&self) -> f64 {
        if self.total_memory_bytes == 0 {
            return 0.0;
        }
        self.total_memory_bytes.saturating_sub(self.available_memory_bytes) as f64 / self.total_memory_bytes as f64 * 100.0
    }

    pub fn memory_in_use_bytes(&self) -> u64 {
        self.total_memory_bytes.saturating_sub(self.available_memory_bytes)
    }
}

pub struct PerfSampler {
    cpu: cpu::CpuSampler,
    memory_spec: memory::MemorySpec,
    disks: disk::DiskSampler,
    networks: net::NetSampler,
    gpu: gpu::GpuSampler,
    gpu_info: Option<gpu::GpuInfo>,
}

impl Default for PerfSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl PerfSampler {
    pub fn new() -> Self {
        Self {
            cpu: cpu::CpuSampler::new(),
            memory_spec: memory::read_memory_spec(),
            disks: disk::DiskSampler::new(),
            networks: net::NetSampler::new(),
            gpu: gpu::GpuSampler::new(),
            gpu_info: gpu::read_gpu_info(),
        }
    }

    pub fn cpu_info(&self) -> &Arc<CpuInfo> {
        self.cpu.info()
    }

    pub fn sample(&mut self) -> PerfSample {
        let cpu_percent = self.cpu.sample_total();
        let mut cpu_core_percents = Vec::new();
        self.cpu.sample_cores(&mut cpu_core_percents);
        let cpu_speed_ghz = self.cpu.speed_ghz();
        let counters = memory::sample();

        PerfSample {
            cpu_percent,
            cpu_core_percents,
            cpu_info: Arc::clone(self.cpu.info()),
            cpu_speed_ghz,
            total_memory_bytes: counters.total_bytes,
            available_memory_bytes: counters.available_bytes,
            commit_total_bytes: counters.commit_total_bytes,
            commit_limit_bytes: counters.commit_limit_bytes,
            system_cache_bytes: counters.system_cache_bytes,
            memory_details: MemoryDetails {
                paged_pool_bytes: counters.paged_pool_bytes,
                non_paged_pool_bytes: counters.non_paged_pool_bytes,
                compressed_bytes: None,
                speed_mtps: self.memory_spec.speed_mtps,
                slots_used: self.memory_spec.slots_used,
                slots_total: self.memory_spec.slots_total,
            },
            process_count: counters.process_count,
            thread_count: counters.thread_count,
            handle_count: counters.handle_count,
            uptime_ms: unsafe { GetTickCount64() },
            disks: self.disks.sample(),
            networks: self.networks.sample(),
            gpus: self.sample_gpus(),
        }
    }

    // One tile for the system, showing the busiest engine type, like the previous builds.
    fn sample_gpus(&mut self) -> Vec<GpuSample> {
        let reading = self.gpu.sample();
        if reading.is_none() && self.gpu_info.is_none() {
            return Vec::new();
        }

        let reading_or_default = reading.unwrap_or_default();
        vec![GpuSample {
            key: "gpu:0".into(),
            name: self.gpu_info.as_ref().map_or_else(|| "GPU 0".to_string(), |info| info.name.clone()),
            description: if reading.is_some() { "Windows GPU counters".into() } else { "Adapter info only".into() },
            utilization_percent: reading_or_default.busiest_percent,
            dedicated_memory_bytes: reading_or_default.dedicated_bytes,
            dedicated_memory_total_bytes: self.gpu_info.as_ref().map_or(0, |info| info.dedicated_memory_total_bytes),
            shared_memory_bytes: reading_or_default.shared_bytes,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_sample_is_coherent_and_feeds_history() {
        let mut sampler = PerfSampler::new();
        let mut history = History::new();
        history.record(&sampler.sample());
        std::thread::sleep(std::time::Duration::from_millis(250));
        let sample = sampler.sample();
        history.record(&sample);

        assert!(sample.total_memory_bytes > 0);
        assert!((0.0..=100.0).contains(&sample.memory_percent()));
        assert!((0.0..=100.0).contains(&sample.cpu_percent));
        assert!(sample.uptime_ms > 0);
        assert_eq!(history.series("cpu").map(Series::len), Some(2));
        assert_eq!(history.series("memory").map(Series::len), Some(2));
        assert_eq!(history.core_count(), sample.cpu_core_percents.len());
        for disk in &sample.disks {
            assert_eq!(history.series(&disk.key).map(Series::len), Some(2), "{}", disk.key);
        }
        assert!(history.series("no-such-series").is_none());
    }
}
