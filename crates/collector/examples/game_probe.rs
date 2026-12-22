//! Console probe for the game-mode samplers: GPU, pressure, windows. No admin needed.
use std::collections::HashMap;
use std::time::Duration;

fn main() {
    let mut procs = collector::ProcessSampler::new();
    let mut gpu = collector::GpuSampler::new();
    let mut pressure = collector::PressureSampler::new();
    println!("HAGS enabled: {}", collector::hags_enabled());
    if let Err(e) = &gpu {
        println!("GPU sampler unavailable: {e}");
    }
    procs.sample();
    for round in 1..=4 {
        std::thread::sleep(Duration::from_secs(1));
        let p = procs.sample();
        let names: HashMap<u32, String> = p.iter().map(|m| (m.key.pid, m.name.clone())).collect();
        let name = |pid: u32| names.get(&pid).cloned().unwrap_or_else(|| "?".into());
        println!("\n--- sample {round} ---");
        if let Ok(g) = gpu.as_mut() {
            g.sample();
            match g.busiest_pid() {
                Some(pid) => println!("top GPU pid {pid} ({}): {:#?}", name(pid), g.stats_for(pid)),
                None => println!("no process is using the GPU engines: {:?}", g.stats_for(0)),
            }
        }
        if let Some(s) = pressure.as_mut() {
            let mut pr = s.sample();
            let top = p.iter().max_by(|a, b| a.cpu_percent.total_cmp(&b.cpu_percent));
            if let Some(t) = top {
                let (hf, rb) = procs.pressure_for(t.key.pid);
                pr.target_hard_faults_per_sec = hf;
                pr.target_read_bytes_per_sec = rb;
                println!("busiest CPU process: {} ({}) {:.1}%", t.name, t.key.pid, t.cpu_percent);
            }
            println!("pressure: {pr:#?}");
        }
        let wins = collector::top_level_windows();
        if round == 1 {
            println!("{} windows:", wins.len());
            for (pid, title, fg) in wins {
                println!("  {}{:>6} {:<28} {}", if fg { "*" } else { " " }, pid, name(pid), title);
            }
        }
    }
}
