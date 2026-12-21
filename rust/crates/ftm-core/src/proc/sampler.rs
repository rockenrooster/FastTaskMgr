//! Turns raw snapshots into rows: CPU and I/O rates from deltas, status, and per-process
//! facts that never change for a process (name, path, user, command line) resolved once.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE, HWND, LPARAM};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::Security::{GetLengthSid, GetTokenInformation, LookupAccountSidW, TOKEN_QUERY, TokenUser};
use windows_sys::Win32::System::SystemInformation::{IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_I386, IMAGE_FILE_MACHINE_UNKNOWN};
use windows_sys::Win32::System::Threading::{
    GetActiveProcessorCount, GetProcessAffinityMask, GetProcessInformation, IsWow64Process2, OpenProcessToken, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, ProcessPowerThrottling, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsHungAppWindow, IsWindowVisible};

use super::snapshot::{RawProcess, Snapshot};
use crate::win::device_paths::DevicePaths;
use crate::win::version;
use crate::win::{self, Handle, fold_case, from_wide, from_wide_nul, last_error, open_process};

const ALL_PROCESSOR_GROUPS: u16 = 0xFFFF;
const PROCESS_COMMAND_LINE_INFORMATION: i32 = 60;
const FILE_INFO_CACHE_LIMIT: usize = 2048;

// Affinity and efficiency mode rarely change, so they are re-read every few seconds instead of
// opening every process on every tick. Changes made in this app invalidate them.
const REFRESH: Duration = Duration::from_secs(5);

/// Windows counts a program as hung once its window has not answered for five seconds, so looking
/// at every window on the desktop more often than this finds nothing sooner that matters.
const HUNG_REFRESH: Duration = Duration::from_millis(1500);

/// The base priority of idle-priority processes, which those in efficiency mode are.
const IDLE_BASE_PRIORITY: i32 = 4;

// The kernel's CPU times advance in steps of 15.6 ms, so over a short window one step reads as
// a spike. A refresh this soon after the last measurement keeps the rates it had.
const MIN_RATE_SECONDS: f64 = 0.25;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProcStatus {
    Running,
    /// Running in efficiency mode, as Task Manager calls idle priority with the processor told to
    /// save power.
    Efficiency,
    Suspended,
    NotResponding,
}

impl ProcStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ProcStatus::Running => "Running",
            ProcStatus::Efficiency => "Efficiency mode",
            ProcStatus::Suspended => "Suspended",
            ProcStatus::NotResponding => "Not responding",
        }
    }
}

/// Facts read through a process handle. Blank for protected or elevated targets.
#[derive(Debug, Default)]
pub struct ProcDetails {
    /// SID of the account, for [`FactReader`] to name; empty when the token cannot be read.
    sid: Vec<u8>,
    pub architecture: &'static str,
    pub command_line: String,
}

#[derive(Debug, Default)]
pub struct FileInfo {
    pub description: String,
    pub company: String,
}

/// Everything about a process that is fixed for its lifetime. Shared between the sampler
/// thread, which fills the lazy fields, and the UI thread, which reads them.
#[derive(Debug)]
pub struct ProcIdentity {
    pub pid: u32,
    pub create_time: i64,
    /// Display name: the image name without ".exe".
    pub name: String,
    /// `name` folded for case-insensitive sorting and searching.
    pub name_key: String,
    path: OnceLock<Option<String>>,
    /// Windows let this app open the process to look up its path.
    opened: AtomicBool,
    details: OnceLock<ProcDetails>,
    user: OnceLock<Option<String>>,
    file_info: OnceLock<Arc<FileInfo>>,
    affinity: AtomicU64,
    affinity_known: AtomicBool,
}

