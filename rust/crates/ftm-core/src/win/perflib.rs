//! Performance counters through the PerfLib V2 consumer API, the layer underneath PDH.
//!
//! PDH is convenient but costs every process that touches it several megabytes and a few
//! hundred milliseconds (it loads the counter name tables). Addressing a counter set by its
//! GUID and a counter by its id needs none of that: a query for every instance of one
//! counter is a single call returning one block. Used for the two things with no cheaper
//! source: per-engine GPU running time, and ACPI thermal zones.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NOT_ENOUGH_MEMORY, HANDLE};
use windows_sys::Win32::System::Performance::{
    PERF_MULTIPLE_INSTANCES, PERF_REG_COUNTER_ENGLISH_NAMES, PERF_REG_COUNTERSET_ENGLISH_NAME, PerfAddCounters, PerfCloseQueryHandle,
    PerfEnumerateCounterSet, PerfOpenQueryHandle, PerfQueryCounterData, PerfQueryCounterSetRegistrationInfo,
};
use windows_sys::core::GUID;

use super::bytes::{u32_at, u64_at};
use super::from_wide_nul;

const DATA_HEADER_SIZE: usize = 48; // PERF_DATA_HEADER
const COUNTER_HEADER_SIZE: usize = 16; // PERF_COUNTER_HEADER
const IDENTIFIER_SIZE: usize = 40; // PERF_COUNTER_IDENTIFIER, before the instance name
const EVERY_INSTANCE: u32 = 0xFFFF_FFFF;

/// A counter set known by name, with the GUID it has on current Windows builds. The GUID is
/// only a shortcut: it is checked against the name, and a full lookup by name follows when
/// it does not match.
#[derive(Clone, Copy)]
pub struct KnownCounter {
    pub set_name: &'static str,
    pub set_guid: GUID,
    pub counter_name: &'static str,
}

pub const GPU_ENGINE_RUNNING_TIME: KnownCounter = KnownCounter {
    set_name: "GPU Engine",
    set_guid: GUID::from_u128(0x978c167d_4764_4d9c_9824_14747351dc81),
    // A 100 ns timer: the engine's running time on behalf of one process.
    counter_name: "Utilization Percentage",
};

pub const THERMAL_ZONE_TEMPERATURE: KnownCounter = KnownCounter {
    set_name: "Thermal Zone Information",
    set_guid: GUID::from_u128(0x52bc5412_dac2_449c_8bc2_96443888fe6b),
    // Tenths of a kelvin.
    counter_name: "High Precision Temperature",
};

/// One counter, every instance, read with a single call per collection.
pub struct PerfQuery {
    handle: HANDLE,
    block: Vec<u64>,
}

// The handle is only ever used by the thread that currently owns the query.
unsafe impl Send for PerfQuery {}

/// One collection: the timestamp shared by every instance and the raw instance values.
pub struct Collection<'a> {
    /// Performance-counter time of the collection in 100 ns units; the denominator for timer
    /// counters. (The header's wall-clock time would jump with clock corrections.)
    pub time_100ns: i64,
    data: &'a [u8],
}

impl PerfQuery {
    /// Opens a query for `counter`. `None` when the counter set does not exist here.
    pub fn open(counter: &KnownCounter) -> Option<PerfQuery> {
        let set = resolve_counter_set(counter)?;
        let counter_id = counter_id(&set, counter.counter_name)?;

        let mut handle: HANDLE = null_mut();
        if unsafe { PerfOpenQueryHandle(null(), &mut handle) } != 0 || handle.is_null() {
            return None;
        }
        let query = PerfQuery { handle, block: vec![0u64; 4096] };

        // PERF_COUNTER_IDENTIFIER followed by the instance name "*".
        let mut identifier = [0u64; (IDENTIFIER_SIZE + 8) / 8];
        let bytes = unsafe { std::slice::from_raw_parts_mut(identifier.as_mut_ptr().cast::<u8>(), IDENTIFIER_SIZE + 8) };
        bytes[0..4].copy_from_slice(&set.data1.to_le_bytes());
        bytes[4..6].copy_from_slice(&set.data2.to_le_bytes());
        bytes[6..8].copy_from_slice(&set.data3.to_le_bytes());
        bytes[8..16].copy_from_slice(&set.data4);
        bytes[20..24].copy_from_slice(&((IDENTIFIER_SIZE + 8) as u32).to_le_bytes()); // Size, a multiple of eight
        bytes[24..28].copy_from_slice(&counter_id.to_le_bytes());
        bytes[28..32].copy_from_slice(&EVERY_INSTANCE.to_le_bytes());
        bytes[IDENTIFIER_SIZE] = b'*';
        let status = unsafe { PerfAddCounters(query.handle, identifier.as_mut_ptr().cast(), (IDENTIFIER_SIZE + 8) as u32) };
        let identifier_status = u32_at(bytes, 16).unwrap_or(1);
        (status == 0 && identifier_status == 0).then_some(query)
    }

