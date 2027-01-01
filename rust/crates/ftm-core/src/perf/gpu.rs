//! GPU utilization, memory and temperature. Needs no elevation and no vendor library.
//!
//! * Utilization, also of each process, comes from the "GPU Engine" counter set (per-process
//!   running time of every engine), read in one PerfLib call. Asking the graphics kernel engine
//!   by engine works too and is kept as the fallback, but each of those queries reaches into the
//!   display driver and measured about half a millisecond apiece on an AMD card.
//! * Memory comes from the graphics kernel's segment statistics, which are cheap.
//! * Temperature comes from the adapter performance data, the source Task Manager uses.
//!
//! Every graphics card is told apart by its LUID, which the counters' instance names carry too.
//! It changes when Windows or the driver restarts.

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::hash::{BuildHasherDefault, Hasher};
use std::time::{Duration, Instant};

use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMT_ADAPTER_PERFDATA, D3DKMT_ADAPTERADDRESS, D3DKMT_ADAPTERINFO, D3DKMT_ADAPTERREGISTRYINFO, D3DKMT_CLOSEADAPTER, D3DKMT_ENUMADAPTERS2,
    D3DKMT_NODEMETADATA, D3DKMT_QUERYADAPTERINFO, D3DKMT_QUERYSTATISTICS, D3DKMT_QUERYSTATISTICS_ADAPTER, D3DKMT_QUERYSTATISTICS_NODE,
    D3DKMT_QUERYSTATISTICS_SEGMENT, D3DKMT_SEGMENTSIZEINFO, D3DKMTCloseAdapter, D3DKMTEnumAdapters2, D3DKMTQueryAdapterInfo, D3DKMTQueryStatistics,
    DXGK_ENGINE_TYPE_OTHER, KMTQAITYPE_ADAPTERADDRESS, KMTQAITYPE_ADAPTERPERFDATA, KMTQAITYPE_ADAPTERREGISTRYINFO, KMTQAITYPE_ADAPTERTYPE,
    KMTQAITYPE_GETSEGMENTSIZE, KMTQAITYPE_NODEMETADATA,
};
use windows_sys::Win32::Foundation::LUID;

use crate::win::from_wide_nul;
use crate::win::perflib::{GPU_ENGINE_RUNNING_TIME, PerfQuery};
use crate::win::registry::{Hive, RegKey, TYPE_BINARY, TYPE_DWORD, TYPE_QWORD, TYPE_SZ, View, utf16_units};

const MAX_ADAPTERS: usize = 16;
const ADAPTER_REFRESH: Duration = Duration::from_secs(30);

/// Engine type names as they appear in the counters' instance names.
const ENGINE_TYPE_NAMES: [&str; 10] = ["Other", "3D", "VideoDecode", "VideoEncode", "VideoProcessing", "SceneAssembly", "Copy", "Overlay", "Crypto", "VideoCodec"];

#[derive(Debug, Clone, PartialEq)]
pub struct GpuInfo {
    pub name: String,
    pub dedicated_memory_total_bytes: i64,
}

/// Sums utilization per adapter and engine type ("3D", "Copy", ...) and reports the busiest type.
#[derive(Default)]
pub struct EngineTotals {
    by_type: Vec<EngineType>,
    pub instance_count: u32,
}

struct EngineType {
    luid: u64,
    name: Vec<u16>,
    sum: f64,
}

impl EngineTotals {
    pub fn clear(&mut self) {
        for engine_type in &mut self.by_type {
            engine_type.sum = 0.0;
        }
        self.instance_count = 0;
    }

    /// `instance` is a counter instance name such as
    /// `pid_1234_luid_0x0_0x1A2B_phys_0_eng_0_engtype_3D`.
    pub fn add(&mut self, instance: &[u16], percent: f64) {
        let engine_type = self.instance_index(instance);
        self.add_to(engine_type, percent);
    }

    /// Which of the sums an instance belongs to. It stays the same from one collection to the next.
    fn instance_index(&mut self, instance: &[u16]) -> usize {
        self.type_index(luid_of(instance), engine_type_of(instance))
    }