impl ProcIdentity {
    fn new(raw: &RawProcess<'_>) -> Self {
        let name = display_name(raw);
        Self {
            pid: raw.pid,
            create_time: raw.create_time,
            name_key: fold_case(&name),
            name,
            path: OnceLock::new(),
            opened: AtomicBool::new(false),
            details: OnceLock::new(),
            user: OnceLock::new(),
            file_info: OnceLock::new(),
            affinity: AtomicU64::new(0),
            affinity_known: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(super) fn named(name: &str) -> Self {
        let name: Vec<u16> = name.encode_utf16().collect();
        Self::new(&RawProcess { name: &name, ..RawProcess::default() })
    }

    /// Full image path; `None` until resolved, and for the few processes without a program file.
    pub fn path(&self) -> Option<&str> {
        self.path.get().and_then(|path| path.as_deref())
    }

    /// Whether this app may do more with the process than list it. Without administrator rights,
    /// it may not with services and programs that have them.
    pub fn is_accessible(&self) -> bool {
        self.opened.load(Ordering::Relaxed)
    }

    pub fn path_resolved(&self) -> bool {
        self.path.get().is_some()
    }

    pub fn user(&self) -> Option<&str> {
        self.user.get().and_then(|user| user.as_deref())
    }

    pub fn architecture(&self) -> &str {
        self.details.get().map_or("", |details| details.architecture)
    }

    pub fn command_line(&self) -> &str {
        self.details.get().map_or("", |details| details.command_line.as_str())
    }

    pub fn description(&self) -> &str {
        self.file_info.get().map_or("", |info| info.description.as_str())
    }

    pub fn company(&self) -> &str {
        self.file_info.get().map_or("", |info| info.company.as_str())
    }

    /// The processor affinity mask, when it has been read.
    pub fn affinity(&self) -> Option<u64> {
        self.affinity_known.load(Ordering::Relaxed).then(|| self.affinity.load(Ordering::Relaxed))
    }
}

fn display_name(raw: &RawProcess<'_>) -> String {
    if raw.name.is_empty() {
        return if raw.pid == 0 { "System Idle Process".to_string() } else { format!("PID {}", raw.pid) };
    }

    let name = from_wide(raw.name);
    let stem_length = name.len().saturating_sub(4);
    if name.is_char_boundary(stem_length) && name[stem_length..].eq_ignore_ascii_case(".exe") && stem_length > 0 {
        name[..stem_length].to_string()
    } else {
        name
    }
}

/// One process as shown in the tables.
#[derive(Clone, Debug)]
pub struct ProcRow {
    pub identity: Arc<ProcIdentity>,
    pub pid: u32,
    pub parent_pid: u32,
    pub session_id: u32,
    pub thread_count: u32,
    pub handle_count: u32,
    /// Task Manager's Memory column: the private working set, or 0 while suspended (a frozen
    /// process's pages can be reclaimed).
    pub memory: u64,
    pub working_set: u64,
    pub private_working_set: u64,
    /// Private committed bytes (Process Explorer's Private Bytes).
    pub private_bytes: u64,
    /// Share of all logical processors, 0 to 100.
    pub cpu_percent: f64,
    /// Read plus write bytes per second.
    pub disk_bytes_per_second: f64,
    /// Utilization of the GPU engine it uses most. Performance samples have it, not the process
    /// snapshot, so whoever has both fills it in; `None` when it is not known.
    pub gpu_percent: Option<f64>,
    pub status: ProcStatus,
    pub base_priority: i32,
    pub create_time: i64,
}

impl ProcRow {
    pub fn name(&self) -> &str {
        &self.identity.name
    }
}

/// Appends the priority class name. Base priority comes from the snapshot, so the priority
/// class costs no extra handle opens.
pub fn push_priority_name(out: &mut String, base_priority: i32) {
    match base_priority {
        4 => out.push_str("Idle"),
        6 => out.push_str("Below normal"),
        8 => out.push_str("Normal"),
        10 => out.push_str("Above normal"),
        13 => out.push_str("High"),
        24 => out.push_str("Realtime"),
        other => crate::format::push_i64(out, other as i64),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SampleOptions {
    /// Resolve image paths (and, with `details`, the Details-page facts) for processes that
    /// do not have them yet. Off for the very first sample so the first paint is not held up
    /// by a handle open per process; [`ProcessSampler::resolve_pending`] catches up after it.
    pub resolve: bool,
    /// The Details page is showing: also resolve user, architecture, command line,
    /// description and company, and keep affinity fresh.
    pub details: bool,
}

struct Entry {
    identity: Arc<ProcIdentity>,
    /// Counters at the last measurement, and the rates it gave.
    cpu_time: u64,
    io_bytes: u64,
    cpu_percent: f64,
    disk_bytes_per_second: f64,
    /// Generation of the last sample that contained this process.
    seen: u64,
    affinity_due: Option<Instant>,
    efficient: bool,
    efficiency_due: Option<Instant>,
    facts_requested: bool,
}

impl Entry {
    /// Whether an idle-priority process is in efficiency mode.
    fn is_efficient(&mut self, now: Instant) -> bool {
        if self.efficiency_due.is_none_or(|due| now >= due) {
            self.efficient = query_efficiency(&open_process(PROCESS_QUERY_LIMITED_INFORMATION, self.identity.pid)).unwrap_or(false);
            self.efficiency_due = Some(next_refresh(now, self.identity.pid));
        }
        self.efficient
    }
}

/// Staggered by PID, so that the re-reads do not all land on the same tick.
fn next_refresh(now: Instant, pid: u32) -> Instant {
    now + REFRESH + REFRESH / 64 * (pid % 64)
}

/// Reads the facts that can block: account names (a domain controller may have to answer) and
/// version resources (the file can be on a share whose server is gone, which takes minutes to
/// fail). An app showing live data gives it a thread of its own.
#[derive(Default)]
pub struct FactReader {
    file_info: HashMap<String, Arc<FileInfo>>,
    // A handful of accounts own every process; LookupAccountSid is an LSA round trip, so
    // each SID is resolved once.
    accounts: HashMap<Vec<u8>, String>,
}

pub struct ProcessSampler {
    snapshot: Snapshot,
    // Keyed by PID plus create time, so a recycled PID never inherits stale counters.
    entries: HashMap<(u32, i64), Entry>,
    /// Processes whose facts are still to be read, and who reads them: this sampler, or the
    /// caller through [`ProcessSampler::take_unread`].
    unread: Vec<Arc<ProcIdentity>>,
    reader: Option<FactReader>,
    devices: DevicePaths,
    hung: Vec<u32>,
    hung_due: Option<Instant>,
    generation: u64,
    last_measured: Option<Instant>,
    processor_count: u32,
}

impl Default for ProcessSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessSampler {
    pub fn new() -> Self {
        Self {
            snapshot: Snapshot::new(),
            entries: HashMap::with_capacity(512),
            unread: Vec::new(),
            reader: Some(FactReader::default()),
            devices: DevicePaths::default(),
            hung: Vec::new(),
            hung_due: None,
            generation: 0,
            last_measured: None,
            processor_count: logical_processor_count(),
        }
    }

    /// A sampler that never waits for a file or an account lookup: the caller passes what
    /// [`ProcessSampler::take_unread`] returns to a [`FactReader`] on another thread.
    pub fn with_unread_facts() -> Self {
        Self { reader: None, ..Self::new() }
    }

    /// Processes whose account name and file description are to be read.
    pub fn take_unread(&mut self) -> Vec<Arc<ProcIdentity>> {
        std::mem::take(&mut self.unread)
    }

    fn read_facts(&mut self) -> bool {
        let Some(reader) = &mut self.reader else {
            return false;
        };
        self.unread.drain(..).fold(false, |changed, identity| reader.read(&identity) | changed)
    }

    /// Samples every process into `rows` (cleared first; its allocation is reused). Returns
    /// false, with no rows, when the system gave no snapshot.
    pub fn sample(&mut self, options: SampleOptions, rows: &mut Vec<ProcRow>) -> bool {
        rows.clear();
        // Taken next to the call that reads the counters: the window pass after it can stall.
        let now = Instant::now();
        if !self.snapshot.read() {
            return false;
        }

        if self.hung_due.is_none_or(|due| now >= due) {
            query_hung_processes(&mut self.hung);
            self.hung_due = Some(now + HUNG_REFRESH);
        }
        let first = self.last_measured.is_none();
        let elapsed = self.last_measured.map_or(0.0, |last| (now - last).as_secs_f64());
        let measure = first || elapsed >= MIN_RATE_SECONDS;
        if measure {
            self.last_measured = Some(now);
        }
        // All logical processors, not this process's own affinity, or every percentage
        // would be inflated when the app runs with restricted affinity.
        let cpu_capacity = elapsed * 10_000_000.0 * self.processor_count as f64;
        self.generation += 1;
        let generation = self.generation;

        let Self { snapshot, entries, unread, devices, hung, .. } = self;
        for raw in snapshot.processes() {
            let entry = entries.entry((raw.pid, raw.create_time)).or_insert_with(|| Entry {
                identity: Arc::new(ProcIdentity::new(&raw)),
                // A process that started since the last measurement did all of it since then;
                // of the first sample's processes only the totals are known.
                cpu_time: if first { raw.cpu_time } else { 0 },
                io_bytes: if first { raw.io_bytes } else { 0 },
                cpu_percent: 0.0,
                disk_bytes_per_second: 0.0,
                seen: 0,
                affinity_due: None,
                efficient: false,
                efficiency_due: None,
                facts_requested: false,
            });

            if measure {
                if !first {
                    entry.cpu_percent = (raw.cpu_time.saturating_sub(entry.cpu_time) as f64 / cpu_capacity * 100.0).min(100.0);
                    entry.disk_bytes_per_second = raw.io_bytes.saturating_sub(entry.io_bytes) as f64 / elapsed;
                }
                entry.cpu_time = raw.cpu_time;
                entry.io_bytes = raw.io_bytes;
            }
            entry.seen = generation;

            if options.resolve {
                resolve(entry, options.details, now, unread, devices);
            }

            let status = if raw.suspended {
                ProcStatus::Suspended
            } else if hung.contains(&raw.pid) {
                ProcStatus::NotResponding
            } else if options.resolve && raw.base_priority == IDLE_BASE_PRIORITY && entry.is_efficient(now) {
                ProcStatus::Efficiency
            } else {
                ProcStatus::Running
            };

            rows.push(ProcRow {
                identity: Arc::clone(&entry.identity),
                pid: raw.pid,
                parent_pid: raw.parent_pid,
                session_id: raw.session_id,
                thread_count: raw.thread_count,
                handle_count: raw.handle_count,
                memory: if raw.suspended { 0 } else { raw.private_working_set },
                working_set: raw.working_set,
                private_working_set: raw.private_working_set,
                private_bytes: raw.private_bytes,
                cpu_percent: entry.cpu_percent,
                disk_bytes_per_second: entry.disk_bytes_per_second,
                gpu_percent: None,
                status,
                base_priority: raw.base_priority,
                create_time: raw.create_time,
            });
        }

        if entries.len() > rows.len() {
            entries.retain(|_, entry| entry.seen == generation);
        }
        self.read_facts();
        true
    }

    /// Gives the snapshot buffer back while no page shows processes.
    pub fn release_buffer(&mut self) {
        self.snapshot.release();
    }

    /// Resolves whatever [`SampleOptions::resolve`] would have, for every known process.
    /// Rows already handed out see the results, because they share the identities.
    /// Returns true when anything new was resolved.
    pub fn resolve_pending(&mut self, details: bool) -> bool {
        let now = Instant::now();
        let mut changed = false;
        for entry in self.entries.values_mut() {
            changed |= resolve(entry, details, now, &mut self.unread, &mut self.devices);
        }
        self.read_facts() | changed
    }

    /// Makes the next sample re-read what this app has just changed about `pid`: its processor
    /// affinity or efficiency mode.
    pub fn invalidate(&mut self, pid: u32) {
        for entry in self.entries.values_mut().filter(|entry| entry.identity.pid == pid) {
            entry.affinity_due = None;
            entry.efficiency_due = None;
        }
    }

    pub fn processor_count(&self) -> u32 {
        self.processor_count
    }

    /// Size of the last snapshot, for diagnostics.
    pub fn snapshot_bytes(&self) -> usize {
        self.snapshot.byte_len()
    }
}

/// Fills the lazy identity fields that are due. Returns true when anything changed.
fn resolve(entry: &mut Entry, details: bool, now: Instant, unread: &mut Vec<Arc<ProcIdentity>>, devices: &mut DevicePaths) -> bool {
    let identity = &entry.identity;
    let need_path = identity.path.get().is_none();
    let need_details = details && identity.details.get().is_none();
    let affinity_due = details && entry.affinity_due.is_none_or(|due| now >= due);
    let mut changed = false;

    if identity.pid == 0 {
        // The idle process cannot be opened; record that once.
        if need_path {
            let _ = identity.path.set(None);
        }
        if need_details {
            let _ = identity.details.set(ProcDetails { sid: Vec::new(), architecture: native_architecture(), command_line: String::new() });
        }
        return false;
    }

    if need_path || need_details || affinity_due {
        let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION, identity.pid);
        if need_path {
            identity.opened.store(process.is_valid(), Ordering::Relaxed);
            let path = if process.is_valid() { query_image_path(&process) } else { devices.program_of(identity.pid) };
            changed |= identity.path.set(path).is_ok();
        }

        if need_details {
            let details = ProcDetails {
                sid: query_user_sid(&process).unwrap_or_default(),
                architecture: query_architecture(&process),
                command_line: query_command_line(&process).unwrap_or_default(),
            };
            changed |= identity.details.set(details).is_ok();
        }

        if affinity_due {
            let mask = query_affinity(&process);
            let known = mask.is_some();
            let mask = mask.unwrap_or(0);
            // Both swaps must run; `||` would skip the second one.
            let mask_changed = identity.affinity.swap(mask, Ordering::Relaxed) != mask;
            let known_changed = identity.affinity_known.swap(known, Ordering::Relaxed) != known;
            changed |= mask_changed || known_changed;
            entry.affinity_due = Some(next_refresh(now, identity.pid));
        }
    }

    if details && !std::mem::replace(&mut entry.facts_requested, true) {
        unread.push(Arc::clone(identity));
    }

    changed
}

impl FactReader {
    /// Fills in the account name and file description. Returns true when anything was new.
    pub fn read(&mut self, identity: &ProcIdentity) -> bool {
        let mut changed = false;
        if identity.user.get().is_none() {
            let sid = identity.details.get().map_or(&[][..], |details| &details.sid);
            changed |= identity.user.set(self.account_name(sid)).is_ok();
        }
        if identity.file_info.get().is_none() {
            if let Some(path) = identity.path().filter(|path| !path.is_empty()) {
                changed |= identity.file_info.set(self.file_info_for(path)).is_ok();
            }
        }
        changed
    }

    fn file_info_for(&mut self, path: &str) -> Arc<FileInfo> {
        let key = path.to_lowercase();
        if let Some(info) = self.file_info.get(&key) {
            return Arc::clone(info);
        }

        let strings = version::read(path);
        let info = Arc::new(FileInfo { description: strings.description, company: strings.company });
        // Clear-on-churn beats an LRU until path churn is actually measurable.
        if self.file_info.len() > FILE_INFO_CACHE_LIMIT {
            self.file_info.clear();
        }
        self.file_info.insert(key, Arc::clone(&info));
        info
    }

    fn account_name(&mut self, sid: &[u8]) -> Option<String> {
        if sid.is_empty() {
            return None;
        }
        if let Some(account) = self.accounts.get(sid) {
            return Some(account.clone());
        }

        let mut name = [0u16; 256];
        let mut domain = [0u16; 256];
        let mut name_length = name.len() as u32;
        let mut domain_length = domain.len() as u32;
        let mut kind = 0;
        // SAFETY: the bytes are a SID the system returned, copied whole.
        if unsafe { LookupAccountSidW(std::ptr::null(), sid.as_ptr() as *mut c_void, name.as_mut_ptr(), &mut name_length, domain.as_mut_ptr(), &mut domain_length, &mut kind) } == 0 {
            // Not cached: lookups can fail transiently (a domain controller out of reach).
            return None;
        }

        let name = from_wide_nul(&name);
        let domain = from_wide_nul(&domain);
        let account = if domain.is_empty() { name } else { format!("{domain}\\{name}") };
        self.accounts.insert(sid.to_vec(), account.clone());
        Some(account)
    }
}

/// Logical processors across all processor groups.
pub fn logical_processor_count() -> u32 {
    let count = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
    if count > 0 { count } else { std::thread::available_parallelism().map_or(1, |n| n.get() as u32) }
}

/// The session this app runs in: the one of the user in front of it.
pub fn own_session_id() -> u32 {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) };
    session
}

fn native_architecture() -> &'static str {
    "x64"
}

