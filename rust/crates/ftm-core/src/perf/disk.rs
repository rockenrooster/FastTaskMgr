//! Physical disks, like Windows Task Manager: activity and throughput per disk, the drive
//! letters and file systems each one hosts, and StableBit DrivePool grouping.
//!
//! Logical-volume counters miss virtual volumes whose driver bypasses the volume
//! performance stack (DrivePool), where activity is only visible on the member disks.
//! Activity comes straight from each disk's own counters (IOCTL_DISK_PERFORMANCE), the
//! source the PhysicalDisk performance counters are built on.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetVolumeInformationW, GetVolumePathNamesForVolumeNameW};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTimePrecise;
use windows_sys::Win32::System::Ioctl::{DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE, IOCTL_STORAGE_QUERY_PROPERTY};

use super::DiskSample;
use crate::win::bytes::u32_at;
use crate::win::{QuietDriveErrors, contains_folded, device_io_control, eq_ignore_case, from_wide_nul, open_device, open_physical_drive, to_wide};

// Volume layout and capacity change rarely but cost several file-system calls per drive
// letter, so they refresh on an interval; activity stays per tick.
const INVENTORY_REFRESH: Duration = Duration::from_secs(10);
const UNSEEN_INVENTORY_REFRESH: Duration = Duration::from_secs(60);
const POOL_RETRY: Duration = Duration::from_secs(60);
const FIRST_LAYOUT_WAIT: Duration = Duration::from_millis(100);
pub const MAX_DISK_INDEX: u32 = 63;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VolumeInfo {
    /// `\\?\Volume{guid}\`
    pub guid_path: String,
    pub mount_paths: Vec<String>,
    pub disk_numbers: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
struct DiskInventory {
    /// Drive letters hosted on the disk, as "C:".
    letters: Vec<String>,
    formats: Vec<String>,
    total_bytes: i64,
    free_bytes: i64,
}

#[derive(Clone, Copy)]
struct Counters {
    bytes_read: i64,
    bytes_written: i64,
    idle_time: i64,
    /// Awake time (100 ns) at the read.
    at: u64,
}

impl Counters {
    /// (active percent, read and written bytes per second) since `last`. The driver counts idle
    /// time on the clock that stops while the PC sleeps, but stamps its answer with the wall
    /// clock: measured against that stamp, every disk would read 100% busy after a resume or a
    /// clock correction. Counters that went back belong to another device under the same number.
    fn since(&self, last: &Counters) -> (f64, f64, f64) {
        let (read, written, idle) = (self.bytes_read - last.bytes_read, self.bytes_written - last.bytes_written, self.idle_time - last.idle_time);
        let seconds = self.at.saturating_sub(last.at) as f64 / 10_000_000.0;
        if seconds <= 0.0 || read < 0 || written < 0 || idle < 0 {
            return (0.0, 0.0, 0.0);
        }
        (100.0 - (idle as f64 / 10_000_000.0 / seconds * 100.0).min(100.0), read as f64 / seconds, written as f64 / seconds)
    }
}

#[derive(Debug, Clone, Default)]
struct RawDisk {
    index: u32,
    letters: Vec<String>,
    model: String,
    formats: Vec<String>,
    active_percent: f64,
    read_bytes_per_second: f64,
    write_bytes_per_second: f64,
    total_bytes: i64,
    free_bytes: i64,
}

/// Which disks exist and what is on them.
#[derive(Debug, Default)]
struct Layout {
    present: Vec<u32>,
    models: HashMap<u32, String>,
    inventory: BTreeMap<u32, DiskInventory>,
    pool_members: HashMap<u32, String>,
}

/// Reads the layout on its own thread. These calls go through the mount manager and the file
/// systems, so a failing or waking drive can hold them for seconds or minutes; the sampler
/// keeps the previous layout meanwhile. One request at a time, so a stuck call never piles up.
struct LayoutReader {
    shared: Arc<(Mutex<LayoutExchange>, Condvar)>,
    waiting: bool,
}

#[derive(Default)]
struct LayoutExchange {
    wanted: bool,
    closed: bool,
    layout: Option<Layout>,
}

impl LayoutReader {
    fn start() -> Self {
        let shared: Arc<(Mutex<LayoutExchange>, Condvar)> = Arc::default();
        let theirs = Arc::clone(&shared);
        // Detached: exiting must never wait for a stuck drive.
        let _ = std::thread::Builder::new().name("volumes".into()).spawn(move || Self::run(&theirs.0, &theirs.1));
        Self { shared, waiting: false }
    }

    fn run(exchange: &Mutex<LayoutExchange>, changed: &Condvar) {
        let mut pools = PoolMapper::default();
        loop {
            let Ok(mut request) = exchange.lock().and_then(|guard| changed.wait_while(guard, |exchange| !exchange.wanted && !exchange.closed)) else {
                return;
            };
            if request.closed {
                return;
            }
            request.wanted = false;
            drop(request);
            let layout = read_layout(&mut pools);
            if let Ok(mut answer) = exchange.lock() {
                answer.layout = Some(layout);
            }
            changed.notify_all();
        }
    }

    fn request(&mut self) {
        if let Ok(mut exchange) = self.shared.0.lock() {
            exchange.wanted = true;
            self.waiting = true;
        }
        self.shared.1.notify_all();
    }

    /// The requested layout, if it arrives within `wait`.
    fn take(&mut self, wait: Duration) -> Option<Layout> {
        let guard = self.shared.0.lock().ok()?;
        let (mut exchange, _) = self.shared.1.wait_timeout_while(guard, wait, |exchange| exchange.layout.is_none()).ok()?;
        let layout = exchange.layout.take()?;
        self.waiting = false;
        Some(layout)
    }
}

impl Drop for LayoutReader {
    fn drop(&mut self) {
        if let Ok(mut exchange) = self.shared.0.lock() {
            exchange.closed = true;
        }
        self.shared.1.notify_all();
    }
}

#[derive(Default)]
pub struct DiskSampler {
    layout: Layout,
    reader: Option<LayoutReader>,
    requested: Option<Instant>,
    last_counters: HashMap<u32, Counters>,
}

impl DiskSampler {
    pub fn new() -> Self {
        Self::default()
    }

    /// `shown` is false while no page shows disks; the layout is then read less often.
    pub fn sample(&mut self, shown: bool) -> Vec<DiskSample> {
        self.refresh_layout_if_due(if shown { INVENTORY_REFRESH } else { UNSEEN_INVENTORY_REFRESH });
        let activity = self.sample_activity();

        let layout = &self.layout;
        let indexes: BTreeSet<u32> = layout.inventory.keys().chain(activity.keys()).copied().collect();
        let mut raw = Vec::with_capacity(indexes.len());
        for index in indexes {
            let inventory = layout.inventory.get(&index).cloned().unwrap_or_default();
            let (active_percent, read, write) = activity.get(&index).copied().unwrap_or((0.0, 0.0, 0.0));
            raw.push(RawDisk {
                index,
                letters: inventory.letters,
                model: layout.models.get(&index).cloned().unwrap_or_default(),
                formats: inventory.formats,
                active_percent,
                read_bytes_per_second: read,
                write_bytes_per_second: write,
                total_bytes: inventory.total_bytes,
                free_bytes: inventory.free_bytes,
            });
        }
        build_tiles(&raw, &layout.pool_members)
    }

    /// True until the first layout has been read.
    pub fn layout_pending(&self) -> bool {
        self.layout.present.is_empty() && self.reader.as_ref().is_some_and(|reader| reader.waiting)
    }

    fn refresh_layout_if_due(&mut self, interval: Duration) {
        let reader = self.reader.get_or_insert_with(LayoutReader::start);
        let first = self.requested.is_none();
        if !reader.waiting && self.requested.is_none_or(|at| at.elapsed() >= interval) {
            self.requested = Some(Instant::now());
            reader.request();
        }
        if !reader.waiting {
            return;
        }
        // The first sample waits briefly, so the tiles are complete from the start.
        if let Some(layout) = reader.take(if first { FIRST_LAYOUT_WAIT } else { Duration::ZERO }) {
            self.last_counters.retain(|index, _| layout.present.contains(index));
            self.layout = layout;
        }
    }

    /// Active time and read/write rates per disk index since the previous sample.
    fn sample_activity(&mut self) -> BTreeMap<u32, (f64, f64, f64)> {
        let mut activity = BTreeMap::new();
        for &index in &self.layout.present {
            let Some(now) = read_counters(index) else {
                continue;
            };

            let values = self.last_counters.get(&index).map_or((0.0, 0.0, 0.0), |last| now.since(last));
            self.last_counters.insert(index, now);
            activity.insert(index, values);
        }
        activity
    }
}

/// Which disks exist, and the letters, file systems and capacity on each.
fn read_layout(pools: &mut PoolMapper) -> Layout {
    let present: Vec<u32> = (0..=MAX_DISK_INDEX).filter(|&index| open_physical_drive(index).is_valid()).collect();
    let models: HashMap<u32, String> = present.iter().map(|&index| (index, query_disk_model(index))).collect();

    let _quiet = QuietDriveErrors::new();
    let volumes = query_volumes();
    let mut letters_by_disk: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for volume in &volumes {
        let letter = volume.mount_paths.iter().find(|path| path.len() == 3 && path.as_bytes()[1] == b':').map(|path| path[..2].to_string());
        for disk in &volume.disk_numbers {
            let letters = letters_by_disk.entry(*disk).or_default();
            if let Some(letter) = &letter {
                letters.push(letter.clone());
            }
        }
    }

    let mut inventory = BTreeMap::new();
    for (index, mut letters) in letters_by_disk {
        letters.sort();
        let mut entry = DiskInventory { letters, ..DiskInventory::default() };
        for letter in &entry.letters {
            if let Some(space) = query_drive_space(letter) {
                entry.total_bytes += space.total_bytes;
                entry.free_bytes += space.free_bytes;
                if !entry.formats.contains(&space.format) {
                    entry.formats.push(space.format);
                }
            }
        }
        inventory.insert(index, entry);
    }

    let pool_members = pools.members(volumes, &models, &inventory);
    Layout { present, models, inventory, pool_members }
}

/// Which pool each member disk belongs to. Pool member volumes carry a "PoolPart.*" folder at
/// their root; most have no drive letter, but one may be given to use the disk directly too. Attribution to a specific pool compares
/// top-level folder names inside the PoolPart with each pool root. Listing those folders
/// touches every member disk (and the last-access times on it), so once it has given an answer
/// it is only done again when the volumes or letters change.
#[derive(Default)]
struct PoolMapper {
    volumes: Vec<VolumeInfo>,
    pool_letters: Vec<String>,
    members: HashMap<u32, String>,
    mapped: Option<Instant>,
}

impl PoolMapper {
    fn members(&mut self, volumes: Vec<VolumeInfo>, models: &HashMap<u32, String>, inventory: &BTreeMap<u32, DiskInventory>) -> HashMap<u32, String> {
        let mut pool_letters: Vec<String> = Vec::new();
        for (index, disk) in inventory {
            if models.get(index).is_some_and(|model| is_pool_disk(model)) {
                for letter in &disk.letters {
                    if !pool_letters.iter().any(|known| eq_ignore_case(known, letter)) {
                        pool_letters.push(letter.clone());
                    }
                }
            }
        }
        // A pool with no members found may just not be ready yet, or needs elevation to read.
        let retry = self.members.is_empty() && self.mapped.is_none_or(|at| at.elapsed() >= POOL_RETRY);
        if volumes != self.volumes || pool_letters != self.pool_letters || retry {
            self.mapped = Some(Instant::now());
            self.members = build_pool_member_map(&pool_letters, &volumes);
            self.volumes = volumes;
            self.pool_letters = pool_letters;
        }
        self.members.clone()
    }
}

fn build_tiles(raw: &[RawDisk], pool_members: &HashMap<u32, String>) -> Vec<DiskSample> {
    let mut ordered: Vec<&RawDisk> = raw.iter().collect();
    // Lettered disks first, in letter order; then the rest by index.
    ordered.sort_by(|a, b| {
        let key = |disk: &RawDisk| disk.letters.first().cloned().unwrap_or_else(|| "\u{ffff}".to_string());
        key(a).cmp(&key(b)).then(a.index.cmp(&b.index))
    });

    let mut tiles = Vec::with_capacity(ordered.len());
    for disk in ordered {
        if disk.letters.is_empty() && pool_members.contains_key(&disk.index) {
            continue; // shown nested under its pool tile; with a letter it has its own as well
        }

        let members: Vec<&RawDisk> = if disk.letters.is_empty() || !is_pool_disk(&disk.model) {
            Vec::new()
        } else {
            raw.iter()
                .filter(|candidate| pool_members.get(&candidate.index).is_some_and(|pool| disk.letters.iter().any(|letter| eq_ignore_case(letter, pool))))
                .collect()
        };
        if members.is_empty() {
            tiles.push(standalone_sample(disk));
            continue;
        }

        tiles.push(DiskSample {
            key: format!("disk:{}", disk.index),
            name: format!("Pool ({})", disk.letters.join(" ")),
            kind: kind(disk),
            active_percent: members.iter().map(|member| member.active_percent).fold(0.0, f64::max),
            read_bytes_per_second: members.iter().map(|member| member.read_bytes_per_second).sum(),
            write_bytes_per_second: members.iter().map(|member| member.write_bytes_per_second).sum(),
            used_bytes: disk.total_bytes - disk.free_bytes,
            free_bytes: disk.free_bytes,
            total_bytes: disk.total_bytes,
            disk_index: disk.index,
            members: members.into_iter().map(standalone_sample).collect(),
        });
    }
    tiles
}

fn standalone_sample(disk: &RawDisk) -> DiskSample {
    let label = if disk.letters.is_empty() { disk.model.clone() } else { disk.letters.join(" ") };
    DiskSample {
        key: format!("disk:{}", disk.index),
        name: if label.is_empty() { format!("Disk {}", disk.index) } else { format!("Disk {} ({label})", disk.index) },
        kind: kind(disk),
        active_percent: disk.active_percent,
        read_bytes_per_second: disk.read_bytes_per_second,
        write_bytes_per_second: disk.write_bytes_per_second,
        used_bytes: disk.total_bytes - disk.free_bytes,
        free_bytes: disk.free_bytes,
        total_bytes: disk.total_bytes,
        disk_index: disk.index,
        members: Vec::new(),
    }
}

fn kind(disk: &RawDisk) -> String {
    if disk.formats.is_empty() {
        return disk.model.clone();
    }

    let file_systems = disk.formats.join(", ");
    if disk.model.is_empty() { file_systems } else { format!("{} ({file_systems})", disk.model) }
}

fn is_pool_disk(model: &str) -> bool {
    contains_folded(model, "COVECUBE") || contains_folded(model, "COVEFS")
}

/// Time since the system started, without the time it spent asleep, in 100 ns units.
fn awake_time() -> u64 {
    let mut time = 0u64;
    unsafe { QueryUnbiasedInterruptTimePrecise(&mut time) };
    time
}

fn read_counters(index: u32) -> Option<Counters> {
    let device = open_physical_drive(index);
    if !device.is_valid() {
        return None;
    }

    let mut performance: DISK_PERFORMANCE = unsafe { std::mem::zeroed() };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            device.raw(),
            IOCTL_DISK_PERFORMANCE,
            std::ptr::null(),
            0,
            (&mut performance as *mut DISK_PERFORMANCE).cast::<c_void>(),
            size_of::<DISK_PERFORMANCE>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(Counters {
        bytes_read: performance.BytesRead,
        bytes_written: performance.BytesWritten,
        idle_time: performance.IdleTime,
        at: awake_time(),
    })
}

/// Reads the vendor and product string of a physical disk.
pub fn query_disk_model(disk_index: u32) -> String {
    let device = open_physical_drive(disk_index);
    // STORAGE_PROPERTY_QUERY: PropertyId = StorageDeviceProperty (0), QueryType = standard (0).
    let query = [0u8; 12];
    let mut output = [0u8; 1024];
    let Some(returned) = device_io_control(&device, IOCTL_STORAGE_QUERY_PROPERTY, &query, &mut output).filter(|returned| *returned >= 36) else {
        return String::new();
    };

    // STORAGE_DEVICE_DESCRIPTOR: ANSI strings located by byte offsets at 12 (vendor) and 16 (product).
    let descriptor = &output[..returned];
    let vendor = ansi_string_at(descriptor, u32_at(descriptor, 12).unwrap_or(0) as usize);
    let product = ansi_string_at(descriptor, u32_at(descriptor, 16).unwrap_or(0) as usize);
    // Descriptors pad with spaces and underscores ("CoveFsDisk_____"); normalize.
    format!("{vendor} {product}").split([' ', '_']).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

fn ansi_string_at(data: &[u8], offset: usize) -> String {
    if offset == 0 || offset >= data.len() {
        return String::new();
    }

    let text = &data[offset..];
    let end = text.iter().position(|&byte| byte == 0).unwrap_or(text.len());
    text[..end].iter().map(|&byte| byte as char).collect::<String>().trim().to_string()
}

pub fn query_volumes() -> Vec<VolumeInfo> {
    let mut volumes = Vec::new();
    let mut name = [0u16; 260];
    let find = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if find == INVALID_HANDLE_VALUE || find.is_null() {
        return volumes;
    }

    loop {
        let guid_path = from_wide_nul(&name);
        volumes.push(VolumeInfo { mount_paths: query_volume_mount_paths(&guid_path), disk_numbers: query_volume_disk_numbers(&guid_path), guid_path });
        if unsafe { FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) } == 0 {
            break;
        }
    }

    unsafe { FindVolumeClose(find) };
    volumes
}

fn query_volume_mount_paths(guid_path: &str) -> Vec<String> {
    let mut buffer = vec![0u16; 1024];
    let mut length = 0u32;
    if unsafe { GetVolumePathNamesForVolumeNameW(to_wide(guid_path).as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32, &mut length) } == 0 || length <= 1 {
        return Vec::new();
    }

    buffer[..(length as usize).min(buffer.len())].split(|&unit| unit == 0).filter(|part| !part.is_empty()).map(String::from_utf16_lossy).collect()
}

fn query_volume_disk_numbers(guid_path: &str) -> Vec<u32> {
    const MAX_EXTENTS: usize = 16;
    const HEADER: usize = 8;
    const EXTENT: usize = 24;
    let volume = open_device(guid_path.trim_end_matches('\\'));
    let mut buffer = [0u8; HEADER + MAX_EXTENTS * EXTENT];
    let Some(returned) = device_io_control(&volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], &mut buffer).filter(|returned| *returned >= HEADER) else {
        return Vec::new();
    };

    let data = &buffer[..returned];
    let count = (u32_at(data, 0).unwrap_or(0) as usize).min(MAX_EXTENTS);
    let mut disks = Vec::new();
    for index in 0..count {
        if let Some(disk) = u32_at(data, HEADER + index * EXTENT) {
            if !disks.contains(&disk) {
                disks.push(disk);
            }
        }
    }
    disks
}

