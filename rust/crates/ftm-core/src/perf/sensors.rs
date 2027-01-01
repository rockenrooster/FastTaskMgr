//! Temperatures and SSD health, read on their own background thread and only while
//! something shows them. Nothing here runs at startup, and a slow or stuck drive can never
//! delay a performance sample or the UI: readings simply arrive when they are ready.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::disk::MAX_DISK_INDEX;
use super::gpu::query_temperatures_celsius;
use super::storage_health::{self, StorageHealth};
use crate::win::perflib::{PerfQuery, THERMAL_ZONE_TEMPERATURE};

const TEMPERATURE_INTERVAL: Duration = Duration::from_secs(2);
// Each read is a command to the drive, and temperatures move slowly.
const DISK_INTERVAL: Duration = Duration::from_secs(10);

/// What the sensors reported so far. The `*_read` flags tell "not read yet" from "not available".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HardwareReadings {
    pub temperatures_read: bool,
    pub cpu_temperature_celsius: Option<f64>,
    /// By the LUID of the graphics card.
    pub gpu_temperatures_celsius: BTreeMap<u64, f64>,
    pub disks_read: bool,
    pub disks: BTreeMap<u32, StorageHealth>,
}

#[derive(Default)]
struct Control {
    active: bool,
    continuous: bool,
    /// Bumped on every change, so the loop can tell a new request from the one it serves.
    epoch: u64,
}

struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
    latest: Mutex<Arc<HardwareReadings>>,
    on_update: Mutex<Option<Box<dyn Fn() + Send>>>,
    started: AtomicBool,
}

pub struct Sensors {
    shared: Arc<Shared>,
}

impl Default for Sensors {
    fn default() -> Self {
        Self::new()
    }
}

impl Sensors {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                control: Mutex::new(Control::default()),
                wake: Condvar::new(),
                latest: Mutex::new(Arc::new(HardwareReadings::default())),
                on_update: Mutex::new(None),
                started: AtomicBool::new(false),
            }),
        }
    }

    /// Called on the sensor thread whenever a reading changes.
    pub fn set_update_callback(&self, callback: impl Fn() + Send + 'static) {
        if let Ok(mut slot) = self.shared.on_update.lock() {
            *slot = Some(Box::new(callback));
        }
    }

    pub fn latest(&self) -> Arc<HardwareReadings> {
        self.shared.latest.lock().map(|latest| Arc::clone(&latest)).unwrap_or_default()
    }

    /// Starts or stops reading. With `continuous` false, one pass is made and polling then
    /// stops (for paused updates). Readings are kept while stopped, so reopening shows them
    /// at once.
    pub fn set_active(&self, active: bool, continuous: bool) {
        {
            let Ok(mut control) = self.shared.control.lock() else {
                return;
            };
            if control.active == active && control.continuous == continuous {
                return;
            }
            control.active = active;
            control.continuous = continuous;
            control.epoch += 1;
        }
        self.shared.wake.notify_all();

        if active && !self.shared.started.swap(true, Ordering::SeqCst) {
            let shared = Arc::clone(&self.shared);
            // Detached: the loop holds nothing that process exit does not clean up, and
            // exiting must never wait on a stuck drive.
            let _ = std::thread::Builder::new().name("sensors".into()).spawn(move || run(&shared));
        }
    }
}

enum ThermalSource {
    Unprobed,
    /// The thermal zone counter set could not be opened.
    Absent,
    Counters(PerfQuery),
}

