//! Developer probe: prints what the samplers see, next to the performance-counter (PDH)
//! values the direct samplers replaced, so the two can be compared on a real machine.
//!
//!   cargo run --release --example probe -- perf [ticks]
//!   cargo run --release --example probe -- procs
//!   cargo run --release --example probe -- timing
//!   cargo run --release --example probe -- cores   (changes nothing)
//!   cargo run --release --example probe -- suggest (programs that could go on the background cores)

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ftm_core::perf::{Detail, PerfSampler};
use ftm_core::proc::{ProcessSampler, SampleOptions};
use ftm_core::win::pdh::PdhQuery;
use ftm_core::settings::Settings;
use ftm_core::{cores, format, perf};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("procs") => procs(),
        Some("timing") => timing(),
        Some("cores") => cores(),
        Some("suggest") => suggest(),
        Some("sensors") => sensors_once(),
        Some("gpu") => print!("{}", perf::gpu::diagnostics()),
        _ => perf_compare(args.get(1).and_then(|ticks| ticks.parse().ok()).unwrap_or(6)),
    }
}

fn perf_compare(ticks: u32) {
    let mut sampler = PerfSampler::new();
    let base_ghz = sampler.cpu_info().base_speed_ghz;
    println!("CPU: {} | base {:.2} GHz", sampler.cpu_info().name, base_ghz);

    let mut reference = PdhQuery::new();
    let disk_idle = reference.add(r"\PhysicalDisk(*)\% Idle Time");
    let disk_read = reference.add(r"\PhysicalDisk(*)\Disk Read Bytes/sec");
    let disk_write = reference.add(r"\PhysicalDisk(*)\Disk Write Bytes/sec");
    let gpu_engines = reference.add(r"\GPU Engine(*)\Utilization Percentage");
    let gpu_dedicated = reference.add(r"\GPU Adapter Memory(*)\Dedicated Usage");
    let gpu_shared = reference.add(r"\GPU Adapter Memory(*)\Shared Usage");
    let cpu_performance = reference.add(r"\Processor Information(_Total)\% Processor Performance");
    reference.collect();
    let _ = sampler.sample(Detail::Full);

    for tick in 1..=ticks {
        std::thread::sleep(Duration::from_millis(1000));
        let started = Instant::now();
        let sample = sampler.sample(Detail::Full);
        let sample_micros = started.elapsed().as_micros();
        reference.collect();

        println!("\n--- tick {tick} (direct sample took {sample_micros} us) ---");
        let pdh_ghz = reference.read_value(cpu_performance).map(|percent| base_ghz * percent / 100.0);
        println!(
            "cpu {:5.1}%  speed direct {:.2} GHz | pdh {}",
            sample.cpu_percent,
            sample.cpu_speed_ghz,
            pdh_ghz.map_or("n/a".into(), |ghz| format!("{ghz:.2} GHz"))
        );
        println!(
            "memory {} / {} | commit {} / {} | procs {} threads {} handles {}",
            format::bytes_u64(sample.memory_in_use_bytes()),
            format::bytes_u64(sample.total_memory_bytes),
            format::bytes_u64(sample.commit_total_bytes),
            format::bytes_u64(sample.commit_limit_bytes),
            sample.process_count,
            sample.thread_count,
            sample.handle_count
        );

        let mut pdh_disks: HashMap<u32, (f64, f64, f64)> = HashMap::new();
        for (slot, counter) in [disk_idle, disk_read, disk_write].into_iter().enumerate() {
            reference.visit_array(counter, |instance, value| {
                let name = String::from_utf16_lossy(instance);
                if let Some(index) = name.split(' ').next().and_then(|index| index.parse::<u32>().ok()) {
                    let entry = pdh_disks.entry(index).or_insert((100.0, 0.0, 0.0));
                    match slot {
                        0 => entry.0 = value,
                        1 => entry.1 = value,
                        _ => entry.2 = value,
                    }
                }
            });
        }
        for disk in sample.disks.iter().flat_map(|disk| std::iter::once(disk).chain(disk.members.iter())) {
            let (idle, read, write) = pdh_disks.get(&disk.disk_index).copied().unwrap_or((100.0, 0.0, 0.0));
            println!(
                "{:<28} active direct {:5.1}% | pdh {:5.1}%   R {:>10}/s | {:>10}/s   W {:>10}/s | {:>10}/s   [{}]",
                disk.name,
                disk.active_percent,
                (100.0 - idle).clamp(0.0, 100.0),
                format::bytes(disk.read_bytes_per_second as i64),
                format::bytes(read as i64),
                format::bytes(disk.write_bytes_per_second as i64),
                format::bytes(write as i64),
                disk.kind
            );
            if !disk.members.is_empty() {
                println!("    pool with {} member disk(s)", disk.members.len());
            }
        }

        for network in &sample.networks {
            println!(
                "{:<8} {:<24} {:<15} {} up {}/s down {}/s ({:.1}%) {}",
                network.name,
                network.description,
                network.ip_address,
                format::bits_per_second(network.link_speed_bits_per_second),
                format::bytes(network.send_bytes_per_second as i64),
                format::bytes(network.receive_bytes_per_second as i64),
                network.utilization_percent,
                network.key
            );
        }

        let mut by_type: HashMap<String, f64> = HashMap::new();
        let mut engine_instances = 0;
        reference.visit_array(gpu_engines, |instance, value| {
            engine_instances += 1;
            let name = String::from_utf16_lossy(instance);
            if let Some(start) = name.find("engtype_") {
                *by_type.entry(name[start + 8..].to_string()).or_default() += value.max(0.0);
            }
        });
        let pdh_busiest = by_type.values().copied().fold(0.0, f64::max);
        let mut pdh_dedicated = 0.0;
        reference.visit_array(gpu_dedicated, |_, value| pdh_dedicated += value);
        let mut pdh_shared = 0.0;
        reference.visit_array(gpu_shared, |_, value| pdh_shared += value);
        for gpu in &sample.gpus {
            println!(
                "{} busiest direct {:5.1}% | pdh {:5.1}% ({engine_instances} instances)   dedicated {} | {}   shared {} | {}   total {}",
                gpu.name,
                gpu.utilization_percent,
                pdh_busiest.clamp(0.0, 100.0),
                format::bytes(gpu.dedicated_memory_bytes),
                format::bytes(pdh_dedicated as i64),
                format::bytes(gpu.shared_memory_bytes),
                format::bytes(pdh_shared as i64),
                format::bytes(gpu.dedicated_memory_total_bytes)
            );
        }
        let mut types: Vec<_> = by_type.into_iter().filter(|(_, value)| *value > 0.05).collect();
        types.sort_by(|a, b| b.1.total_cmp(&a.1));
        println!("    pdh engine types: {}", types.iter().map(|(name, value)| format!("{name} {value:.1}%")).collect::<Vec<_>>().join(", "));
    }

    println!("gpu temperatures: {:?}", perf::gpu::query_temperatures_celsius());
    println!("memory spec: {:?}", perf::memory::read_memory_spec());
}