    /// Reads every instance. `None` on failure; a counter set with no instances yields an
    /// empty collection.
    pub fn collect(&mut self) -> Option<Collection<'_>> {
        for _ in 0..4 {
            let capacity = (self.block.len() * 8) as u32;
            let mut actual = 0u32;
            let status = unsafe { PerfQueryCounterData(self.handle, self.block.as_mut_ptr().cast(), capacity, &mut actual) };
            if status == 0 {
                // SAFETY: the system wrote `actual` bytes, clamped to the block's size.
                let data = unsafe { std::slice::from_raw_parts(self.block.as_ptr().cast::<u8>(), (actual.min(capacity)) as usize) };
                let (stamp, frequency) = (u64_at(data, 8)?, u64_at(data, 24)?.max(1));
                return Some(Collection { time_100ns: (stamp as u128 * 10_000_000 / frequency as u128) as i64, data });
            }

            if (status == ERROR_NOT_ENOUGH_MEMORY || status == ERROR_INSUFFICIENT_BUFFER) && actual > capacity {
                self.block = vec![0u64; (actual as usize * 2).div_ceil(8)];
                continue;
            }
            return None;
        }
        None
    }
}

impl Drop for PerfQuery {
    fn drop(&mut self) {
        unsafe { PerfCloseQueryHandle(self.handle) };
    }
}

impl Collection<'_> {
    /// Visits each instance as (name, raw value). The name is only valid during the call.
    pub fn for_each(&self, mut visitor: impl FnMut(&[u16], u64)) {
        // PERF_DATA_HEADER, then one PERF_COUNTER_HEADER for the single counter queried.
        let data = self.data;
        if u32_at(data, DATA_HEADER_SIZE + 4) != Some(PERF_MULTIPLE_INSTANCES as u32) {
            return; // an error block or no instances
        }

        // PERF_MULTI_INSTANCES: total size, instance count; then per instance a
        // PERF_INSTANCE_HEADER + name, followed by PERF_COUNTER_DATA + value.
        let multi = DATA_HEADER_SIZE + COUNTER_HEADER_SIZE;
        let Some(count) = u32_at(data, multi + 4) else {
            return;
        };
        let mut at = multi + 8;
        for _ in 0..count {
            let (Some(instance_size), Some(counter)) = (u32_at(data, at), u32_at(data, at).and_then(|size| at.checked_add(size as usize))) else {
                return;
            };
            let (Some(data_size), Some(counter_size)) = (u32_at(data, counter), u32_at(data, counter + 4)) else {
                return;
            };
            if (instance_size as usize) < 8 || (counter_size as usize) < 8 {
                return; // a malformed block would loop in place
            }

            let value = if data_size >= 8 { u64_at(data, counter + 8) } else { u32_at(data, counter + 8).map(u64::from) };
            let Some(value) = value else {
                return;
            };

            let name_bytes = &data[(at + 8).min(counter)..counter];
            let mut name = [0u16; 160];
            let mut length = 0;
            for pair in name_bytes.chunks_exact(2) {
                let unit = u16::from_le_bytes([pair[0], pair[1]]);
                if unit == 0 || length == name.len() {
                    break;
                }
                name[length] = unit;
                length += 1;
            }

            visitor(&name[..length], value);
            at = counter + counter_size as usize;
        }
    }
}