    fn type_index(&mut self, luid: u64, name: &[u16]) -> usize {
        self.by_type.iter().position(|known| known.luid == luid && known.name == name).unwrap_or_else(|| {
            self.by_type.push(EngineType { luid, name: name.to_vec(), sum: 0.0 });
            self.by_type.len() - 1
        })
    }

    fn add_to(&mut self, type_index: usize, percent: f64) {
        self.instance_count += 1;
        self.by_type[type_index].sum += percent.max(0.0);
    }

    /// Of one adapter, or of all of them.
    pub fn busiest(&self, luid: Option<u64>) -> f64 {
        self.by_type.iter().filter(|known| luid.is_none_or(|luid| known.luid == luid)).map(|known| known.sum).fold(0.0, f64::max)
    }
}

fn engine_type_of(instance: &[u16]) -> &[u16] {
    const MARKER: [u16; 8] = [b'e' as u16, b'n' as u16, b'g' as u16, b't' as u16, b'y' as u16, b'p' as u16, b'e' as u16, b'_' as u16];
    match instance.windows(MARKER.len()).position(|window| window == MARKER) {
        Some(start) => &instance[start + MARKER.len()..],
        None => instance,
    }
}

/// The process an instance is about; 0 when the name does not say.
fn pid_of(instance: &[u16]) -> u32 {
    const START: [u16; 4] = [b'p' as u16, b'i' as u16, b'd' as u16, b'_' as u16];
    let digits = instance.strip_prefix(&START).unwrap_or(&[]).iter().map_while(|unit| char::from_u32(*unit as u32)?.to_digit(10));
    digits.fold(0, |pid, digit| pid.wrapping_mul(10).wrapping_add(digit))
}

/// The adapter an instance is about, from `luid_0x<high>_0x<low>`; 0 when the name does not say.
fn luid_of(instance: &[u16]) -> u64 {
    const MARKER: [u16; 7] = [b'l' as u16, b'u' as u16, b'i' as u16, b'd' as u16, b'_' as u16, b'0' as u16, b'x' as u16];
    const SEPARATOR: [u16; 3] = [b'_' as u16, b'0' as u16, b'x' as u16];
    let hex = |units: &[u16]| {
        let digits = units.iter().map_while(|unit| char::from_u32(*unit as u32)?.to_digit(16));
        digits.fold((0u32, 0), |(value, length), digit| (value << 4 | digit, length + 1))
    };
    let Some(start) = instance.windows(MARKER.len()).position(|window| window == MARKER) else {
        return 0;
    };
    let rest = &instance[start + MARKER.len()..];
    let (high, length) = hex(rest);
    rest[length..].strip_prefix(&SEPARATOR).map_or(0, |low| (high as u64) << 32 | hex(low).0 as u64)
}

fn luid_value(luid: LUID) -> u64 {
    (luid.HighPart as u32 as u64) << 32 | luid.LowPart as u64
}

/// Busiest engine type of a set of (instance name, percent) samples.
pub fn busiest_engine_percent<'a>(samples: impl IntoIterator<Item = (&'a str, f64)>) -> f64 {
    let mut totals = EngineTotals::default();
    for (name, percent) in samples {
        let wide: Vec<u16> = name.encode_utf16().collect();
        totals.add(&wide, percent);
    }
    totals.busiest(None)
}

/// Utilization from the "GPU Engine" counter set: one call returns the running time of
/// every engine on behalf of every process.
struct EngineCounters {
    query: PerfQuery,
    // By a hash of the instance name. Per-instance deltas matter: summing raw times first would
    // drop to zero for a tick whenever any GPU-using process exits.
    last: HashMap<u64, Instance, BuildHasherDefault<Hashed>>,
    last_time: i64,
    generation: u64,
    totals: EngineTotals,
    /// The processes that used the GPU since the previous collection, each with the utilization
    /// of the engine it used most, which is what Task Manager shows for a process.
    processes: Vec<(u32, f64)>,
}

/// One engine's work for one process. There are hundreds and their names are long, so what a name
/// says is only read when it first appears.
struct Instance {
    pid: u32,
    /// Index into the totals.
    engine_type: usize,
    running_time: u64,
    /// The last collection that had it.
    seen: u64,
}

/// For keys that are hashes already.
#[derive(Default)]
struct Hashed(u64);