struct DriveSpace {
    total_bytes: i64,
    free_bytes: i64,
    format: String,
}

/// Capacity, space free to this user and file system of a lettered drive; `None` when the
/// drive is not ready.
fn query_drive_space(letter: &str) -> Option<DriveSpace> {
    let root = to_wide(&format!("{letter}\\"));
    let mut format = [0u16; 64];
    let ready = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            format.as_mut_ptr(),
            format.len() as u32,
        )
    };
    if ready == 0 {
        return None;
    }

    let (mut free_to_caller, mut total, mut total_free) = (0u64, 0u64, 0u64);
    if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free_to_caller, &mut total, &mut total_free) } == 0 {
        return None;
    }

    Some(DriveSpace { total_bytes: total.min(i64::MAX as u64) as i64, free_bytes: free_to_caller.min(i64::MAX as u64) as i64, format: from_wide_nul(&format) })
}

fn build_pool_member_map(pool_letters: &[String], volumes: &[VolumeInfo]) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    if pool_letters.is_empty() {
        return map;
    }

    let pool_root_dirs: Vec<(String, HashSet<String>)> =
        pool_letters.iter().map(|letter| (letter.clone(), top_level_directory_names(&format!("{letter}\\")))).collect();

    for volume in volumes {
        if is_pool_root(volume, pool_letters) || volume.disk_numbers.is_empty() {
            continue;
        }

        let Some(pool_part) = first_pool_part(&volume.guid_path) else {
            continue;
        };
        let Some(pool) = attribute_pool(&pool_root_dirs, &top_level_directory_names(&pool_part)) else {
            continue;
        };
        for disk in &volume.disk_numbers {
            map.insert(*disk, pool.clone());
        }
    }
    map
}

