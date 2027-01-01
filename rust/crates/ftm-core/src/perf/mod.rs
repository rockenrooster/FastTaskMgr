//! System performance sampling. One [`PerfSampler::sample`] costs a millisecond or two and
//! loads no performance-counter library, so it runs from startup, whichever page is shown, to
//! keep the graph history current.

pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod history;
pub mod memory;
pub mod net;
pub mod sensors;
pub mod storage_health;

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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
    /// "net:connection name", for an adapter that exists in software only. Hyper-V and WSL make
    /// theirs anew at every start of Windows, with another GUID but the same name.
    pub name_key: Option<String>,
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
    /// Which graphics card; `None` when the sample is about the whole system.
    pub luid: Option<u64>,
    pub name: String,
    pub description: String,
    pub utilization_percent: f64,
    pub dedicated_memory_bytes: i64,
    pub dedicated_memory_total_bytes: i64,
    pub shared_memory_bytes: i64,
}

#[derive(Debug, Clone)]
pub struct PerfSample {
    /// Taken so soon after the last one that its rates are the last one's: not for the history.
    pub repeated: bool,
    /// Which disks there are is still being read for the first time.
    pub disks_pending: bool,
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
    /// The processes that use the GPU, with the utilization of the engine each uses most; `None`
    /// when Windows does not tell.
    pub gpu_processes: Option<Vec<(u32, f64)>>,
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

/// The kernel's CPU times advance in steps of 15.6 ms, so rates over less time than this are
/// noise.
const MIN_INTERVAL: Duration = Duration::from_millis(250);

/// How much of a sample anything will show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Detail {
    /// The Performance page is not on screen: only what its graphs are drawn from is fresh. The
    /// figures nothing else shows keep their last values; reading them is a third of the cost.
    History,
    #[default]
    Full,
}

pub struct PerfSampler {
    cpu: cpu::CpuSampler,
    memory_spec: memory::MemorySpec,
    disks: disk::DiskSampler,
    networks: net::NetSampler,
    gpu: gpu::GpuSampler,
    gpu_info: Option<gpu::GpuInfo>,
    gpu_opening: Option<JoinHandle<(gpu::GpuSampler, Option<gpu::GpuInfo>)>>,
    last: Option<(Instant, PerfSample)>,
    /// Whether that one had the figures only the Performance page shows.
    last_detailed: bool,
}

impl Default for PerfSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl PerfSampler {
    pub fn new() -> Self {
        // The first use of the performance counters costs about 10 ms in the system's library, as
        // much as the rest of the first sample, so it runs beside it.
        let open = || {
            let mut gpu = gpu::GpuSampler::new();
            gpu.open();
            (gpu, gpu::read_gpu_info())
        };
        let gpu_opening = std::thread::Builder::new().name("gpu-open".into()).spawn(open).ok();
        Self {
            cpu: cpu::CpuSampler::new(),
            memory_spec: memory::read_memory_spec(),
            disks: disk::DiskSampler::new(),
            networks: net::NetSampler::new(),
            gpu: gpu::GpuSampler::new(),
            gpu_info: if gpu_opening.is_none() { gpu::read_gpu_info() } else { None },
            gpu_opening,
            last: None,
            last_detailed: false,
        }
    }

    pub fn cpu_info(&self) -> &Arc<CpuInfo> {
        self.cpu.info()
    }

    pub fn sample(&mut self, detail: Detail) -> PerfSample {
        let detailed = detail == Detail::Full || self.last.is_none();
        let (at, mut sample) = match self.last.take() {
            // A refresh on demand right after a timed one.
            Some((at, last)) if at.elapsed() < MIN_INTERVAL => (at, PerfSample { repeated: true, ..last }),
            last => (Instant::now(), self.measure(detailed, last.map(|(_, sample)| sample))),
        };
        if detailed {
            if !(sample.repeated && self.last_detailed) {
                // An average since it was last read: over a while, just after the page was opened.
                sample.cpu_speed_ghz = self.cpu.speed_ghz();
            }
            self.add_details(&mut sample);
        }
        self.last_detailed = detailed;
        sample.uptime_ms = unsafe { GetTickCount64() };
        self.last = Some((at, sample.clone()));
        sample
    }

    /// Everything the graph history needs. The other figures are repeated from `last`.
    fn measure(&mut self, detailed: bool, last: Option<PerfSample>) -> PerfSample {
        let mut cpu_core_percents = Vec::new();
        let cpu_percent = self.cpu.sample_cores(&mut cpu_core_percents);
        let (total_memory_bytes, available_memory_bytes) = memory::sample_physical();
        let disks = self.disks.sample(detailed);
        let networks = self.networks.sample();
        let mut gpus = self.sample_gpus();
        for gpu in &mut gpus {
            if let Some(last) = last.as_ref().and_then(|last| last.gpus.iter().find(|last| last.luid == gpu.luid)) {
                (gpu.dedicated_memory_bytes, gpu.shared_memory_bytes) = (last.dedicated_memory_bytes, last.shared_memory_bytes);
            }
        }

        PerfSample {
            repeated: false,
            disks_pending: self.disks.layout_pending(),
            cpu_percent,
            cpu_core_percents,
            cpu_info: Arc::clone(self.cpu.info()),
            cpu_speed_ghz: last.as_ref().map_or(0.0, |last| last.cpu_speed_ghz),
            total_memory_bytes,
            available_memory_bytes,
            commit_total_bytes: last.as_ref().map_or(0, |last| last.commit_total_bytes),
            commit_limit_bytes: last.as_ref().map_or(0, |last| last.commit_limit_bytes),
            system_cache_bytes: last.as_ref().map_or(0, |last| last.system_cache_bytes),
            memory_details: last.as_ref().map_or_else(MemoryDetails::default, |last| last.memory_details),
            process_count: last.as_ref().map_or(0, |last| last.process_count),
            thread_count: last.as_ref().map_or(0, |last| last.thread_count),
            handle_count: last.as_ref().map_or(0, |last| last.handle_count),
            uptime_ms: 0,
            disks,
            networks,
            gpus,
            gpu_processes: self.gpu.processes().map(<[_]>::to_vec),
        }
    }