impl Hasher for Hashed {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("only u64 keys");
    }

    fn write_u64(&mut self, hash: u64) {
        self.0 = hash;
    }
}

impl EngineCounters {
    fn open() -> Option<Self> {
        Some(Self { query: PerfQuery::open(&GPU_ENGINE_RUNNING_TIME)?, last: HashMap::default(), last_time: 0, generation: 0, totals: EngineTotals::default(), processes: Vec::new() })
    }

    /// Whether it tells of an adapter for the first time.
    fn sample(&mut self) -> bool {
        let Self { query, last, last_time, generation, totals, processes } = self;
        let Some(collection) = query.collect() else {
            totals.clear();
            return false;
        };
        let elapsed = if *last_time == 0 { 0.0 } else { (collection.time_100ns - *last_time) as f64 };
        *last_time = collection.time_100ns;
        *generation += 1;
        let current = *generation;

        let known_types = totals.by_type.len();
        totals.clear();
        processes.clear();
        collection.for_each(|name, running_time| {
            let instance = last.entry(hash_of(name)).or_insert_with(|| Instance { pid: pid_of(name), engine_type: totals.instance_index(name), running_time, seen: 0 });
            let percent = if elapsed > 0.0 && instance.seen + 1 == current { running_time.saturating_sub(instance.running_time) as f64 / elapsed * 100.0 } else { 0.0 };
            (instance.running_time, instance.seen) = (running_time, current);
            totals.add_to(instance.engine_type, percent);
            if percent > 0.0 {
                let percent = percent.min(100.0);
                match processes.iter_mut().find(|(pid, _)| *pid == instance.pid) {
                    Some((_, busiest)) => *busiest = busiest.max(percent),
                    None => processes.push((instance.pid, percent)),
                }
            }
        });

        if last.len() > totals.instance_count as usize {
            last.retain(|_, instance| instance.seen == current);
        }
        let (known, new) = totals.by_type.split_at(known_types);
        new.iter().any(|new| !known.iter().any(|known| known.luid == new.luid))
    }
}

/// Four characters at a time: this runs over some 30 KB of names in every sample.
fn hash_of(name: &[u16]) -> u64 {
    let hash = name.chunks(4).fold(name.len() as u64, |hash, units| {
        let word = units.iter().fold(0, |word, unit| word << 16 | *unit as u64);
        (hash.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95)
    });
    hash ^ hash >> 32
}

enum EngineSource {
    Unprobed,
    Counters(EngineCounters),
    /// The counter set is missing: ask the graphics kernel for each engine.
    Kernel,
}

struct Node {
    /// Index into `GpuSampler::kernel_totals`.
    engine_type: usize,
    last_running_time: Option<i64>,
}

struct Adapter {
    luid: LUID,
    nodes: Vec<Node>,
    segment_count: u32,
    /// `None` for what is no graphics card: software renderers and virtual displays.
    card: Option<Card>,
}

/// A graphics card, integrated or not.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub luid: u64,
    pub info: GpuInfo,
    /// PCI bus, device and function: unlike the LUID, they last.
    address: (u32, u32, u32),
}

pub struct GpuSampler {
    engines: EngineSource,
    adapters: Vec<Adapter>,
    kernel_totals: EngineTotals,
    refreshed: Option<Instant>,
    last_sample: Option<Instant>,
}

impl Default for GpuSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuSampler {
    /// Opens the engine counters, the slow part of the first sample.
    pub fn open(&mut self) {
        if matches!(self.engines, EngineSource::Unprobed) {
            self.engines = EngineCounters::open().map_or(EngineSource::Kernel, EngineSource::Counters);
        }
    }

    pub fn new() -> Self {
        Self { engines: EngineSource::Unprobed, adapters: Vec::new(), kernel_totals: EngineTotals::default(), refreshed: None, last_sample: None }
    }

    /// Uses the graphics kernel for utilization even when the counter set exists (probe only).
    pub fn with_kernel_engines() -> Self {
        Self { engines: EngineSource::Kernel, ..Self::new() }
    }

