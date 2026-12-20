//! Reads every process in a single `NtQuerySystemInformation(SystemProcessInformation)`
//! call. This is the app's dominant per-tick cost (several milliseconds of kernel time on a
//! busy machine) and no cheaper source carries the same data, so callers take at most one
//! snapshot per tick and none when no process page is on screen.

use windows_sys::Wdk::System::SystemInformation::NtQuerySystemInformation;

const SYSTEM_PROCESS_INFORMATION: i32 = 5;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
const THREAD_STATE_WAIT: u32 = 5;
const WAIT_REASON_SUSPENDED: u32 = 5;

// SYSTEM_PROCESS_INFORMATION field offsets on x64. The structure is only documented in
// part, but this layout has been stable since Windows 7.
const PROCESS_SIZE: usize = 256;
const OFF_NEXT_ENTRY: usize = 0;
const OFF_THREAD_COUNT: usize = 4;
const OFF_PRIVATE_WORKING_SET: usize = 8;
const OFF_CREATE_TIME: usize = 32;
const OFF_USER_TIME: usize = 40;
const OFF_KERNEL_TIME: usize = 48;
const OFF_NAME_LENGTH: usize = 56;
const OFF_NAME_BUFFER: usize = 64;
const OFF_BASE_PRIORITY: usize = 72;
const OFF_PROCESS_ID: usize = 80;
const OFF_PARENT_ID: usize = 88;
const OFF_HANDLE_COUNT: usize = 96;
const OFF_SESSION_ID: usize = 100;
const OFF_WORKING_SET: usize = 144;
// PagefileUsage: the commit charge (PROCESS_MEMORY_COUNTERS_EX.PrivateUsage).
const OFF_PRIVATE_BYTES: usize = 184;
const OFF_READ_TRANSFER: usize = 232;
const OFF_WRITE_TRANSFER: usize = 240;

// SYSTEM_THREAD_INFORMATION entries follow each process.
const THREAD_SIZE: usize = 80;
const OFF_THREAD_STATE: usize = 68;
const OFF_WAIT_REASON: usize = 72;

/// One process from the snapshot. The image name borrows the snapshot buffer, so steady
/// samples allocate no strings.
#[derive(Clone, Copy, Debug)]
pub struct RawProcess<'a> {
    pub pid: u32,
    pub parent_pid: u32,
    pub session_id: u32,
    pub thread_count: u32,
    pub handle_count: u32,
    pub private_working_set: u64,
    pub working_set: u64,
    /// Private committed bytes (Process Explorer's Private Bytes).
    pub private_bytes: u64,
    pub create_time: i64,
    /// Kernel plus user time, in 100 ns units.
    pub cpu_time: u64,
    /// Bytes read plus bytes written.
    pub io_bytes: u64,
    pub base_priority: i32,
    /// Every thread is waiting with reason "suspended" (a frozen UWP app, for example).
    pub suspended: bool,
    /// Image name as the kernel reports it (UTF-16, with extension); empty for the idle process.
    pub name: &'a [u16],
}

/// A reusable snapshot buffer. `read` refills it; `processes` iterates the last read.
pub struct Snapshot {
    // u64 storage keeps the buffer 8-byte aligned, as the kernel's layout assumes.
    buffer: Vec<u64>,
    length: usize,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self::new()
    }
}

impl Snapshot {
    pub fn new() -> Self {
        Self { buffer: Vec::new(), length: 0 }
    }

    /// Takes a new snapshot. Returns false when the system call fails.
    pub fn read(&mut self) -> bool {
        self.length = 0;
        if self.buffer.is_empty() && !self.allocate(1024 * 1024) {
            return false;
        }

        for _ in 0..8 {
            let capacity = self.buffer.len() * 8;
            let mut returned = 0u32;
            let status = unsafe { NtQuerySystemInformation(SYSTEM_PROCESS_INFORMATION, self.buffer.as_mut_ptr().cast(), capacity as u32, &mut returned) };
            if status >= 0 {
                self.length = (returned as usize).min(capacity);
                return true;
            }

            if status != STATUS_INFO_LENGTH_MISMATCH {
                return false;
            }

            // Grow-only: the size is kept for later samples. Only an eighth more than needed, as
            // the kernel locks the whole buffer on each call, which keeps all of it in memory.
            let needed = (returned as usize).max(capacity);
            if !self.allocate(needed + needed / 8) {
                return false;
            }
        }

        false
    }

    /// Gives the buffer back (a megabyte or more) until the next [`Snapshot::read`].
    pub fn release(&mut self) {
        self.buffer = Vec::new();
        self.length = 0;
    }

    // The app's one large allocation, and the likeliest to fail when memory runs out: a missed
    // sample is better than the abort an ordinary allocation failure ends in.
    fn allocate(&mut self, bytes: usize) -> bool {
        self.release();
        let words = bytes.div_ceil(8);
        if self.buffer.try_reserve_exact(words).is_err() {
            return false;
        }
        self.buffer.resize(words, 0);
        true
    }

    fn data(&self) -> &[u8] {
        // SAFETY: `length` never exceeds the buffer's byte size, and u8 has no alignment needs.
        unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), self.length) }
    }

    pub fn processes(&self) -> Processes<'_> {
        Processes { data: self.data(), base: self.buffer.as_ptr() as usize, offset: 0, done: false }
    }

    pub fn byte_len(&self) -> usize {
        self.length
    }
}