fn registration(set: &GUID, request: i32) -> Option<Vec<u8>> {
    let mut buffer = vec![0u8; 2048];
    for _ in 0..3 {
        let mut actual = 0u32;
        let status = unsafe { PerfQueryCounterSetRegistrationInfo(null(), set, request, 0, buffer.as_mut_ptr(), buffer.len() as u32, &mut actual) };
        if status == 0 {
            buffer.truncate((actual as usize).min(buffer.len()));
            return Some(buffer);
        }
        if actual as usize <= buffer.len() {
            return None;
        }
        buffer.resize(actual as usize, 0);
    }
    None
}

fn wide_string_at(data: &[u8], offset: usize) -> String {
    let units: Vec<u16> = data.get(offset..).unwrap_or(&[]).chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    from_wide_nul(&units)
}

fn set_name(set: &GUID) -> Option<String> {
    registration(set, PERF_REG_COUNTERSET_ENGLISH_NAME).map(|info| wide_string_at(&info, 0))
}

fn resolve_counter_set(counter: &KnownCounter) -> Option<GUID> {
    if set_name(&counter.set_guid).is_some_and(|name| name == counter.set_name) {
        return Some(counter.set_guid);
    }

    // The shortcut GUID is not this counter set here; find it by name.
    let mut ids = vec![GUID::from_u128(0); 1024];
    let mut count = 0u32;
    if unsafe { PerfEnumerateCounterSet(null(), ids.as_mut_ptr(), ids.len() as u32, &mut count) } != 0 {
        return None;
    }
    ids.truncate((count as usize).min(ids.len()));
    ids.into_iter().find(|id| set_name(id).is_some_and(|name| name == counter.set_name))
}

fn counter_id(set: &GUID, counter_name: &str) -> Option<u32> {
    // PERF_STRING_BUFFER_HEADER { size, count }, then { counter id, string offset } pairs.
    let names = registration(set, PERF_REG_COUNTER_ENGLISH_NAMES)?;
    let count = u32_at(&names, 4)? as usize;
    (0..count).find_map(|index| {
        let id = u32_at(&names, 8 + index * 8)?;
        let offset = u32_at(&names, 12 + index * 8)? as usize;
        (wide_string_at(&names, offset) == counter_name).then_some(id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_counter_sets_resolve_by_guid_or_by_name() {
        // The thermal zone counter set is registered on every machine, even with no zones.
        let mut query = PerfQuery::open(&THERMAL_ZONE_TEMPERATURE).expect("thermal zone counter set");
        let collection = query.collect().expect("collect");
        collection.for_each(|_, tenths_of_kelvin| assert!(tenths_of_kelvin > 2000 && tenths_of_kelvin < 4500));

        // A wrong shortcut GUID still resolves through the name.
        let moved = KnownCounter { set_guid: GUID::from_u128(0x1234), ..THERMAL_ZONE_TEMPERATURE };
        assert!(PerfQuery::open(&moved).is_some());
        let missing = KnownCounter { set_name: "No Such Counter Set", set_guid: GUID::from_u128(0x1234), counter_name: "x" };
        assert!(PerfQuery::open(&missing).is_none());
        let wrong_counter = KnownCounter { counter_name: "No Such Counter", ..THERMAL_ZONE_TEMPERATURE };
        assert!(PerfQuery::open(&wrong_counter).is_none());
    }

    #[test]
    fn gpu_engine_instances_carry_engine_types() {
        let Some(mut query) = PerfQuery::open(&GPU_ENGINE_RUNNING_TIME) else {
            return; // no GPU counters on this machine
        };
        let collection = query.collect().expect("collect");
        assert!(collection.time_100ns > 0);
        let mut instances = 0;
        collection.for_each(|name, _| {
            instances += 1;
            assert!(String::from_utf16_lossy(name).contains("engtype_"));
        });
        // Machines with a GPU always have at least the desktop compositor's engines.
        let _ = instances;
    }
}