    /// False when the system reports no GPU engines at all.
    pub fn sample(&mut self) -> bool {
        self.open();
        // A driver that restarted has another LUID, and the counters are the first to know.
        let new_adapter = match &mut self.engines {
            EngineSource::Counters(counters) => counters.sample(),
            _ => false,
        };
        if new_adapter || self.refreshed.is_none_or(|at| at.elapsed() >= ADAPTER_REFRESH) {
            self.refresh_adapters();
        }
        if matches!(self.engines, EngineSource::Kernel) {
            self.sample_kernel_engines();
        }
        self.totals().instance_count > 0
    }

    /// The graphics cards the last sample found, in the order of their place in the computer.
    pub fn cards(&self) -> impl Iterator<Item = &Card> {
        self.adapters.iter().filter_map(|adapter| adapter.card.as_ref())
    }

    /// Utilization of the busiest engine type, summed across that type's engines, of one adapter
    /// or of all of them.
    pub fn busiest_percent(&self, luid: Option<u64>) -> f64 {
        self.totals().busiest(luid).clamp(0.0, 100.0)
    }

    fn totals(&self) -> &EngineTotals {
        match &self.engines {
            EngineSource::Counters(counters) => &counters.totals,
            _ => &self.kernel_totals,
        }
    }

    /// The processes that used the GPU before the last sample, with the utilization of the engine
    /// each used most. `None` when Windows does not tell.
    pub fn processes(&self) -> Option<&[(u32, f64)]> {
        match &self.engines {
            EngineSource::Counters(counters) => Some(&counters.processes),
            _ => None,
        }
    }

    /// (dedicated, shared) bytes in use, of one of the adapters the last sample found or of all.
    pub fn memory(&self, luid: Option<u64>) -> (i64, i64) {
        let (mut dedicated, mut shared) = (0, 0);
        for adapter in self.adapters.iter().filter(|adapter| luid.is_none_or(|luid| luid_value(adapter.luid) == luid)) {
            for segment in 0..adapter.segment_count {
                if let Some((resident, aperture)) = query_segment(adapter.luid, segment) {
                    // Aperture segments are system memory shared with the GPU.
                    if aperture {
                        shared += resident;
                    } else {
                        dedicated += resident;
                    }
                }
            }
        }
        (dedicated, shared)
    }

    fn sample_kernel_engines(&mut self) {
        let now = Instant::now();
        let elapsed_100ns = self.last_sample.map_or(0.0, |last| (now - last).as_secs_f64() * 10_000_000.0);
        self.last_sample = Some(now);
        self.kernel_totals.clear();

        for adapter in &mut self.adapters {
            for (node_id, node) in adapter.nodes.iter_mut().enumerate() {
                let mut percent = 0.0;
                if let Some(running_time) = query_node_running_time(adapter.luid, node_id as u32) {
                    if let Some(last) = node.last_running_time.filter(|_| elapsed_100ns > 0.0) {
                        percent = ((running_time - last).max(0) as f64 / elapsed_100ns * 100.0).clamp(0.0, 100.0);
                    }
                    node.last_running_time = Some(running_time);
                }
                self.kernel_totals.add_to(node.engine_type, percent);
            }
        }
    }

    fn refresh_adapters(&mut self) {
        self.refreshed = Some(Instant::now());
        let need_nodes = matches!(self.engines, EngineSource::Kernel);
        let previous = std::mem::take(&mut self.adapters);

        for info in enumerate_adapters() {
            let luid = info.AdapterLuid;
            let known = previous.iter().find(|adapter| luid_value(adapter.luid) == luid_value(luid));
            let card = known.and_then(|adapter| adapter.card.clone()).or_else(|| query_card(&info));
            // A card stays listed while it has no statistics to give.
            if let Some((node_count, segment_count)) = query_adapter_counts(luid).or(card.as_ref().map(|_| (0, 0))) {
                let mut nodes = Vec::new();
                for node_id in 0..if need_nodes { node_count } else { 0 } {
                    let name: Vec<u16> = query_engine_name(info.hAdapter, node_id).encode_utf16().collect();
                    let engine_type = self.kernel_totals.type_index(luid_value(luid), &name);
                    // Keep the running time across refreshes so the next delta stays valid.
                    let last_running_time = known.and_then(|adapter| adapter.nodes.get(node_id as usize)).and_then(|node| node.last_running_time);
                    nodes.push(Node { engine_type, last_running_time });
                }
                self.adapters.push(Adapter { luid, nodes, segment_count, card });
            }
            close_adapter(info.hAdapter);
        }
        self.adapters.sort_by_key(|adapter| adapter.card.as_ref().map(|card| card.address));
    }
}