/// The pool's own volume, which is not one of its members.
fn is_pool_root(volume: &VolumeInfo, pool_letters: &[String]) -> bool {
    volume.mount_paths.iter().any(|path| pool_letters.iter().any(|letter| eq_ignore_case(path.trim_end_matches('\\'), letter)))
}

fn first_pool_part(volume_root: &str) -> Option<String> {
    let mut parts: Vec<String> = std::fs::read_dir(volume_root)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.len() > 9 && name.get(..9).is_some_and(|start| start.eq_ignore_ascii_case("PoolPart.")))
        .collect();
    parts.sort();
    parts.into_iter().next().map(|name| format!("{volume_root}{name}"))
}

fn attribute_pool(pool_root_dirs: &[(String, HashSet<String>)], member_dirs: &HashSet<String>) -> Option<String> {
    if let [(only, _)] = pool_root_dirs {
        return Some(only.clone());
    }

    let mut best = None;
    let mut best_score = 0;
    let mut tie = false;
    for (letter, root_dirs) in pool_root_dirs {
        let score = member_dirs.iter().filter(|name| root_dirs.contains(*name)).count();
        if score > best_score {
            best = Some(letter.clone());
            best_score = score;
            tie = false;
        } else if score == best_score && score > 0 {
            tie = true;
        }
    }
    if tie { None } else { best }
}