/// A running process's program file; `None` when the process cannot be opened.
pub fn image_path(pid: u32) -> Option<String> {
    query_image_path(&open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid))
}

fn query_image_path(process: &Handle) -> Option<String> {
    if !process.is_valid() {
        return None;
    }

    let mut buffer = vec![0u16; 1024];
    loop {
        let mut length = buffer.len() as u32;
        if unsafe { QueryFullProcessImageNameW(process.raw(), 0, buffer.as_mut_ptr(), &mut length) } != 0 {
            return Some(from_wide(&buffer[..(length as usize).min(buffer.len())]));
        }

        if last_error() != ERROR_INSUFFICIENT_BUFFER || buffer.len() >= 32768 {
            return None;
        }
        buffer.resize(32768, 0);
    }
}

fn query_architecture(process: &Handle) -> &'static str {
    let mut process_machine = 0u16;
    let mut native_machine = 0u16;
    if !process.is_valid() || unsafe { IsWow64Process2(process.raw(), &mut process_machine, &mut native_machine) } == 0 {
        return native_architecture();
    }

    let machine = if process_machine == IMAGE_FILE_MACHINE_UNKNOWN { native_machine } else { process_machine };
    match machine {
        IMAGE_FILE_MACHINE_I386 => "x86",
        IMAGE_FILE_MACHINE_AMD64 => "x64",
        IMAGE_FILE_MACHINE_ARM64 => "ARM64",
        _ => "Unknown",
    }
}