/// Enumerates display adapters. Every returned handle must be closed.
fn enumerate_adapters() -> Vec<D3DKMT_ADAPTERINFO> {
    let mut adapters: [D3DKMT_ADAPTERINFO; MAX_ADAPTERS] = unsafe { std::mem::zeroed() };
    let mut enumeration = D3DKMT_ENUMADAPTERS2 { NumAdapters: MAX_ADAPTERS as u32, pAdapters: adapters.as_mut_ptr() };
    if unsafe { D3DKMTEnumAdapters2(&mut enumeration) } != 0 {
        return Vec::new();
    }
    adapters[..(enumeration.NumAdapters as usize).min(MAX_ADAPTERS)].to_vec()
}

fn close_adapter(handle: u32) {
    let close = D3DKMT_CLOSEADAPTER { hAdapter: handle };
    unsafe { D3DKMTCloseAdapter(&close) };
}

/// Fills `data` with what the graphics kernel knows of an adapter.
fn query_adapter_info<T>(adapter: u32, kind: i32, data: &mut T) -> bool {
    let mut query =
        D3DKMT_QUERYADAPTERINFO { hAdapter: adapter, Type: kind, pPrivateDriverData: (data as *mut T).cast::<c_void>(), PrivateDriverDataSize: size_of::<T>() as u32 };
    unsafe { D3DKMTQueryAdapterInfo(&mut query) == 0 }
}

/// `D3DKMT_ADAPTERTYPE`: one that renders, and neither in software nor for a virtual display.
fn is_graphics_card(adapter_type: u32) -> bool {
    const RENDER_SUPPORTED: u32 = 1;
    const SOFTWARE_DEVICE: u32 = 1 << 2;
    const INDIRECT_DISPLAY_DEVICE: u32 = 1 << 6;
    adapter_type & (RENDER_SUPPORTED | SOFTWARE_DEVICE | INDIRECT_DISPLAY_DEVICE) == RENDER_SUPPORTED
}

fn query_card(adapter: &D3DKMT_ADAPTERINFO) -> Option<Card> {
    let mut adapter_type = 0u32;
    if !query_adapter_info(adapter.hAdapter, KMTQAITYPE_ADAPTERTYPE, &mut adapter_type) || !is_graphics_card(adapter_type) {
        return None;
    }

    let mut registry = D3DKMT_ADAPTERREGISTRYINFO::default();
    let named = query_adapter_info(adapter.hAdapter, KMTQAITYPE_ADAPTERREGISTRYINFO, &mut registry);
    let name = if named { from_wide_nul(&registry.AdapterString).trim().to_string() } else { String::new() };
    let mut sizes = D3DKMT_SEGMENTSIZEINFO::default();
    let sized = query_adapter_info(adapter.hAdapter, KMTQAITYPE_GETSEGMENTSIZE, &mut sizes);
    let dedicated_memory_total_bytes = if sized { sizes.DedicatedVideoMemorySize.min(i64::MAX as u64) as i64 } else { 0 };
    let mut place = D3DKMT_ADAPTERADDRESS::default();
    let placed = query_adapter_info(adapter.hAdapter, KMTQAITYPE_ADAPTERADDRESS, &mut place);
    let address = if placed { (place.BusNumber, place.DeviceNumber, place.FunctionNumber) } else { (u32::MAX, 0, 0) };
    Some(Card { luid: luid_value(adapter.AdapterLuid), info: GpuInfo { name, dedicated_memory_total_bytes }, address })
}

fn query_statistics(kind: i32, luid: LUID, id: u32) -> Option<Box<D3DKMT_QUERYSTATISTICS>> {
    // The structure is large (about a kilobyte); keep it off the sampler loop's stack.
    let mut query: Box<D3DKMT_QUERYSTATISTICS> = Box::new(unsafe { std::mem::zeroed() });
    query.Type = kind;
    query.AdapterLuid = luid;
    // Node and segment queries share one union slot that holds the index.
    query.Anonymous.QueryNode.NodeId = id;
    (unsafe { D3DKMTQueryStatistics(&*query) } == 0).then_some(query)
}