/// Lowercased names of the folders directly under `root`, minus system and hidden-style ones.
fn top_level_directory_names(root: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return names;
    };

    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if let Ok(name) = entry.file_name().into_string() {
            if !name.is_empty() && !name.starts_with('.') && !name.starts_with('$') && !name.eq_ignore_ascii_case("System Volume Information") {
                names.insert(name.to_lowercase());
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(index: u32, letters: &[&str], model: &str, active: f64) -> RawDisk {
        RawDisk {
            index,
            letters: letters.iter().map(|letter| letter.to_string()).collect(),
            model: model.into(),
            formats: if letters.is_empty() { vec![] } else { vec!["NTFS".into()] },
            active_percent: active,
            read_bytes_per_second: 100.0 * (index + 1) as f64,
            write_bytes_per_second: 10.0 * (index + 1) as f64,
            total_bytes: 1000,
            free_bytes: 400,
        }
    }

    #[test]
    fn tiles_are_ordered_by_letter_then_index_and_named_like_task_manager() {
        let raw = [disk(0, &["D:"], "Samsung SSD", 5.0), disk(1, &["C:"], "WD Black", 7.0), disk(2, &[], "USB Stick", 0.0), disk(3, &[], "", 0.0)];
        let tiles = build_tiles(&raw, &HashMap::new());
        assert_eq!(tiles.iter().map(|tile| tile.name.as_str()).collect::<Vec<_>>(), ["Disk 1 (C:)", "Disk 0 (D:)", "Disk 2 (USB Stick)", "Disk 3"]);
        assert_eq!(tiles[0].kind, "WD Black (NTFS)");
        assert_eq!(tiles[2].kind, "USB Stick");
        assert_eq!(tiles[0].key, "disk:1");
        assert_eq!(tiles[0].used_bytes, 600);
    }

    #[test]
    fn pool_members_nest_under_their_pool() {
        let raw = [disk(0, &["C:"], "NVMe", 3.0), disk(1, &[], "HGST A", 40.0), disk(2, &[], "HGST B", 70.0), disk(5, &["P:"], "COVECUBE CoveFsDisk", 0.0)];
        let members = HashMap::from([(1, "P:".to_string()), (2, "p:".to_string())]);
        let tiles = build_tiles(&raw, &members);
        assert_eq!(tiles.len(), 2);
        let pool = &tiles[1];
        assert_eq!(pool.name, "Pool (P:)");
        assert_eq!(pool.active_percent, 70.0);
        assert_eq!(pool.read_bytes_per_second, 200.0 + 300.0);
        assert_eq!(pool.members.iter().map(|member| member.name.as_str()).collect::<Vec<_>>(), ["Disk 1 (HGST A)", "Disk 2 (HGST B)"]);
    }

    #[test]
    fn a_pool_member_with_a_letter_is_shown_in_both_places() {
        let raw = [disk(3, &[], "INTEL", 10.0), disk(4, &["S:"], "SPCC", 60.0), disk(6, &["D:"], "COVECUBE CoveFsDisk", 0.0)];
        let members = HashMap::from([(3, "D:".to_string()), (4, "D:".to_string())]);
        let tiles = build_tiles(&raw, &members);
        assert_eq!(tiles.iter().map(|tile| tile.name.as_str()).collect::<Vec<_>>(), ["Pool (D:)", "Disk 4 (S:)"]);
        assert_eq!(tiles[0].members.iter().map(|member| member.name.as_str()).collect::<Vec<_>>(), ["Disk 3 (INTEL)", "Disk 4 (S:)"]);
        assert_eq!(tiles[0].active_percent, 60.0);
    }

    #[test]
    fn members_are_found_with_and_without_a_letter() {
        let root = std::env::temp_dir().join(format!("ftm-members-{}", std::process::id()));
        let volume = |name: &str, mount: &[&str], disk: u32| {
            std::fs::create_dir_all(root.join(name).join("PoolPart.0f3c")).expect("folder");
            VolumeInfo { guid_path: format!("{}\\", root.join(name).display()), mount_paths: mount.iter().map(|path| path.to_string()).collect(), disk_numbers: vec![disk] }
        };
        let volumes = [volume("hidden", &[], 3), volume("lettered", &["S:\\"], 4), volume("pool", &["?:\\"], 6)];
        let map = build_pool_member_map(&["?:".to_string()], &volumes);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(map, HashMap::from([(3, "?:".to_string()), (4, "?:".to_string())]));
    }

    #[test]
    fn a_pool_without_readable_members_stays_a_flat_tile() {
        let raw = [disk(5, &["P:"], "COVECUBE CoveFsDisk", 0.0), disk(1, &[], "HGST A", 40.0)];
        let tiles = build_tiles(&raw, &HashMap::new());
        assert_eq!(tiles.len(), 2);
        assert!(tiles.iter().all(|tile| tile.members.is_empty()));
    }

    #[test]
    fn pool_folders_are_found_beside_folders_with_any_name() {
        // Byte 9 of the first name falls inside a character.
        let root = std::env::temp_dir().join(format!("ftm-pool-{}", std::process::id()));
        for name in ["Фотографии", "写真と動画", "poolpart.0f3c", "Short"] {
            std::fs::create_dir_all(root.join(name)).expect("folder");
        }
        let volume_root = format!("{}\\", root.display());
        let found = first_pool_part(&volume_root);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found, Some(format!("{volume_root}poolpart.0f3c")));
    }

    #[test]
    fn pool_attribution_needs_a_clear_winner() {
        let roots = vec![
            ("P:".to_string(), HashSet::from(["movies".to_string(), "music".to_string()])),
            ("Q:".to_string(), HashSet::from(["backups".to_string()])),
        ];
        assert_eq!(attribute_pool(&roots, &HashSet::from(["music".to_string()])), Some("P:".to_string()));
        assert_eq!(attribute_pool(&roots, &HashSet::from(["music".to_string(), "backups".to_string()])), None);
        assert_eq!(attribute_pool(&roots, &HashSet::new()), None);
        assert_eq!(attribute_pool(&roots[..1], &HashSet::new()), Some("P:".to_string()));
    }

    #[test]
    fn rates_survive_counter_resets_and_long_gaps() {
        let at = |awake: u64, read: i64, idle_seconds: f64| Counters { bytes_read: read, bytes_written: 0, idle_time: (idle_seconds * 1e7) as i64, at: awake * 10_000_000 };
        assert_eq!(at(1, 500, 0.75).since(&at(0, 0, 0.0)), (25.0, 500.0, 0.0));
        // Another device under the same number: its counters start again.
        assert_eq!(at(11, 10, 0.5).since(&at(10, 9_000, 7_200.0)), (0.0, 0.0, 0.0));
    }

    #[test]
    fn live_disks_have_models_and_volumes() {
        let mut sampler = DiskSampler::new();
        let first = sampler.sample(true);
        assert!(!first.is_empty());
        assert!(first.iter().any(|tile| tile.total_bytes > 0));
        assert!(!query_volumes().is_empty());
        std::thread::sleep(Duration::from_millis(200));
        let second = sampler.sample(true);
        assert!(second.iter().all(|tile| (0.0..=100.0).contains(&tile.active_percent)));
        assert!(second.iter().all(|tile| tile.read_bytes_per_second >= 0.0 && tile.write_bytes_per_second >= 0.0));
    }
}
