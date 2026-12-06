//! CLI: prints the latency ladder once, then loaded/idle DRAM latency every 2 s.
//! Usage: latency-probe [SECONDS]   |   latency-probe --calibrate

use latency::{LatencyProbe, ProbeConfig, run_calibration};
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--calibrate") {
        calibrate();
        return;
    }
    let secs: u64 = args.first().and_then(|a| a.parse().ok()).unwrap_or(10);
    let (probe, rx) = LatencyProbe::start(ProbeConfig::default());
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut first = true;
    while Instant::now() < deadline {
        let Ok(s) = rx.recv_timeout(Duration::from_millis(500)) else { continue };
        if first {
            first = false;
            println!("TSC {:.4} GHz, probe cpu {}, NUMA node {}, page {} B (DRAM includes TLB walk)", s.tsc_ghz, s.probe_cpu, s.numa_node, s.page_size);
            for (name, l) in [("L1", s.l1), ("L2", s.l2), ("L3", s.l3)] {
                if let Some(l) = l {
                    println!("{name}: {:7.2} ns  {:7.1} tsc cycles", l.ns, l.cycles);
                }
            }
            println!();
        }
        println!(
            "DRAM loaded {:6.1} ns (best {:6.1}) idle {:6.1} ns  duty {:.3}%",
            s.dram_ns,
            s.dram_best_ns,
            s.dram_idle_ns.unwrap_or(f64::NAN),
            s.duty_cycle * 100.0
        );
    }
    drop(probe);
}

fn calibrate() {
    println!("calibrating (saturates RAM for a few seconds)...");
    let t0 = Instant::now();
    let r = run_calibration(&|p| eprint!("\r{:3.0}%", p * 100.0));
    eprintln!();
    match r {
        Ok(c) => {
            println!("done in {:.1} s", t0.elapsed().as_secs_f64());
            println!("read ceiling: {:.2} GB/s", c.read_bps / 1e9);
            println!("copy (r+w):   {:.2} GB/s", c.copy_bps / 1e9);
            println!("threads  GB/s    loaded DRAM ns");
            for p in c.curve {
                match p.dram_ns {
                    Some(ns) => println!("{:7}  {:6.2}  {:8.1}", p.threads, p.bytes_per_sec / 1e9, ns),
                    None => println!("{:7}  {:6.2}       n/a", p.threads, p.bytes_per_sec / 1e9),
                }
            }
        }
        Err(e) => eprintln!("calibration failed: {e}"),
    }
}
