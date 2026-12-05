//! One PDH query holding wildcard counters, collected once per sample.
//!
//! PDH is no longer on the app's steady path: loading it costs several megabytes and a few
//! hundred milliseconds. It remains for sources that have no cheaper equivalent (ACPI thermal
//! zones) and as the reference the direct samplers are validated against in the probe.
//! Not thread-safe; the owner serializes access.

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW,
};

use super::to_wide;

/// PDH_FMT_COUNTERVALUE_ITEM_W on x64: name pointer (8), status (4) + padding (4), double (8).
const ITEM_SIZE: usize = 24;

/// A counter handle; null when the counter path is not supported on this system.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Counter(*mut c_void);

impl Counter {
    pub fn is_valid(self) -> bool {
        !self.0.is_null()
    }
}

pub struct PdhQuery {
    query: *mut c_void,
    // Grow-only buffer reused by every array read. PDH writes the instance names into the
    // same buffer, so they are read in place.
    buffer: Vec<u64>,
}

// The handle is only ever used by the thread that currently owns the query.
unsafe impl Send for PdhQuery {}

impl Default for PdhQuery {
    fn default() -> Self {
        Self::new()
    }
}

impl PdhQuery {
    pub fn new() -> Self {
        let mut query = null_mut();
        if unsafe { PdhOpenQueryW(null(), 0, &mut query) } != 0 {
            query = null_mut();
        }
        Self { query, buffer: Vec::new() }
    }

    pub fn is_valid(&self) -> bool {
        !self.query.is_null()
    }

    /// Adds a locale-independent counter path.
    pub fn add(&self, path: &str) -> Counter {
        let mut counter = null_mut();
        if !self.is_valid() || unsafe { PdhAddEnglishCounterW(self.query, to_wide(path).as_ptr(), 0, &mut counter) } != 0 {
            return Counter(null_mut());
        }
        Counter(counter)
    }

    pub fn collect(&self) -> bool {
        self.is_valid() && unsafe { PdhCollectQueryData(self.query) } == 0
    }

    /// Visits each valid instance of a wildcard counter as (instance name, value). Nothing
    /// is visited until two collections have run.
    pub fn visit_array(&mut self, counter: Counter, mut visitor: impl FnMut(&[u16], f64)) {
        if !counter.is_valid() {
            return;
        }

        let mut size = 0u32;
        let mut count = 0u32;
        let status = unsafe { PdhGetFormattedCounterArrayW(counter.0, PDH_FMT_DOUBLE, &mut size, &mut count, null_mut()) };
        if status != PDH_MORE_DATA || size == 0 {
            return;
        }

        let needed = (size as usize).div_ceil(8);
        if self.buffer.len() < needed {
            self.buffer = vec![0u64; needed.max(self.buffer.len() * 2)];
        }

        let capacity = self.buffer.len() * 8;
        size = capacity as u32;
        let base = self.buffer.as_mut_ptr().cast::<u8>();
        if unsafe { PdhGetFormattedCounterArrayW(counter.0, PDH_FMT_DOUBLE, &mut size, &mut count, base.cast()) } != 0 {
            return;
        }

        // SAFETY: the buffer is `capacity` bytes long and stays alive for this call.
        let data = unsafe { std::slice::from_raw_parts(base, capacity) };
        for index in 0..count as usize {
            let Some(item) = data.get(index * ITEM_SIZE..(index + 1) * ITEM_SIZE) else {
                break;
            };
            let name_pointer = usize::from_le_bytes(item[0..8].try_into().unwrap_or_default());
            let status = u32::from_le_bytes(item[8..12].try_into().unwrap_or_default());
            if name_pointer == 0 || status != 0 {
                continue;
            }

            let value = f64::from_le_bytes(item[16..24].try_into().unwrap_or_default());
            // Names live in the same buffer; anything else is ignored rather than followed.
            let Some(offset) = name_pointer.checked_sub(base as usize) else {
                continue;
            };
            if offset >= capacity || offset % 2 != 0 {
                continue;
            }

            // SAFETY: offset is inside the u64-aligned buffer and even, so the u16 view is in
            // bounds and aligned.
            let units = unsafe { std::slice::from_raw_parts(base.add(offset).cast::<u16>(), (capacity - offset) / 2) };
            let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
            visitor(&units[..end], value);
        }
    }

    /// Reads a single (non-wildcard) counter value; `None` until valid.
    pub fn read_value(&self, counter: Counter) -> Option<f64> {
        if !counter.is_valid() {
            return None;
        }

        let mut value: PDH_FMT_COUNTERVALUE = unsafe { std::mem::zeroed() };
        if unsafe { PdhGetFormattedCounterValue(counter.0, PDH_FMT_DOUBLE, null_mut(), &mut value) } != 0 || value.CStatus != 0 {
            return None;
        }

        Some(unsafe { value.Anonymous.doubleValue })
    }
}

impl Drop for PdhQuery {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe { PdhCloseQuery(self.query) };
        }
    }
}