fn query_affinity(process: &Handle) -> Option<u64> {
    let mut process_mask = 0usize;
    let mut system_mask = 0usize;
    (process.is_valid() && unsafe { GetProcessAffinityMask(process.raw(), &mut process_mask, &mut system_mask) } != 0).then_some(process_mask as u64)
}

/// Whether the processor is to run the process in the way that saves the most power. `None` when
/// Windows does not say: before Windows 11 22H2 this could be set, but not read.
pub(super) fn query_efficiency(process: &Handle) -> Option<bool> {
    if !process.is_valid() {
        return Some(false);
    }
    let mut state = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: 0, StateMask: 0 };
    let read = unsafe { GetProcessInformation(process.raw(), ProcessPowerThrottling, (&raw mut state).cast(), size_of_val(&state) as u32) } != 0;
    read.then_some(state.ControlMask & state.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0)
}

fn query_command_line(process: &Handle) -> Option<String> {
    if !process.is_valid() {
        return None;
    }

    let mut length = 0u32;
    unsafe { NtQueryInformationProcess(process.raw(), PROCESS_COMMAND_LINE_INFORMATION, null_mut(), 0, &mut length) };
    if length == 0 || length > 1024 * 1024 {
        return None;
    }

    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    let capacity = buffer.len() * 8;
    let base = buffer.as_mut_ptr().cast::<u8>();
    if unsafe { NtQueryInformationProcess(process.raw(), PROCESS_COMMAND_LINE_INFORMATION, base.cast(), capacity as u32, &mut length) } < 0 {
        return None;
    }

    // The buffer starts with a UNICODE_STRING whose pointer leads to characters stored
    // after it, in the same buffer.
    // SAFETY: the buffer is `capacity` bytes long.
    let data = unsafe { std::slice::from_raw_parts(base, capacity) };
    let byte_length = win::bytes::u16_at(data, 0)? as usize & !1;
    let pointer = win::bytes::u64_at(data, 8)? as usize;
    if pointer == 0 || byte_length == 0 {
        return Some(String::new());
    }

    let start = pointer.checked_sub(base as usize)?;
    let text = data.get(start..start.checked_add(byte_length)?)?;
    let units: Vec<u16> = text.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    Some(from_wide(&units))
}