fn procs() {
    let mut sampler = ProcessSampler::new();
    let mut rows = Vec::new();
    sampler.sample(SampleOptions { resolve: true, details: true }, &mut rows);
    std::thread::sleep(Duration::from_millis(1000));
    sampler.sample(SampleOptions { resolve: true, details: true }, &mut rows);
    rows.sort_by(|a, b| b.cpu_percent.total_cmp(&a.cpu_percent).then(b.memory.cmp(&a.memory)));
    println!("{} processes, snapshot {} bytes", rows.len(), sampler.snapshot_bytes());
    println!("{:<28} {:>7} {:>7} {:>10} {:>12} {:>5} {:<8} {:<22} {:<5} path", "name", "pid", "cpu", "memory", "disk", "thr", "status", "user", "arch");
    for row in rows.iter().take(25) {
        println!(
            "{:<28} {:>7} {:>7} {:>10} {:>12} {:>5} {:<8} {:<22} {:<5} {}",
            row.name(),
            row.pid,
            format::percent(row.cpu_percent),
            format::bytes_u64(row.memory),
            format!("{}/s", format::bytes(row.disk_bytes_per_second as i64)),
            row.thread_count,
            row.status.as_str(),
            row.identity.user().unwrap_or(""),
            row.identity.architecture(),
            row.identity.path().unwrap_or("")
        );
    }
    let without_path = rows.iter().filter(|row| row.identity.path().is_none()).count();
    let suspended = rows.iter().filter(|row| row.status == ftm_core::proc::ProcStatus::Suspended).count();
    println!("{without_path} without a path (access denied), {suspended} suspended, cpu total {:.1}%", rows.iter().map(|row| row.cpu_percent).sum::<f64>());
}