/// (engine count, memory segment count)
fn query_adapter_counts(luid: LUID) -> Option<(u32, u32)> {
    let query = query_statistics(D3DKMT_QUERYSTATISTICS_ADAPTER, luid, 0)?;
    let info = unsafe { &query.QueryResult.AdapterInformation };
    Some((info.NodeCount.min(256), info.NbSegments.min(256)))
}

/// Time the engine has spent running, in 100 ns units, across all processes.
fn query_node_running_time(luid: LUID, node: u32) -> Option<i64> {
    let query = query_statistics(D3DKMT_QUERYSTATISTICS_NODE, luid, node)?;
    Some(unsafe { query.QueryResult.NodeInformation.GlobalInformation.RunningTime })
}

/// (bytes resident, is an aperture segment)
fn query_segment(luid: LUID, segment: u32) -> Option<(i64, bool)> {
    let query = query_statistics(D3DKMT_QUERYSTATISTICS_SEGMENT, luid, segment)?;
    let info = unsafe { &query.QueryResult.SegmentInformation };
    Some((info.BytesResident.min(i64::MAX as u64) as i64, info.Aperture != 0))
}

/// The engine's type name: "3D", "Copy", ... or the driver's own name for engines of the
/// catch-all type (for example "Compute 0").
fn query_engine_name(adapter: u32, node: u32) -> String {
    let mut metadata: D3DKMT_NODEMETADATA = unsafe { std::mem::zeroed() };
    metadata.NodeOrdinalAndAdapterIndex = node & 0xFFFF; // low word: node ordinal; high word: physical adapter 0
    if !query_adapter_info(adapter, KMTQAITYPE_NODEMETADATA, &mut metadata) {
        return format!("node{node}");
    }

    let engine_type = metadata.NodeData.EngineType;
    if engine_type == DXGK_ENGINE_TYPE_OTHER {
        // The structure is packed, so the name is copied out before it is borrowed.
        let name = metadata.NodeData.FriendlyName;
        let friendly = from_wide_nul(&name);
        if !friendly.is_empty() {
            return friendly;
        }
    }
    ENGINE_TYPE_NAMES.get(engine_type as usize).map_or_else(|| format!("type{engine_type}"), |name| name.to_string())
}

/// The temperatures the GPUs report through WDDM, by LUID. Integrated GPUs usually report none.
pub fn query_temperatures_celsius() -> BTreeMap<u64, f64> {
    let mut temperatures = BTreeMap::new();
    for info in enumerate_adapters() {
        let mut data: D3DKMT_ADAPTER_PERFDATA = unsafe { std::mem::zeroed() };
        data.PhysicalAdapterIndex = 0;
        // Software adapters fail this query; a reported 0 means the GPU has no sensor.
        if query_adapter_info(info.hAdapter, KMTQAITYPE_ADAPTERPERFDATA, &mut data) && data.Temperature > 0 {
            temperatures.insert(luid_value(info.AdapterLuid), data.Temperature as f64 / 10.0);
        }
        close_adapter(info.hAdapter);
    }
    temperatures
}

/// The adapter with the most dedicated memory, from the display class registry keys: for systems
/// whose graphics kernel knows no graphics card.
pub fn read_gpu_info() -> Option<GpuInfo> {
    let root = RegKey::open(Hive::LocalMachine, r"SYSTEM\CurrentControlSet\Control\Video", View::Default, false)?;
    let mut best: Option<GpuInfo> = None;
    for sub_key in root.subkey_names() {
        let Some(key) = root.open_sub(&format!("{sub_key}\\0000"), false) else {
            continue;
        };

        let mut name = registry_text(&key, "HardwareInformation.AdapterString");
        if name.trim().is_empty() {
            name = registry_text(&key, "DriverDesc");
        }
        if name.trim().is_empty() {
            continue;
        }

        let total = registry_i64(&key, "HardwareInformation.qwMemorySize").max(registry_i64(&key, "HardwareInformation.MemorySize"));
        if best.as_ref().is_none_or(|known| total > known.dedicated_memory_total_bytes) {
            best = Some(GpuInfo { name, dedicated_memory_total_bytes: total });
        }
    }
    best
}