pub struct Processes<'a> {
    data: &'a [u8],
    base: usize,
    offset: usize,
    done: bool,
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

fn u64_at(data: &[u8], offset: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&data[offset..offset + 8]);
    u64::from_le_bytes(bytes)
}

impl<'a> Iterator for Processes<'a> {
    type Item = RawProcess<'a>;

    fn next(&mut self) -> Option<RawProcess<'a>> {
        if self.done {
            return None;
        }

        let data = self.data;
        let offset = self.offset;
        let Some(entry) = data.get(offset..offset.checked_add(PROCESS_SIZE)?) else {
            self.done = true;
            return None;
        };

        let next = u32_at(entry, OFF_NEXT_ENTRY) as usize;
        if next == 0 {
            self.done = true;
        } else if next < PROCESS_SIZE {
            // A corrupt link would loop forever; stop instead.
            self.done = true;
            return None;
        } else {
            self.offset = offset + next;
        }

        let pid = u64_at(entry, OFF_PROCESS_ID) as u32;
        let thread_count = u32_at(entry, OFF_THREAD_COUNT);
        Some(RawProcess {
            pid,
            parent_pid: u64_at(entry, OFF_PARENT_ID) as u32,
            session_id: u32_at(entry, OFF_SESSION_ID),
            thread_count,
            handle_count: u32_at(entry, OFF_HANDLE_COUNT),
            private_working_set: (u64_at(entry, OFF_PRIVATE_WORKING_SET) as i64).max(0) as u64,
            working_set: u64_at(entry, OFF_WORKING_SET),
            private_bytes: u64_at(entry, OFF_PRIVATE_BYTES),
            create_time: u64_at(entry, OFF_CREATE_TIME) as i64,
            cpu_time: u64_at(entry, OFF_USER_TIME).wrapping_add(u64_at(entry, OFF_KERNEL_TIME)),
            io_bytes: u64_at(entry, OFF_READ_TRANSFER).wrapping_add(u64_at(entry, OFF_WRITE_TRANSFER)),
            base_priority: u32_at(entry, OFF_BASE_PRIORITY) as i32,
            suspended: pid != 0 && all_threads_suspended(data, offset + PROCESS_SIZE, thread_count as usize),
            name: self.name(entry),
        })
    }
}

impl<'a> Processes<'a> {
    // The kernel stores image names inside the same buffer, after the entries.
    fn name(&self, entry: &[u8]) -> &'a [u16] {
        let length = (u32_at(entry, OFF_NAME_LENGTH) & 0xFFFE) as usize;
        let pointer = u64_at(entry, OFF_NAME_BUFFER) as usize;
        let Some(start) = pointer.checked_sub(self.base) else {
            return &[];
        };
        if pointer == 0 || length == 0 || start % 2 != 0 || start.checked_add(length).is_none_or(|end| end > self.data.len()) {
            return &[];
        }

        // SAFETY: the range was just checked to lie inside the buffer, which is u64-aligned,
        // and `start` is even, so the u16 view is aligned and in bounds.
        unsafe { std::slice::from_raw_parts(self.data.as_ptr().add(start).cast::<u16>(), length / 2) }
    }
}

fn all_threads_suspended(data: &[u8], first_thread: usize, thread_count: usize) -> bool {
    let Some(threads) = thread_count.checked_mul(THREAD_SIZE).and_then(|size| data.get(first_thread..first_thread.checked_add(size)?)) else {
        return false;
    };
    if thread_count == 0 {
        return false;
    }

    threads
        .chunks_exact(THREAD_SIZE)
        .all(|thread| u32_at(thread, OFF_THREAD_STATE) == THREAD_STATE_WAIT && u32_at(thread, OFF_WAIT_REASON) == WAIT_REASON_SUSPENDED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_contains_this_process() {
        let mut snapshot = Snapshot::new();
        assert!(snapshot.read());
        let me = std::process::id();
        let mine = snapshot.processes().find(|process| process.pid == me).expect("own process listed");
        assert!(mine.thread_count > 0);
        assert!(!mine.suspended);
        assert!(mine.create_time > 0);
        // Wrong offsets would read neighbouring fields; these orderings hold for any live process.
        assert!(mine.working_set >= mine.private_working_set && mine.working_set > 512 * 1024, "working set {}", mine.working_set);
        assert!(mine.private_bytes >= mine.private_working_set, "private bytes {} < private working set {}", mine.private_bytes, mine.private_working_set);
        assert!(String::from_utf16_lossy(mine.name).to_ascii_lowercase().ends_with(".exe"));
        // The idle process comes first and has no name.
        let idle = snapshot.processes().next().expect("at least one process");
        assert_eq!(idle.pid, 0);
        assert!(idle.name.is_empty());
        assert!(snapshot.processes().count() > 10);
    }

    #[test]
    fn a_truncated_buffer_stops_cleanly() {
        let mut snapshot = Snapshot::new();
        assert!(snapshot.read());
        snapshot.length = PROCESS_SIZE + 10;
        assert!(snapshot.processes().count() <= 1);
        snapshot.length = 5;
        assert_eq!(snapshot.processes().count(), 0);
    }
}
