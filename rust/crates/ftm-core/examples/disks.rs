//! Where the time of a storage health pass goes: wall time and CPU cycles per drive.
use std::time::Instant;

use ftm_core::perf::storage_health;
use ftm_core::win::open_physical_drive;
use windows_sys::Win32::System::Threading::GetCurrentThread;
use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;

fn cycles() -> u64 {
    let mut value = 0u64;
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut value) };
    value
}

fn main() {
    // Cycles per millisecond, to turn cycles into CPU time.
    let (c0, t0) = (cycles(), Instant::now());
    let mut spin = 0u64;
    while t0.elapsed().as_millis() < 200 {
        spin = spin.wrapping_mul(6364136223846793005).wrapping_add(1);
    }
    std::hint::black_box(spin);
    let per_ms = (cycles() - c0) as f64 / t0.elapsed().as_secs_f64() / 1000.0;

    let present: Vec<u32> = (0..64).filter(|index| open_physical_drive(*index).is_valid()).collect();
    for round in 0..2 {
        let mut total_cpu = 0.0;
        for index in &present {
            let (c, t) = (cycles(), Instant::now());
            let health = storage_health::query(*index);
            let cpu = (cycles() - c) as f64 / per_ms;
            total_cpu += cpu;
            if round == 1 {
                println!("  disk {index}: wall {:>7.3} ms  cpu {:>6.3} ms  {}", t.elapsed().as_secs_f64() * 1000.0, cpu, health.is_some());
            }
        }
        if round == 1 {
            println!("total cpu per pass: {total_cpu:.3} ms");
        }
    }
}