fn registry_text(key: &RegKey, name: &str) -> String {
    match key.get_raw(name) {
        // Adapter strings stored as REG_BINARY are NUL padded and can have an odd length;
        // decoding whole code units and stopping at the terminator drops the stray byte.
        Some((TYPE_SZ | TYPE_BINARY, data)) => from_wide_nul(&utf16_units(&data)).trim().to_string(),
        Some(_) => key.get_string(name).unwrap_or_default().trim().to_string(),
        None => String::new(),
    }
}

fn registry_i64(key: &RegKey, name: &str) -> i64 {
    let Some((kind, data)) = key.get_raw(name) else {
        return 0;
    };
    match (kind, data.len()) {
        (TYPE_DWORD, 4..) | (TYPE_BINARY, 4..=7) => u32::from_le_bytes(data[..4].try_into().unwrap_or_default()) as i64,
        (TYPE_QWORD, 8..) | (TYPE_BINARY, 8..) => u64::from_le_bytes(data[..8].try_into().unwrap_or_default()).min(i64::MAX as u64) as i64,
        _ => 0,
    }
}

/// Developer aid for the probe: adapters, their engines and what each kernel query costs.
pub fn diagnostics() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for info in enumerate_adapters() {
        let luid = info.AdapterLuid;
        if let Some((nodes, segments)) = query_adapter_counts(luid) {
            let names: Vec<String> = (0..nodes).map(|node| query_engine_name(info.hAdapter, node)).collect();
            let _ = writeln!(out, "adapter luid {:08x}:{:08x}: {nodes} engines, {segments} segments", luid.HighPart, luid.LowPart);
            let _ = writeln!(out, "  card: {:?}", query_card(&info));
            let _ = writeln!(out, "  engines: {}", names.join(", "));
            let rounds = 10;
            let started = Instant::now();
            for _ in 0..rounds {
                for node in 0..nodes {
                    let _ = query_node_running_time(luid, node);
                }
            }
            let node_micros = started.elapsed().as_secs_f64() * 1e6 / (rounds * nodes.max(1)) as f64;
            let started = Instant::now();
            for _ in 0..rounds {
                for segment in 0..segments {
                    let _ = query_segment(luid, segment);
                }
            }
            let segment_micros = started.elapsed().as_secs_f64() * 1e6 / (rounds * segments.max(1)) as f64;
            let _ = writeln!(out, "  per engine query {node_micros:.1} us, per segment query {segment_micros:.1} us");
        }
        close_adapter(info.hAdapter);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busiest_engine_type_sums_across_processes_and_ignores_negative_values() {
        let busiest = busiest_engine_percent([
            ("pid_1_luid_0_phys_0_eng_0_engtype_3D", 12.0),
            ("pid_2_luid_0_phys_0_eng_0_engtype_3D", 8.0),
            ("pid_3_luid_0_phys_0_eng_1_engtype_Compute_0", 55.0),
            ("pid_4_luid_0_phys_0_eng_2_engtype_Copy", -10.0),
        ]);
        assert_eq!(busiest, 55.0);
        assert_eq!(busiest_engine_percent([("a_engtype_3D", 30.0), ("b_engtype_3D", 45.0), ("c_engtype_Copy", 60.0)]), 75.0);
        assert_eq!(busiest_engine_percent([]), 0.0);
    }

    #[test]
    fn instance_names_say_which_process_and_engine_they_are_about() {
        let wide = |name: &str| name.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(pid_of(&wide("pid_1234_luid_0x0_0x1A2B_phys_0_eng_0_engtype_3D")), 1234);
        assert_eq!((pid_of(&wide("pid_4")), pid_of(&wide("luid_0x0")), pid_of(&[])), (4, 0, 0));
        // Every character counts, wherever it is.
        let names: Vec<String> = (0..4000).map(|index| format!("pid_{index}_luid_0x0_0x{:X}_phys_0_eng_{}_engtype_3D", index % 7, index % 33)).collect();
        let hashes: std::collections::HashSet<u64> = names.iter().map(|name| hash_of(&wide(name))).collect();
        assert_eq!(hashes.len(), names.len());
        assert_ne!(hash_of(&wide("abcd")), hash_of(&wide("abcd\u{0}")));
        let mut totals = EngineTotals::default();
        let first = totals.instance_index(&wide("pid_1_eng_0_engtype_3D"));
        let other = totals.instance_index(&wide("pid_1_eng_1_engtype_Copy"));
        assert!(first != other && totals.instance_index(&wide("pid_2_eng_4_engtype_3D")) == first);
        // The sums start over with each collection, the places stay.
        totals.add_to(other, 40.0);
        totals.clear();
        totals.add_to(first, 5.0);
        assert_eq!((totals.busiest(None), totals.instance_count), (5.0, 1));
        assert_eq!(totals.instance_index(&wide("pid_3_eng_1_engtype_Copy")), other);
    }

    #[test]
    fn every_adapter_has_its_own_utilization() {
        let wide = |name: &str| name.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(luid_of(&wide("pid_1234_luid_0x00000000_0x0000D1C5_phys_0_eng_0_engtype_3D")), 0xD1C5);
        assert_eq!(luid_of(&wide("pid_1_luid_0x0000000A_0xFFFFFFFF_phys_0")), 0xA_FFFF_FFFF);
        assert_eq!(luid_value(LUID { LowPart: 0xFFFF_FFFF, HighPart: 0xA }), 0xA_FFFF_FFFF);
        for unknown in ["", "pid_1_luid_0_phys_0", "pid_1_luid_0x", "pid_1_luid_0x1", "pid_1_luid_0x1_phys_0"] {
            assert_eq!(luid_of(&wide(unknown)), 0, "{unknown}");
        }

        // A laptop with an integrated and a discrete GPU.
        let mut totals = EngineTotals::default();
        totals.add(&wide("pid_1_luid_0x00000000_0x00000A01_phys_0_eng_0_engtype_3D"), 10.0);
        totals.add(&wide("pid_2_luid_0x00000000_0x00000A01_phys_0_eng_0_engtype_3D"), 5.0);
        totals.add(&wide("pid_1_luid_0x00000000_0x00000B02_phys_0_eng_0_engtype_3D"), 70.0);
        assert_eq!((totals.busiest(Some(0xA01)), totals.busiest(Some(0xB02)), totals.busiest(Some(0xC03))), (15.0, 70.0, 0.0));
        assert_eq!(totals.busiest(None), 70.0);
    }

    #[test]
    fn only_graphics_cards_get_a_graph() {
        assert!(is_graphics_card(0b1011)); // renders, has displays, started the PC
        assert!(is_graphics_card(0b01_0001)); // the discrete GPU of a laptop, without displays
        assert!(is_graphics_card(0b10_0011)); // the integrated one
        assert!(!is_graphics_card(0b0101)); // Microsoft Basic Render Driver
        assert!(!is_graphics_card(0b0010)); // only displays
        assert!(!is_graphics_card(0b100_0011)); // a virtual display
    }

    #[test]
    fn live_gpu_reading_is_sane() {
        for mut sampler in [GpuSampler::new(), GpuSampler::with_kernel_engines()] {
            let first = sampler.sample();
            std::thread::sleep(Duration::from_millis(200));
            let second = sampler.sample();
            // Machines without any display adapter (some CI images) report nothing at all.
            if first && second {
                let luids: Vec<u64> = sampler.cards().map(|card| card.luid).collect();
                assert_eq!(luids.iter().collect::<std::collections::HashSet<_>>().len(), luids.len());
                for luid in luids.into_iter().map(Some).chain([None]) {
                    assert!((0.0..=100.0).contains(&sampler.busiest_percent(luid)));
                    let (dedicated, shared) = sampler.memory(luid);
                    assert!(dedicated >= 0 && shared >= 0);
                }
                for (pid, percent) in sampler.processes().unwrap_or(&[]) {
                    assert!(*percent > 0.0 && *percent <= 100.0, "{pid}: {percent}");
                }
            }
        }
        for celsius in query_temperatures_celsius().into_values() {
            assert!(celsius > 0.0 && celsius < 150.0);
        }
    }
}
