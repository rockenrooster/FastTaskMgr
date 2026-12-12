//! Rolling graph history: the last two minutes (at the normal speed) of every series.

use std::collections::HashMap;

use super::PerfSample;

pub const HISTORY_LENGTH: usize = 120;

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
    keyed: HashMap<String, Series>,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, sample: &PerfSample) {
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
                self.push_keyed(&member.key, member.active_percent);
            }
        }
        for network in &sample.networks {
            self.push_keyed(&network.key, network.utilization_percent);
        }
        for gpu in &sample.gpus {
            self.push_keyed(&gpu.key, gpu.utilization_percent);
        }
    }

    fn push_keyed(&mut self, key: &str, value: f64) {
        match self.keyed.get_mut(key) {
            Some(series) => series.push(value),
            None => {
                let mut series = Series::default();
                series.push(value);
                self.keyed.insert(key.to_string(), series);
            }
        }
    }

    /// The series behind a tile key ("cpu", "memory", "disk:1", ...).
    pub fn series(&self, key: &str) -> Option<&Series> {
        match key {
            "cpu" => Some(&self.cpu),
            "memory" => Some(&self.memory),
            _ => self.keyed.get(key),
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
}