fn timing() {
    let mut procs = ProcessSampler::new();
    let mut rows = Vec::new();
    let started = Instant::now();
    procs.sample(SampleOptions::default(), &mut rows);
    println!("first process sample, no resolve: {:>8.2} ms ({} rows)", started.elapsed().as_secs_f64() * 1000.0, rows.len());
    let started = Instant::now();
    procs.resolve_pending(false);
    println!("resolve paths for all:            {:>8.2} ms", started.elapsed().as_secs_f64() * 1000.0);
    let started = Instant::now();
    procs.resolve_pending(true);
    println!("resolve details for all:          {:>8.2} ms", started.elapsed().as_secs_f64() * 1000.0);

    let rounds = 30;
    let started = Instant::now();
    for _ in 0..rounds {
        procs.sample(SampleOptions { resolve: true, details: false }, &mut rows);
    }
    println!("steady process sample:            {:>8.2} ms", started.elapsed().as_secs_f64() * 1000.0 / rounds as f64);
    let started = Instant::now();
    for _ in 0..rounds {
        procs.sample(SampleOptions { resolve: true, details: true }, &mut rows);
    }
    println!("steady process sample + details:  {:>8.2} ms", started.elapsed().as_secs_f64() * 1000.0 / rounds as f64);

    // Each part of a performance sample on its own.
    let mut cpu = perf::cpu::CpuSampler::new();
    let mut disks = perf::disk::DiskSampler::new();
    let mut networks = perf::net::NetSampler::new();
    let mut gpu = perf::gpu::GpuSampler::new();
    let mut gpu_kernel = perf::gpu::GpuSampler::with_kernel_engines();
    let mut cores = Vec::new();
    let _ = (disks.sample(true), networks.sample(), gpu.sample(), gpu_kernel.sample());
    let part = |name: &str, body: &mut dyn FnMut()| {
        let started = Instant::now();
        for _ in 0..rounds {
            body();
        }
        println!("  {name:<32}{:>8.3} ms", started.elapsed().as_secs_f64() * 1000.0 / rounds as f64);
    };
    part("cpu total + cores + speed", &mut || {
        cpu.sample_cores(&mut cores);
        cpu.speed_ghz();
    });
    part("memory counters", &mut || {
        let _ = perf::memory::sample();
    });
    part("disks", &mut || {
        let _ = disks.sample(true);
    });
    part("networks", &mut || {
        let _ = networks.sample();
    });
    part("gpu (counter set)", &mut || {
        let _ = (gpu.sample(), gpu.memory(None));
    });
    part("gpu (kernel, engine by engine)", &mut || {
        let _ = (gpu_kernel.sample(), gpu_kernel.memory(None));
    });

    let started = Instant::now();
    for _ in 0..10 {
        let _ = perf::gpu::query_temperatures_celsius();
    }
    println!("gpu temperature query:            {:>8.3} ms", started.elapsed().as_secs_f64() * 1000.0 / 10.0);
    let started = Instant::now();
    let mut healthy = 0;
    for index in 0..=perf::disk::MAX_DISK_INDEX {
        if perf::storage_health::query(index).is_some() {
            healthy += 1;
        }
    }
    println!("storage health pass (64 indexes): {:>8.3} ms ({healthy} SSDs)", started.elapsed().as_secs_f64() * 1000.0);
    let started = Instant::now();
    let mut thermal = ftm_core::win::perflib::PerfQuery::open(&ftm_core::win::perflib::THERMAL_ZONE_TEMPERATURE);
    println!("thermal zone query open:          {:>8.3} ms", started.elapsed().as_secs_f64() * 1000.0);
    let started = Instant::now();
    for _ in 0..10 {
        if let Some(query) = thermal.as_mut() {
            let _ = query.collect();
        }
    }
    println!("thermal zone collect:             {:>8.3} ms", started.elapsed().as_secs_f64() * 1000.0 / 10.0);

    let started = Instant::now();
    let mut perf = PerfSampler::new();
    println!("perf sampler construction:        {:>8.2} ms", started.elapsed().as_secs_f64() * 1000.0);
    let started = Instant::now();
    let _ = perf.sample(Detail::Full);
    println!("first perf sample:                {:>8.2} ms", started.elapsed().as_secs_f64() * 1000.0);
    // Samples closer together than a quarter of a second only repeat the last one.
    let mut spent = Duration::ZERO;
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(260));
        let started = Instant::now();
        let _ = perf.sample(Detail::Full);
        spent += started.elapsed();
    }
    println!("steady perf sample:               {:>8.3} ms", spent.as_secs_f64() * 1000.0 / 10.0);
}