    /// The figures only the Performance page shows.
    fn add_details(&mut self, sample: &mut PerfSample) {
        let counters = memory::sample();
        sample.total_memory_bytes = counters.total_bytes;
        sample.available_memory_bytes = counters.available_bytes;
        sample.commit_total_bytes = counters.commit_total_bytes;
        sample.commit_limit_bytes = counters.commit_limit_bytes;
        sample.system_cache_bytes = counters.system_cache_bytes;
        sample.memory_details = MemoryDetails {
            paged_pool_bytes: counters.paged_pool_bytes,
            non_paged_pool_bytes: counters.non_paged_pool_bytes,
            compressed_bytes: None,
            speed_mtps: self.memory_spec.speed_mtps,
            slots_used: self.memory_spec.slots_used,
            slots_total: self.memory_spec.slots_total,
        };
        sample.process_count = counters.process_count;
        sample.thread_count = counters.thread_count;
        sample.handle_count = counters.handle_count;
        for gpu in &mut sample.gpus {
            (gpu.dedicated_memory_bytes, gpu.shared_memory_bytes) = self.gpu.memory(gpu.luid);
        }
    }

    // One tile for each graphics card, showing its busiest engine type.
    fn sample_gpus(&mut self) -> Vec<GpuSample> {
        if let Some(Ok((gpu, info))) = self.gpu_opening.take().map(JoinHandle::join) {
            self.gpu = gpu;
            self.gpu_info = info;
        }
        let has_engines = self.gpu.sample();
        let sample = |index: usize, luid: Option<u64>, info: Option<&gpu::GpuInfo>| GpuSample {
            key: format!("gpu:{index}"),
            luid,
            name: info.filter(|info| !info.name.is_empty()).map_or_else(|| format!("GPU {index}"), |info| info.name.clone()),
            description: if has_engines { "Windows GPU counters".into() } else { "Adapter info only".into() },
            utilization_percent: self.gpu.busiest_percent(luid),
            dedicated_memory_bytes: 0,
            dedicated_memory_total_bytes: info.map_or(0, |info| info.dedicated_memory_total_bytes),
            shared_memory_bytes: 0,
        };

        let mut gpus: Vec<GpuSample> = self.gpu.cards().enumerate().map(|(index, card)| sample(index, Some(card.luid), Some(&card.info))).collect();
        if gpus.is_empty() && (has_engines || self.gpu_info.is_some()) {
            // No graphics card, as in many virtual machines: one tile for whatever there is.
            gpus.push(sample(0, None, self.gpu_info.as_ref()));
        }
        gpus
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_sample_is_coherent_and_feeds_history() {
        let mut sampler = PerfSampler::new();
        let mut history = History::new();
        history.record(&sampler.sample(Detail::Full));
        std::thread::sleep(std::time::Duration::from_millis(260));
        let sample = sampler.sample(Detail::Full);
        history.record(&sample);

        assert!(sample.total_memory_bytes > 0);
        assert!((0.0..=100.0).contains(&sample.memory_percent()));
        assert!((0.0..=100.0).contains(&sample.cpu_percent));
        assert!(sample.uptime_ms > 0 && sample.cpu_speed_ghz > 0.0);
        assert_eq!(history.series("cpu").map(Series::len), Some(2));
        assert_eq!(history.series("memory").map(Series::len), Some(2));
        assert_eq!(history.core_count(), sample.cpu_core_percents.len());
        for disk in &sample.disks {
            assert_eq!(history.series(&disk.key).map(Series::len), Some(2), "{}", disk.key);
        }
        assert!(history.series("no-such-series").is_none());

        // Without the Performance page the graphs stay current; its other figures are repeated.
        std::thread::sleep(std::time::Duration::from_millis(260));
        let cheap = sampler.sample(Detail::History);
        assert!(!cheap.repeated && cheap.cpu_speed_ghz == sample.cpu_speed_ghz);
        history.record(&cheap);
        assert_eq!(history.series("cpu").map(Series::len), Some(3));
        assert_eq!((cheap.handle_count, cheap.commit_total_bytes), (sample.handle_count, sample.commit_total_bytes));
        let gpu_memory = |sample: &PerfSample| sample.gpus.iter().map(|gpu| (gpu.key.clone(), gpu.luid, gpu.dedicated_memory_bytes)).collect::<Vec<_>>();
        assert_eq!(gpu_memory(&cheap), gpu_memory(&sample));
        assert_eq!((cheap.disks.len(), cheap.networks.len(), cheap.cpu_core_percents.len()), (sample.disks.len(), sample.networks.len(), sample.cpu_core_percents.len()));

        // A refresh right after it has no time to measure rates over, but gets the other figures.
        let refresh = sampler.sample(Detail::Full);
        assert!(refresh.repeated && refresh.cpu_percent == cheap.cpu_percent && refresh.cpu_core_percents == cheap.cpu_core_percents);
        assert!(refresh.process_count > 0 && refresh.memory_details.slots_total == sample.memory_details.slots_total);
    }
}
