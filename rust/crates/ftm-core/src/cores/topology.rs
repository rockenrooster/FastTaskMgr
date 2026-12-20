//! Which processors background work goes on.

use std::cmp::Reverse;

use windows_sys::Win32::System::SystemInformation::{GetLogicalProcessorInformation, GetSystemCpuSetInformation, RelationCache, RelationProcessorCore, RelationProcessorPackage};
use windows_sys::Win32::System::Threading::{GetActiveProcessorGroupCount, GetCurrentProcess, GetProcessAffinityMask};

use crate::win::bytes::{u8_at, u32_at, u64_at};

/// Smaller halves were never measured, and before Zen 3 they share one link to memory.
const MIN_CORES: usize = 6;

const LOGICAL_PROCESSOR_INFORMATION_SIZE: usize = 32;

/// The affinity masks the feature works with. Two of them also mark a process as limited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Halves {
    /// Every logical processor.
    pub all: u64,
    /// Marker: where limited programs run while the PC is in use.
    pub background: u64,
    /// Marker: what they get while nobody is there, everything but one thread.
    pub away: u64,
}

/// A level 3 cache and the logical processors that share it.
#[derive(Clone, Copy, Debug)]
struct Cache {
    cpus: u64,
    bytes: u32,
}

/// A core, with Windows' ranking of it: the higher, the faster.
#[derive(Clone, Copy, Debug)]
struct Core {
    cpus: u64,
    rank: u8,
}

impl Halves {
    /// This PC's halves; `None` when its processor has no two that are worth telling apart.
    pub fn read() -> Option<Halves> {
        // An affinity mask covers one processor group, at most 64 logical processors.
        if unsafe { GetActiveProcessorGroupCount() } != 1 {
            return None;
        }
        let (mut own, mut all) = (0usize, 0usize);
        if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut own, &mut all) } == 0 {
            return None;
        }

        let ranks = read_ranks();
        let mut packages = 0;
        let (mut caches, mut cores) = (Vec::new(), Vec::new());
        for entry in read_processor_information().chunks_exact(LOGICAL_PROCESSOR_INFORMATION_SIZE) {
            // ProcessorMask (8), Relationship (4), padding (4), then a 16-byte union.
            let cpus = u64_at(entry, 0)?;
            let relationship = u32_at(entry, 8)? as i32;
            if relationship == RelationProcessorPackage {
                packages += 1;
            } else if relationship == RelationProcessorCore {
                cores.push(Core { cpus, rank: ranks.get(cpus.trailing_zeros() as usize).copied().unwrap_or(0) });
            } else if relationship == RelationCache && u8_at(entry, 16)? == 3 {
                // CACHE_DESCRIPTOR: Level (1), Associativity (1), LineSize (2), Size (4).
                caches.push(Cache { cpus, bytes: u32_at(entry, 20)? });
            }
        }
        Self::choose(all as u64, packages, &caches, &cores)
    }

    fn choose(all: u64, packages: u32, caches: &[Cache], cores: &[Core]) -> Option<Halves> {
        let [first, second] = caches else {
            return None;
        };
        if packages != 1 || first.cpus & second.cpus != 0 || first.cpus | second.cpus != all {
            return None;
        }
        let ranks = |cache: &Cache| cores.iter().filter(|core| core.cpus & cache.cpus != 0).map(|core| core.rank as usize).collect::<Vec<_>>();
        if ranks(first).len() < MIN_CORES || ranks(second).len() < MIN_CORES {
            return None;
        }

        // The smaller cache, or else the slower cores, or else the half without processor 0,
        // which Windows also uses for work of its own.
        let average_rank = |cache: &Cache| ranks(cache).iter().sum::<usize>() * 1000 / ranks(cache).len();
        let background = [first, second].into_iter().min_by_key(|cache| (cache.bytes, average_rank(cache), Reverse(cache.cpus)))?.cpus;

        // Losing a thread of the slowest core costs the least.
        let slowest = cores.iter().filter(|core| core.cpus & background != 0).min_by_key(|core| (core.rank, Reverse(core.cpus)))?;
        let left_out = 1 << (63 - slowest.cpus.leading_zeros());
        Some(Halves { all, background, away: all & !left_out })
    }

    /// Whether a process with this mask is one of the limited ones.
    pub fn is_marker(&self, mask: u64) -> bool {
        mask == self.background || mask == self.away
    }
}

fn read_processor_information() -> Vec<u8> {
    let mut length = 0u32;
    unsafe { GetLogicalProcessorInformation(std::ptr::null_mut(), &mut length) };
    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    if length == 0 || unsafe { GetLogicalProcessorInformation(buffer.as_mut_ptr().cast(), &mut length) } == 0 {
        return Vec::new();
    }
    buffer.iter().flat_map(|word| word.to_le_bytes()).take(length as usize).collect()
}

/// Windows' ranking of each logical processor. All zero when it has none.
fn read_ranks() -> [u8; 64] {
    let mut ranks = [0u8; 64];
    let mut length = 0u32;
    unsafe { GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut length, GetCurrentProcess(), 0) };
    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    if length == 0 || unsafe { GetSystemCpuSetInformation(buffer.as_mut_ptr().cast(), length, &mut length, GetCurrentProcess(), 0) } == 0 {
        return ranks;
    }

    let data: Vec<u8> = buffer.iter().flat_map(|word| word.to_le_bytes()).take(length as usize).collect();
    let mut offset = 0;
    // SYSTEM_CPU_SET_INFORMATION: Size (4), Type (4), Id (4), Group (2), LogicalProcessorIndex (1),
    // CoreIndex, LastLevelCacheIndex, NumaNodeIndex, EfficiencyClass, flags, SchedulingClass (1).
    while let (Some(size), Some(cpu), Some(rank)) = (u32_at(&data, offset), u8_at(&data, offset + 14), u8_at(&data, offset + 20)) {
        if let Some(slot) = ranks.get_mut(cpu as usize) {
            *slot = rank;
        }
        if size == 0 {
            break;
        }
        offset += size as usize;
    }
    ranks
}