/// The processor's halves, and which running programs the saved rules match or have limited.
fn cores() {
    let Some(halves) = cores::Halves::read() else {
        println!("no two halves: background cores are not offered on this processor");
        return;
    };
    println!("all {:#x} | background {:#x} (CPUs {}) | away {:#x} (CPUs {})", halves.all, halves.background, cores::cpu_ranges(halves.background), halves.away, cores::cpu_ranges(halves.away));
    let settings = Settings::load().background_cores;
    println!("{settings:?}");
    println!("idle for {:?}, full screen: {}", cores::idle_time(), cores::foreground_fills_screen());

    let rules = cores::Rules::new(&settings.programs);
    let mut sampler = ProcessSampler::new();
    let mut rows = Vec::new();
    sampler.sample(SampleOptions { resolve: true, details: true }, &mut rows);
    for row in &rows {
        let matches = row.identity.path().is_some_and(|path| rules.matches(path));
        let mask = row.identity.affinity().unwrap_or(0);
        if matches || (mask != 0 && mask != halves.all) {
            let state = if mask == halves.background { "background" } else if mask == halves.away { "away" } else if mask == halves.all { "all cores" } else { "set by someone else" };
            println!("{:>7} {:<28} {mask:#x} {state}{}", row.pid, row.name(), if matches { ", listed" } else { "" });
        }
    }
    let started = Instant::now();
    let count = cores::Engine::new(halves).count();
    println!("{count} of {} processes carry a marker mask (counted in {:.1} ms)", rows.len(), started.elapsed().as_secs_f64() * 1000.0);
}

fn suggest() {
    let started = Instant::now();
    let list = cores::candidates(&Settings::load().background_cores.programs, None);
    println!("looked for {:.1} ms; processor time since the programs started", started.elapsed().as_secs_f64() * 1000.0);
    for candidate in list {
        let mark = if candidate.listed { "listed" } else if candidate.is_recommended() { "recommended" } else { "" };
        println!("{:<28} {:<15} {:>7.1} ms/s  {mark:<12} {}", candidate.program.exe, candidate.kind.map_or("", cores::Kind::text), candidate.ms_per_second, candidate.program.folder);
    }
}

fn sensors_once() {
    let sensors = perf::Sensors::new();
    sensors.set_active(true, false);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !(sensors.latest().temperatures_read && sensors.latest().disks_read) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("{:#?}", sensors.latest());
}