/// The SID of the account this app runs as, as text ("S-1-5-21-...").
pub fn own_user_sid() -> Option<String> {
    sid_text(&query_user_sid(&open_process(PROCESS_QUERY_LIMITED_INFORMATION, std::process::id()))?)
}

/// Revision (1 byte), number of parts (1), authority (6, big-endian), then the parts (4 each).
fn sid_text(sid: &[u8]) -> Option<String> {
    let (revision, count) = (*sid.first()?, *sid.get(1)? as usize);
    let authority = sid.get(2..8)?.iter().fold(0u64, |value, byte| value << 8 | *byte as u64);
    let parts = sid.get(8..8 + count * 4)?.chunks_exact(4).map(|part| u32::from_le_bytes([part[0], part[1], part[2], part[3]]));
    Some(parts.fold(format!("S-{revision}-{authority}"), |text, part| format!("{text}-{part}")))
}

fn query_user_sid(process: &Handle) -> Option<Vec<u8>> {
    if !process.is_valid() {
        return None;
    }

    let mut raw_token: HANDLE = null_mut();
    if unsafe { OpenProcessToken(process.raw(), TOKEN_QUERY, &mut raw_token) } == 0 {
        return None;
    }
    let token = Handle::new(raw_token);

    let mut length = 0u32;
    unsafe { GetTokenInformation(token.raw(), TokenUser, null_mut(), 0, &mut length) };
    if length == 0 || last_error() != ERROR_INSUFFICIENT_BUFFER {
        return None;
    }

    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    if unsafe { GetTokenInformation(token.raw(), TokenUser, buffer.as_mut_ptr().cast(), length, &mut length) } == 0 {
        return None;
    }

    // TOKEN_USER begins with the SID pointer, which leads into the same buffer.
    let sid = buffer[0] as usize as *mut c_void;
    if sid.is_null() {
        return None;
    }

    let sid_length = unsafe { GetLengthSid(sid) } as usize;
    if sid_length == 0 || sid_length > 68 {
        return None;
    }
    // SAFETY: GetLengthSid reported the size of the SID the system just wrote.
    Some(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), sid_length) }.to_vec())
}