fn run(shared: &Shared) {
    let mut thermal = ThermalSource::Unprobed;
    let mut served_once: Option<u64> = None;
    let mut current_epoch = 0u64;
    let mut disks_due = Instant::now();

    loop {
        let (continuous, epoch) = {
            let Ok(mut control) = shared.control.lock() else {
                return;
            };
            loop {
                if control.active && (control.continuous || served_once != Some(control.epoch)) {
                    break (control.continuous, control.epoch);
                }
                control = match shared.wake.wait(control) {
                    Ok(guard) => guard,
                    Err(_) => return,
                };
            }
        };

        if epoch != current_epoch {
            current_epoch = epoch;
            disks_due = Instant::now(); // a fresh activation reads the drives right away
        }

        read_temperatures(shared, &mut thermal);
        if Instant::now() >= disks_due {
            read_disks(shared, epoch);
            disks_due = Instant::now() + DISK_INTERVAL;
        }

        if !continuous {
            served_once = Some(epoch);
            continue;
        }

        if let Ok(control) = shared.control.lock() {
            let _ = shared.wake.wait_timeout_while(control, TEMPERATURE_INTERVAL, |control| control.active && control.epoch == epoch);
        }
    }
}

fn still_wanted(shared: &Shared, epoch: u64) -> bool {
    shared.control.lock().is_ok_and(|control| control.active && control.epoch == epoch)
}

fn read_temperatures(shared: &Shared, thermal: &mut ThermalSource) {
    let cpu = read_thermal_zone_celsius(thermal);
    let gpus = query_temperatures_celsius();
    publish(shared, |readings| {
        readings.temperatures_read = true;
        readings.cpu_temperature_celsius = cpu;
        readings.gpu_temperatures_celsius = gpus;
    });
}

// ACPI thermal zones are the only CPU-related temperature Windows exposes without a kernel
// driver. Laptops usually have one or more; many desktops have none. Takes the hottest.
fn read_thermal_zone_celsius(thermal: &mut ThermalSource) -> Option<f64> {
    if matches!(thermal, ThermalSource::Unprobed) {
        *thermal = PerfQuery::open(&THERMAL_ZONE_TEMPERATURE).map_or(ThermalSource::Absent, ThermalSource::Counters);
    }

    let ThermalSource::Counters(query) = thermal else {
        return None;
    };
    let mut hottest: Option<f64> = None;
    query.collect()?.for_each(|_, tenths_of_kelvin| {
        let celsius = tenths_of_kelvin as f64 / 10.0 - 273.15;
        if celsius > 0.0 && celsius < 150.0 {
            hottest = Some(hottest.map_or(celsius, |known| known.max(celsius)));
        }
    });
    hottest
}

fn read_disks(shared: &Shared, epoch: u64) {
    let mut disks = BTreeMap::new();
    for index in 0..=MAX_DISK_INDEX {
        if !still_wanted(shared, epoch) {
            return;
        }
        if let Some(health) = storage_health::query(index) {
            disks.insert(index, health);
        }
    }

    publish(shared, |readings| {
        readings.disks_read = true;
        readings.disks = disks;
    });
}

fn publish(shared: &Shared, update: impl FnOnce(&mut HardwareReadings)) {
    let changed = {
        let Ok(mut latest) = shared.latest.lock() else {
            return;
        };
        let mut next = (**latest).clone();
        update(&mut next);
        let changed = next != **latest;
        if changed {
            *latest = Arc::new(next);
        }
        changed
    };

    if changed {
        if let Ok(callback) = shared.on_update.lock() {
            if let Some(callback) = callback.as_ref() {
                callback();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn a_single_pass_publishes_and_then_stops() {
        let sensors = Sensors::new();
        let updates = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&updates);
        sensors.set_update_callback(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        assert!(!sensors.latest().temperatures_read);

        sensors.set_active(true, false);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !(sensors.latest().temperatures_read && sensors.latest().disks_read) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let readings = sensors.latest();
        assert!(readings.temperatures_read && readings.disks_read);
        assert!(updates.load(Ordering::SeqCst) >= 1);
        for health in readings.disks.values() {
            if let Some(celsius) = health.temperature_celsius {
                assert!(celsius > -20.0 && celsius < 120.0, "{celsius}");
            }
            if let Some(life) = health.life_remaining_percent {
                assert!((0..=100).contains(&life));
            }
        }

        // One pass only: nothing further arrives, and readings survive deactivation.
        let seen = updates.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(updates.load(Ordering::SeqCst), seen);
        sensors.set_active(false, false);
        assert!(sensors.latest().temperatures_read);
    }
}
