//! Console bench of the per-second game-mode samplers: mean / max wall time over 30 iterations.
//! `cargo run --release -p collector --example overhead_bench`. No admin, no GUI.
use std::time::{Duration, Instant};

fn bench(name: &str, mut f: impl FnMut()) {
    let mut times = Vec::new();
    for _ in 0..30 {
        let t = Instant::now();
        f();
        times.push(t.elapsed().as_secs_f64() * 1e3);
        std::thread::sleep(Duration::from_millis(100));
    }
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    let max = times.iter().copied().fold(0.0, f64::max);
    println!("{name:<34} mean {mean:7.3} ms   max {max:7.3} ms");
}

fn main() {
    let mut procs = collector::ProcessSampler::new();
    let mut gpu = collector::GpuSampler::new();
    let mut pressure = collector::PressureSampler::new();
    procs.sample();
    if let Ok(g) = gpu.as_mut() {
        bench("GpuSampler::sample_now (all)", || g.sample_now());
        // Called every 100 ms here; the real caller is 1 Hz. Shows the amortised cost.
        bench("GpuSampler::sample (throttled)", || g.sample());
        let t = Instant::now();
        for _ in 0..100_000 {
            std::hint::black_box(g.stats_for(1234));
        }
        println!("{:<34} {:.1} ns/call", "GpuSampler::stats_for", t.elapsed().as_nanos() as f64 / 1e5);
    } else {
        println!("GPU sampler unavailable");
    }
    if let Some(p) = pressure.as_mut() {
        bench("PressureSampler::sample", || {
            std::hint::black_box(p.sample());
        });
    }
    bench("top_level_windows", || {
        std::hint::black_box(collector::top_level_windows());
    });
    bench("ProcessSampler::sample", || {
        std::hint::black_box(procs.sample());
    });
}
