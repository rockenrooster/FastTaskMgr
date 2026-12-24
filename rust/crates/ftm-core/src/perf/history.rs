//! Rolling graph history: the last two minutes (at the normal speed) of every series.

use std::collections::HashMap;

use super::PerfSample;

pub const HISTORY_LENGTH: usize = 120;
/// Samples a device can be missing from before its history is dropped. Disk numbers and
/// adapters come back, and the next holder of a key must not inherit an old graph.
const KEPT_WITHOUT_DEVICE: u64 = 5;

/// A fixed ring of the newest [`HISTORY_LENGTH`] values, each 0 to 100.
#[derive(Clone)]
pub struct Series {
    values: [f32; HISTORY_LENGTH],
    length: usize,
    next: usize,
}

impl Default for Series {
    fn default() -> Self {
        Self { values: [0.0; HISTORY_LENGTH], length: 0, next: 0 }
    }
}

impl Series {
    pub fn push(&mut self, value: f64) {
        self.values[self.next] = if value.is_finite() { value.clamp(0.0, 100.0) as f32 } else { 0.0 };
        self.next = (self.next + 1) % HISTORY_LENGTH;
        self.length = (self.length + 1).min(HISTORY_LENGTH);
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = f32> + '_ {
        let start = (self.next + HISTORY_LENGTH - self.length) % HISTORY_LENGTH;
        (0..self.length).map(move |offset| self.values[(start + offset) % HISTORY_LENGTH])
    }

    /// Copies the values, oldest first, into `out` (cleared first).
    pub fn copy_to(&self, out: &mut Vec<f32>) {
        out.clear();
        out.extend(self.iter());
    }
}

#[derive(Default)]
pub struct History {
    cpu: Series,
    memory: Series,
    cores: Vec<Series>,
    // Disks, network adapters and GPUs, by the same key their tiles use.
    // With the sample that last had the device.
    keyed: HashMap<String, (Series, u64)>,
    samples: u64,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, sample: &PerfSample) {
        self.samples += 1;
        self.cpu.push(sample.cpu_percent);
        if self.cores.len() < sample.cpu_core_percents.len() {
            self.cores.resize_with(sample.cpu_core_percents.len(), Series::default);
        }
        for (series, value) in self.cores.iter_mut().zip(&sample.cpu_core_percents) {
            series.push(*value as f64);
        }

        self.memory.push(sample.memory_percent());
        for disk in &sample.disks {
            self.push_keyed(&disk.key, disk.active_percent);
            for member in &disk.members {
                // A member with a drive letter has a tile of its own, which records it.
                if !sample.disks.iter().any(|disk| disk.key == member.key) {
                    self.push_keyed(&member.key, member.active_percent);
                }
            }
        }
        for network in &sample.networks {
            self.push_keyed(&network.key, network.utilization_percent);
        }
        for gpu in &sample.gpus {
            self.push_keyed(&gpu.key, gpu.utilization_percent);
        }
        let oldest = self.samples.saturating_sub(KEPT_WITHOUT_DEVICE);
        self.keyed.retain(|_, (_, last)| *last >= oldest);
    }

    fn push_keyed(&mut self, key: &str, value: f64) {
        match self.keyed.get_mut(key) {
            Some((series, last)) => {
                series.push(value);
                *last = self.samples;
            }
            None => {
                let mut series = Series::default();
                series.push(value);
                self.keyed.insert(key.to_string(), (series, self.samples));
            }
        }
    }

    /// The series behind a tile key ("cpu", "memory", "disk:1", ...).
    pub fn series(&self, key: &str) -> Option<&Series> {
        match key {
            "cpu" => Some(&self.cpu),
            "memory" => Some(&self.memory),
            _ => self.keyed.get(key).map(|(series, _)| series),
        }
    }

    pub fn core(&self, index: usize) -> Option<&Series> {
        self.cores.get(index)
    }

    pub fn core_count(&self) -> usize {
        self.cores.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_newest_values_in_order() {
        let mut series = Series::default();
        assert!(series.is_empty());
        for value in 0..(HISTORY_LENGTH + 30) {
            series.push((value % 101) as f64);
        }
        assert_eq!(series.len(), HISTORY_LENGTH);
        let values: Vec<f32> = series.iter().collect();
        assert_eq!(values[0], 30.0);
        assert_eq!(*values.last().expect("last"), ((HISTORY_LENGTH + 29) % 101) as f32);
        assert!(values.windows(2).all(|pair| pair[1] == pair[0] + 1.0 || pair[1] == 0.0));
    }

    #[test]
    fn clamps_out_of_range_and_bad_values() {
        let mut series = Series::default();
        series.push(-5.0);
        series.push(250.0);
        series.push(f64::NAN);
        assert_eq!(series.iter().collect::<Vec<_>>(), [0.0, 100.0, 0.0]);
    }

    #[test]
    fn a_device_that_is_gone_leaves_no_history_for_the_next_one() {
        let sample = |disks: &[&str]| PerfSample {
            repeated: false,
            disks_pending: false,
            cpu_percent: 0.0,
            cpu_core_percents: Vec::new(),
            cpu_info: std::sync::Arc::new(super::super::CpuInfo {
                name: String::new(),
                base_speed_ghz: 0.0,
                sockets: 1,
                cores: 1,
                logical_processors: 1,
                virtualization_enabled: false,
                l1_cache_bytes: 0,
                l2_cache_bytes: 0,
                l3_cache_bytes: 0,
            }),
            cpu_speed_ghz: 0.0,
            total_memory_bytes: 0,
            available_memory_bytes: 0,
            commit_total_bytes: 0,
            commit_limit_bytes: 0,
            system_cache_bytes: 0,
            memory_details: Default::default(),
            process_count: 0,
            thread_count: 0,
            handle_count: 0,
            uptime_ms: 0,
            disks: disks.iter().map(|key| super::super::DiskSample { key: (*key).into(), active_percent: 80.0, ..Default::default() }).collect(),
            networks: Vec::new(),
            gpus: Vec::new(),
            gpu_processes: None,
        };
        let mut history = History::new();
        for _ in 0..30 {
            history.record(&sample(&["disk:0", "disk:3"]));
        }
        // One missed reading is not a removal.
        history.record(&sample(&["disk:0"]));
        history.record(&sample(&["disk:0", "disk:3"]));
        assert_eq!(history.series("disk:3").map(Series::len), Some(31));
        for _ in 0..60 {
            history.record(&sample(&["disk:0"]));
        }
        // Another drive gets the number.
        history.record(&sample(&["disk:0", "disk:3"]));
        assert_eq!(history.series("disk:3").map(Series::len), Some(1));
        assert_eq!(history.series("disk:0").map(Series::len), Some(93));

        // A pool member with a drive letter is in the sample twice, but recorded once.
        let mut pool = sample(&["disk:6", "disk:4"]);
        pool.disks[0].members = sample(&["disk:3", "disk:4"]).disks;
        let mut history = History::new();
        history.record(&pool);
        history.record(&pool);
        for key in ["disk:3", "disk:4", "disk:6"] {
            assert_eq!(history.series(key).map(Series::len), Some(2), "{key}");
        }
    }
}