/// Processor numbers the way people write them: "16-31" or "0-3, 8".
pub fn cpu_ranges(mask: u64) -> String {
    let mut text = String::new();
    let mut cpu = 0;
    while cpu < 64 {
        if mask >> cpu & 1 == 0 {
            cpu += 1;
            continue;
        }
        let length = (!(mask >> cpu)).trailing_zeros().min(64 - cpu);
        if !text.is_empty() {
            text.push_str(", ");
        }
        text.push_str(&cpu.to_string());
        if length > 1 {
            text.push_str(&format!("-{}", cpu + length - 1));
        }
        cpu += length;
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u32 = 1024 * 1024;

    /// Cores with two threads each, numbered in order.
    fn cores(ranks: &[u8]) -> Vec<Core> {
        ranks.iter().enumerate().map(|(index, rank)| Core { cpus: 0b11 << (index * 2), rank: *rank }).collect()
    }

    #[test]
    fn equal_halves_are_told_apart_by_the_speed_of_their_cores() {
        // A Ryzen 9 5950X as Windows describes it.
        let cores = cores(&[12, 8, 10, 11, 14, 9, 14, 13, 6, 7, 4, 3, 2, 1, 5, 0]);
        let caches = [Cache { cpus: 0xFFFF, bytes: 32 * MB }, Cache { cpus: 0xFFFF_0000, bytes: 32 * MB }];
        let halves = Halves::choose(0xFFFF_FFFF, 1, &caches, &cores).expect("halves");
        assert_eq!(halves, Halves { all: 0xFFFF_FFFF, background: 0xFFFF_0000, away: 0x7FFF_FFFF });
        assert!(halves.is_marker(0xFFFF_0000) && halves.is_marker(0x7FFF_FFFF));
        assert!(!halves.is_marker(0xFFFF_FFFF) && !halves.is_marker(0xFFFF));
    }

    #[test]
    fn the_half_with_the_larger_cache_stays_free() {
        // As on a 7950X3D: the half with the extra cache has the slower cores.
        let cores = cores(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        let caches = [Cache { cpus: 0xFFFF, bytes: 96 * MB }, Cache { cpus: 0xFFFF_0000, bytes: 32 * MB }];
        let halves = Halves::choose(0xFFFF_FFFF, 1, &caches, &cores).expect("halves");
        assert_eq!(halves.background, 0xFFFF_0000);
        assert_eq!(halves.away, !(1u64 << 17) & 0xFFFF_FFFF); // a thread of its slowest core
    }

    #[test]
    fn without_a_ranking_processor_0_stays_free() {
        let caches = [Cache { cpus: 0xFFF, bytes: 32 * MB }, Cache { cpus: 0xFF_F000, bytes: 32 * MB }];
        let halves = Halves::choose(0xFF_FFFF, 1, &caches, &cores(&[0; 12])).expect("halves");
        assert_eq!((halves.background, halves.away), (0xFF_F000, 0x7F_FFFF));
    }

    #[test]
    fn other_processors_are_not_offered_it() {
        let two = [Cache { cpus: 0xFFFF, bytes: 32 * MB }, Cache { cpus: 0xFFFF_0000, bytes: 32 * MB }];
        let sixteen = cores(&[0; 16]);
        // One cache, or four (a 3950X).
        assert!(Halves::choose(0xFFFF, 1, &two[..1], &cores(&[0; 8])).is_none());
        let four: Vec<Cache> = (0..4).map(|index| Cache { cpus: 0xFF << (index * 8), bytes: 16 * MB }).collect();
        assert!(Halves::choose(0xFFFF_FFFF, 1, &four, &sixteen).is_none());
        // Two halves of four cores (a 3700X).
        let small = [Cache { cpus: 0xFF, bytes: 16 * MB }, Cache { cpus: 0xFF00, bytes: 16 * MB }];
        assert!(Halves::choose(0xFFFF, 1, &small, &cores(&[0; 8])).is_none());
        // Two processors, and cores outside both caches.
        assert!(Halves::choose(0xFFFF_FFFF, 2, &two, &sixteen).is_none());
        assert!(Halves::choose(0xF_FFFF_FFFF, 1, &two, &cores(&[0; 18])).is_none());
    }

    #[test]
    fn this_pc_gives_masks_that_windows_accepts() {
        if let Some(halves) = Halves::read() {
            for mask in [halves.background, halves.away] {
                assert!(mask != 0 && mask != halves.all && mask & !halves.all == 0, "{halves:x?}");
            }
            assert_eq!((halves.all & !halves.away).count_ones(), 1);
            assert_ne!(halves.background, halves.away);
        }
    }

    #[test]
    fn processor_ranges() {
        assert_eq!(cpu_ranges(0xFFFF_0000), "16-31");
        assert_eq!(cpu_ranges(0b1_0000_1111), "0-3, 8");
        assert_eq!(cpu_ranges(u64::MAX), "0-63");
        assert_eq!(cpu_ranges(1 << 63), "63");
        assert_eq!(cpu_ranges(0), "");
    }
}