/// One EnumWindows pass finds every process with a hung top-level window, instead of a
/// window scan per process.
fn query_hung_processes(hung: &mut Vec<u32>) {
    unsafe extern "system" fn visit(hwnd: HWND, list: LPARAM) -> i32 {
        unsafe {
            if IsWindowVisible(hwnd) == 0 || !GetWindow(hwnd, GW_OWNER).is_null() {
                return 1;
            }

            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != 0 && IsHungAppWindow(hwnd) != 0 {
                // SAFETY: `list` is the Vec passed to EnumWindows below, alive for the call.
                let hung = &mut *(list as *mut Vec<u32>);
                if !hung.contains(&pid) {
                    hung.push(pid);
                }
            }
        }
        1
    }

    hung.clear();
    unsafe { EnumWindows(Some(visit), hung as *mut Vec<u32> as LPARAM) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_samples_produce_sane_rows_for_this_process() {
        let mut sampler = ProcessSampler::new();
        let mut rows = Vec::new();
        sampler.sample(SampleOptions { resolve: true, details: true }, &mut rows);
        // Burn a little CPU so the delta is non-trivial.
        let start = Instant::now();
        let mut spin = 0u64;
        while start.elapsed() < Duration::from_millis(300) {
            spin = spin.wrapping_mul(31).wrapping_add(7);
        }
        std::hint::black_box(spin);
        sampler.sample(SampleOptions { resolve: true, details: true }, &mut rows);

        let me = std::process::id();
        let mine = rows.iter().find(|row| row.pid == me).expect("own process row");
        assert!(rows.len() > 10);
        // Private working set: a fresh process holds a few MB; KB or page counts would fail this.
        assert!(mine.memory > 512 * 1024, "memory {}", mine.memory);
        assert!(mine.thread_count > 0);
        assert!(mine.session_id > 0 || std::env::var("SESSIONNAME").is_err());
        assert!(mine.identity.path().is_some_and(|path| path.to_ascii_lowercase().ends_with(".exe")));
        assert!(mine.identity.user().is_some_and(|user| !user.is_empty()));
        assert!(!mine.identity.command_line().is_empty());
        assert_eq!(mine.identity.architecture(), "x64");
        assert!(mine.identity.affinity().is_some_and(|mask| mask != 0));
        assert!(mine.cpu_percent > 0.0, "cpu {}", mine.cpu_percent);
        assert!(rows.iter().all(|row| (0.0..=100.0).contains(&row.cpu_percent)));
        assert!(rows.iter().all(|row| row.disk_bytes_per_second >= 0.0));
        assert_eq!(mine.status, ProcStatus::Running);
        assert!(!mine.name().to_ascii_lowercase().ends_with(".exe"));
    }

    #[test]
    fn first_sample_without_resolve_opens_nothing_and_pending_catches_up() {
        let mut sampler = ProcessSampler::new();
        let mut rows = Vec::new();
        sampler.sample(SampleOptions::default(), &mut rows);
        let me = std::process::id();
        let mine = rows.iter().find(|row| row.pid == me).expect("own process row").clone();
        assert!(!mine.identity.path_resolved());
        assert_eq!(mine.cpu_percent, 0.0);
        assert!(sampler.resolve_pending(false));
        // The row handed out earlier sees the path, because identities are shared.
        assert!(mine.identity.path().is_some());
        assert!(mine.identity.user().is_none());
        assert!(!sampler.resolve_pending(false));
    }

    #[test]
    fn sids_as_text() {
        let administrators = [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 0x20, 2, 0, 0];
        assert_eq!(sid_text(&administrators).as_deref(), Some("S-1-5-32-544"));
        assert_eq!(sid_text(&administrators[..12]), None);
        assert_eq!(sid_text(&[]), None);
        assert!(own_user_sid().is_some_and(|sid| sid.starts_with("S-1-5-")));
    }

    #[test]
    fn priority_names() {
        let mut text = String::new();
        push_priority_name(&mut text, 8);
        assert_eq!(text, "Normal");
        text.clear();
        push_priority_name(&mut text, 15);
        assert_eq!(text, "15");
    }
}
