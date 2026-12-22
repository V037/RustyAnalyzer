//! Synthetic data source: ~60 processes, one 32 GB RDIMM in B1 of 8 slots, bursty bandwidth hogs.
//! Also fakes the latency probe, the bottleneck classifier (same rules as `latency::classify`,
//! simplified) and the calibration run.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use crossbeam_channel::{Receiver, RecvTimeoutError};
use model::*;

mod game;

use crate::source::{Repaint, UiCommand};
use crate::ui::hotkey::{self, Cue};

/// F11 in the UI: advance the mock game scenario (Capped, Gpu, CpuMainThread, ...).
pub fn cycle_scenario() {
    game::SCENARIO_BUMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

const TICK: Duration = Duration::from_millis(500);
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const MIB: f64 = 1024.0 * 1024.0;
/// Pretend core clock for converting CPU% to cycles.
const CLOCK_HZ: f64 = 3.0e9;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.next()
    }
    /// Roughly gaussian, mean 0, sd ~0.5.
    fn noise(&mut self) -> f64 {
        self.next() + self.next() + self.next() - 1.5
    }
}

struct Spec {
    name: &'static str,
    count: usize,
    ws_mb: (f64, f64),
    cpu: (f64, f64),
    ipc: (f64, f64),
    mpki: (f64, f64),
    /// Bursty memory hog: alternates between a loud phase and a quiet one.
    hog: bool,
}

const fn s(
    name: &'static str,
    count: usize,
    ws_mb: (f64, f64),
    cpu: (f64, f64),
    ipc: (f64, f64),
    mpki: (f64, f64),
    hog: bool,
) -> Spec {
    Spec { name, count, ws_mb, cpu, ipc, mpki, hog }
}

fn specs() -> Vec<Spec> {
    vec![
        s("System", 1, (150.0, 260.0), (0.3, 3.0), (0.8, 1.4), (0.5, 3.0), false),
        s("Registry", 1, (60.0, 90.0), (0.0, 0.3), (0.8, 1.2), (0.5, 2.0), false),
        s("smss.exe", 1, (1.0, 2.0), (0.0, 0.0), (1.0, 1.0), (1.0, 1.0), false),
        s("csrss.exe", 2, (4.0, 12.0), (0.1, 1.5), (0.9, 1.5), (0.4, 3.0), false),
        s("wininit.exe", 1, (4.0, 7.0), (0.0, 0.1), (1.0, 1.2), (0.5, 1.5), false),
        s("services.exe", 1, (9.0, 14.0), (0.0, 0.5), (1.0, 1.4), (0.5, 2.0), false),
        s("lsass.exe", 1, (25.0, 45.0), (0.1, 1.0), (1.0, 1.5), (1.0, 4.0), false),
        s("svchost.exe", 9, (8.0, 90.0), (0.0, 2.5), (0.8, 1.6), (0.5, 6.0), false),
        s("dwm.exe", 1, (150.0, 260.0), (2.0, 9.0), (0.9, 1.6), (1.0, 5.0), false),
        s("explorer.exe", 1, (220.0, 420.0), (0.5, 4.0), (0.8, 1.5), (1.0, 6.0), false),
        s("MsMpEng.exe", 1, (350.0, 850.0), (3.0, 60.0), (0.5, 1.2), (6.0, 18.0), true),
        s("SearchHost.exe", 1, (90.0, 200.0), (0.0, 1.5), (0.8, 1.3), (1.0, 5.0), false),
        s("RuntimeBroker.exe", 3, (15.0, 60.0), (0.0, 0.6), (0.9, 1.4), (0.5, 3.0), false),
        s("audiodg.exe", 1, (25.0, 40.0), (0.2, 2.0), (1.2, 1.8), (0.3, 1.0), false),
        s("WmiPrvSE.exe", 1, (12.0, 30.0), (0.0, 1.0), (0.8, 1.2), (1.0, 4.0), false),
        s("chrome.exe", 9, (70.0, 950.0), (0.3, 18.0), (0.8, 1.7), (0.8, 9.0), false),
        s("Code.exe", 4, (80.0, 650.0), (0.5, 12.0), (0.9, 1.6), (0.8, 7.0), false),
        s("rustc.exe", 2, (500.0, 2400.0), (80.0, 260.0), (0.7, 1.6), (6.0, 24.0), true),
        s("cargo.exe", 1, (40.0, 70.0), (0.2, 3.0), (0.9, 1.4), (0.8, 3.0), false),
        s("rust-analyzer.exe", 1, (900.0, 1800.0), (1.0, 40.0), (0.8, 1.5), (3.0, 12.0), true),
        s("node.exe", 2, (80.0, 300.0), (0.5, 8.0), (0.9, 1.6), (1.0, 6.0), false),
        s("ms-teams.exe", 3, (120.0, 520.0), (0.5, 9.0), (0.8, 1.4), (1.0, 7.0), false),
        s("Discord.exe", 3, (60.0, 280.0), (0.2, 6.0), (0.8, 1.5), (1.0, 6.0), false),
        s("Spotify.exe", 2, (80.0, 240.0), (0.3, 4.0), (0.8, 1.4), (1.0, 5.0), false),
        s("steam.exe", 1, (110.0, 180.0), (0.2, 3.0), (0.8, 1.3), (1.0, 4.0), false),
        s("Cyberpunk2077.exe", 1, (4800.0, 6200.0), (200.0, 420.0), (0.6, 1.1), (10.0, 28.0), true),
        s("7zG.exe", 1, (260.0, 700.0), (20.0, 120.0), (0.5, 0.9), (18.0, 40.0), true),
        s("WindowsTerminal.exe", 1, (60.0, 110.0), (0.1, 2.0), (0.9, 1.4), (1.0, 3.0), false),
        s("pwsh.exe", 2, (60.0, 130.0), (0.0, 1.0), (0.9, 1.4), (0.8, 3.0), false),
        s("OneDrive.exe", 1, (90.0, 170.0), (0.0, 3.0), (0.8, 1.3), (1.0, 5.0), false),
        s("ShellExperienceHost.exe", 1, (40.0, 90.0), (0.0, 0.4), (0.9, 1.3), (0.8, 3.0), false),
        s("rusty-analyzer.exe", 1, (60.0, 90.0), (0.5, 2.5), (1.0, 1.8), (0.5, 2.0), false),
    ]
}

struct MockProc {
    key: ProcKey,
    name: &'static str,
    exe: String,
    ws: f64,
    ws_target: f64,
    ws_range: (f64, f64),
    peak: f64,
    private_ratio: f64,
    cpu_base: f64,
    ipc_base: f64,
    mpki_base: f64,
    miss_ratio: f64,
    hog: bool,
    period: f64,
    duty: f64,
    phase: f64,
    // slowly varying jitter state in [-1, 1]
    jitter: f64,
    env: f64,
    alive: bool,
}

fn pmc_states() -> Vec<PmcStatus> {
    vec![
        PmcStatus::Running,
        PmcStatus::NeedsAdmin,
        PmcStatus::PmuUnavailable("hypervisor/VBS likely hides the PMU (self-test: 0 instructions retired in 200 ms busy loop)".into()),
        PmcStatus::SessionBusy("TraceSetInformation(TracePmcCounterListInfo) failed: another tool (WPR/VTune) owns the PMC config".into()),
        PmcStatus::Error("StartTraceW failed: ERROR_ACCESS_DENIED (0x5)".into()),
    ]
}

const TSC_GHZ: f64 = 2.4;
const IDLE_NS: f64 = 92.0;
const L3_NS: f64 = 19.0;
/// Theoretical peak of the mock DDR4-2400 single channel.
const PEAK_BPS: f64 = 19.2e9;
const MOCK_READ_CEILING: f64 = 15.6e9;
const CAL_SECS: f64 = 4.0;

fn mock_ceiling() -> BandwidthCeiling {
    let pts = [(1u32, 5.0e9, 92.0), (2, 9.0e9, 98.0), (4, 13.5e9, 115.0), (8, 15.2e9, 160.0), (14, 15.6e9, 210.0)];
    BandwidthCeiling {
        read_bps: MOCK_READ_CEILING,
        copy_bps: 12.0e9,
        curve: pts.iter().map(|&(threads, bytes_per_sec, ns)| CurvePoint { threads, bytes_per_sec, dram_ns: Some(ns) }).collect(),
        read_pmc_ratio: None,
    }
}

/// Loaded DRAM latency as a function of bandwidth: flat at low load, knee near the ceiling.
fn loaded_ns(bps: f64) -> f64 {
    let u = (bps / MOCK_READ_CEILING).clamp(0.0, 1.3);
    IDLE_NS + 8.0 * u + 120.0 * u.powi(4)
}

fn level(ns: f64, cycles: f64) -> Option<LevelLatency> {
    Some(LevelLatency { ns, cycles })
}

/// Per-process classifier state: EMAs + hysteresis (mirrors `latency::classify::Classifier`).
struct Cls {
    dram: f64,
    l3: f64,
    shown: BottleneckKind,
    cand: BottleneckKind,
    cand_n: u8,
    fresh: bool,
}

#[derive(Default)]
struct Classifier {
    per: HashMap<ProcKey, Cls>,
    cong_streak: u32,
}

impl Classifier {
    fn update(&mut self, rows: &mut [ProcessRow], lat: &LatencySample, total_bps: f64, ceiling: f64, measured: bool, events_lost: u64) -> Saturation {
        let util = total_bps / ceiling;
        let l3_ns = lat.l3.map(|l| l.ns).unwrap_or(L3_NS);
        // Saturation first: the level decides which DRAM latency rows are charged.
        let ratio = (lat.dram_ns / lat.dram_idle_ns.unwrap_or(IDLE_NS)).max(1.0);
        self.cong_streak = if ratio >= 1.25 { self.cong_streak + 1 } else { 0 };
        let congested = self.cong_streak >= 3 && util > 0.5;
        // Same rule as `latency::classify::congestion_level` (the latency crate is optional here).
        let level = if congested {
            CongestionLevel::Congested
        } else if ratio >= 1.25 {
            if util >= 0.3 { CongestionLevel::Loaded } else { CongestionLevel::PowerJitter }
        } else {
            CongestionLevel::Ok
        };
        let expected = loaded_ns(total_bps);
        let (dram_ns, src) = if congested { (lat.dram_ns, "loaded median") } else { (expected, "expected from curve") };
        let mut seen: Vec<ProcKey> = Vec::with_capacity(rows.len());
        for r in rows.iter_mut() {
            let Some(c) = r.pmc else {
                r.bottleneck = None;
                continue;
            };
            if r.mem.key.pid == 0 {
                r.bottleneck = None;
                continue;
            }
            if r.mem.key.pid == 4 {
                r.bottleneck = Some(BottleneckInfo {
                    kind: BottleneckKind::InsufficientData,
                    confidence: Confidence::Low,
                    dram_exposure: 0.0,
                    l3_exposure: 0.0,
                    dram_stall_bound: 0.0,
                    dram_ns_used: dram_ns,
                    reason: "kernel aggregate (ISR/DPC/memory-manager threads)".to_string(),
                });
                continue;
            }
            let cycles = c.cycles as f64;
            let ghz = if r.mem.cpu_percent > 0.01 { (cycles / (r.mem.cpu_percent as f64 / 100.0) / 1e9).clamp(1.2, 3.3) } else { 3.0 };
            let (draw, l3raw) = if cycles > 1.0 {
                (
                    c.llc_misses as f64 * dram_ns * ghz / cycles,
                    c.llc_references.saturating_sub(c.llc_misses) as f64 * l3_ns * ghz / cycles,
                )
            } else {
                (0.0, 0.0)
            };
            let key = r.mem.key;
            seen.push(key);
            let st = self.per.entry(key).or_insert(Cls {
                dram: draw,
                l3: l3raw,
                shown: BottleneckKind::InsufficientData,
                cand: BottleneckKind::InsufficientData,
                cand_n: 0,
                fresh: true,
            });
            st.dram = 0.4 * draw + 0.6 * st.dram;
            st.l3 = 0.4 * l3raw + 0.6 * st.l3;
            let (d, l3) = (st.dram, st.l3);
            let bps = r.est_bytes_per_sec.unwrap_or(0.0);
            let share = if total_bps > 0.0 { bps / total_bps } else { 0.0 };
            let ipc = c.ipc().unwrap_or(1.0);
            let stall = d.min((1.0 - ipc / 4.0).max(0.0));
            let m = c.llc_misses as f64;
            let head = format!(
                "DRAM exposure {d:.2} (misses {}/s x {dram_ns:.0} ns {src}), IPC {ipc:.2}, stall <= {:.0}%, util {:.0}%",
                fmt_count(m),
                stall * 100.0,
                util * 100.0
            );
            let near = |x: f64, thr: f64| (x - thr).abs() <= 0.15 * thr;
            let mut cap = Confidence::High;
            let (kind, reason) = if cycles < 50e6 || events_lost > 0 {
                let why = if events_lost > 0 {
                    format!("{events_lost} ETW events lost this interval: counters undercounted")
                } else {
                    format!("only {} cycles/s (< 50 M): too little activity for a verdict", fmt_count(cycles))
                };
                (BottleneckKind::InsufficientData, why)
            } else if (util > 0.6 && share >= 0.25) || bps > 0.3 * ceiling {
                (
                    BottleneckKind::DramBandwidth,
                    format!("{:.0}% of DRAM traffic ({}) while system is at {:.0}% of the ceiling; {head}", share * 100.0, fmt_rate(bps), util * 100.0),
                )
            } else if ipc >= 1.5 {
                (BottleneckKind::Compute, format!("IPC {ipc:.2} >= 1.5: memory not limiting (stall <= {:.0}%); {head}", stall * 100.0))
            } else if d >= 1.2 {
                if near(d, 1.2) {
                    cap = Confidence::Medium;
                }
                (BottleneckKind::DramStreaming, format!("{head}; misses overlap (streaming)"))
            } else if d >= 0.4 && ipc < 0.7 {
                if near(d, 0.4) {
                    cap = Confidence::Medium;
                }
                (BottleneckKind::DramLatency, format!("{head}; few overlapping misses"))
            } else if d < 0.25 && l3 >= 0.3 && ipc < 1.0 {
                cap = Confidence::Medium;
                (BottleneckKind::L3Latency, format!("L3 exposure {l3:.2} (upper bound, {} L3 hits/s x {l3_ns:.0} ns); {head}", fmt_count(c.llc_references.saturating_sub(c.llc_misses) as f64)))
            } else if d < 0.25 && l3 < 0.3 {
                (BottleneckKind::Compute, format!("compute (core-bound: low memory exposure); {head}"))
            } else {
                cap = Confidence::Medium;
                (BottleneckKind::Mixed, format!("mixed / moderate memory; {head}"))
            };
            // Hysteresis: switch only after 3 consecutive wins of the same new kind.
            if st.fresh {
                st.fresh = false;
                st.shown = kind;
                st.cand = kind;
            }
            if kind == st.shown {
                st.cand = kind;
                st.cand_n = 0;
            } else if kind == st.cand {
                st.cand_n += 1;
                if st.cand_n >= 3 {
                    st.shown = kind;
                }
            } else {
                st.cand = kind;
                st.cand_n = 1;
            }
            let confidence = if events_lost > 0 {
                Confidence::Low
            } else if cycles >= 500e6 {
                Confidence::High
            } else if cycles >= 150e6 {
                Confidence::Medium
            } else {
                Confidence::Low
            }
            .min(cap);
            let reason = if st.shown == kind { reason } else { format!("{reason} [candidate: {} {}/3]", kind_label(kind), st.cand_n.max(1)) };
            r.bottleneck = Some(BottleneckInfo { kind: st.shown, confidence, dram_exposure: d, l3_exposure: l3, dram_stall_bound: stall, dram_ns_used: dram_ns, reason });
        }
        self.per.retain(|k, _| seen.contains(k));
        Saturation {
            bw_utilisation: util,
            bw_vs_measured: measured,
            latency_ratio: Some(ratio),
            congested,
            expected_dram_ns: Some(expected),
            level,
        }
    }
}

fn kind_label(k: BottleneckKind) -> &'static str {
    match k {
        BottleneckKind::InsufficientData => "insufficient data",
        BottleneckKind::Compute => "compute",
        BottleneckKind::L3Latency => "L3 latency",
        BottleneckKind::DramLatency => "DRAM latency",
        BottleneckKind::DramStreaming => "DRAM streaming",
        BottleneckKind::DramBandwidth => "DRAM bandwidth",
        BottleneckKind::Mixed => "mixed / moderate memory",
    }
}

fn fmt_count(n: f64) -> String {
    if n >= 1e9 {
        format!("{:.2}G", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.1}M", n / 1e6)
    } else if n >= 1e3 {
        format!("{:.1}k", n / 1e3)
    } else {
        format!("{n:.0}")
    }
}

fn fmt_rate(bps: f64) -> String {
    format!("{:.2} GB/s", bps / 1e9)
}

fn mock_dimms() -> Vec<DimmInfo> {
    let mut v = Vec::new();
    for ch in ['A', 'B', 'C', 'D'] {
        for slot in 1..=2u8 {
            let populated = ch == 'B' && slot == 1;
            let mut d = DimmInfo {
                populated,
                device_locator: format!("DIMM_{ch}{slot}"),
                bank_label: "NODE 1".into(),
                channel: Some(ch),
                slot: Some(slot),
                socket: 0,
                ..Default::default()
            };
            if populated {
                d.capacity_bytes = 32 * 1024 * 1024 * 1024;
                d.speed_mts = 2400;
                d.configured_speed_mts = 2400;
                d.manufacturer = "Hynix Semiconductor".into();
                d.part_number = "HMA84GR7AFR4N-UH".into();
                d.serial_number = "3F1A2C77".into();
                d.memory_type = "DDR4".into();
                d.data_width_bits = 64;
                d.ranks = 2;
                d.registered = true;
            }
            v.push(d);
        }
    }
    v
}

pub fn spawn(repaint: Repaint, cmd_rx: Receiver<UiCommand>) -> Receiver<Snapshot> {
    let (tx, rx) = crossbeam_channel::bounded::<Snapshot>(4);
    std::thread::Builder::new()
        .name("mock-source".into())
        .spawn(move || run(tx, repaint, cmd_rx))
        .expect("spawn mock thread");
    rx
}

fn run(tx: crossbeam_channel::Sender<Snapshot>, repaint: Repaint, cmd_rx: Receiver<UiCommand>) {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut procs: Vec<MockProc> = Vec::new();
    let mut next_pid = 4u32;
    // RA_MOCK_PROCS=N: generate N processes (all with PMC data, bottlenecks and history) to
    // reproduce the load of a live elevated session (~300 processes). Default: the ~60 specs below.
    let want: Option<usize> = std::env::var("RA_MOCK_PROCS").ok().and_then(|v| v.trim().parse().ok());
    let mut all_specs = specs();
    if let Some(n) = want {
        let base: usize = all_specs.iter().map(|s| s.count).sum();
        if n > base {
            // Extra processes cycle through the non-kernel specs, one process per spec per round.
            let extra: Vec<usize> = (2..all_specs.len()).collect();
            for i in 0..(n - base) {
                all_specs[extra[i % extra.len()]].count += 1;
            }
        }
    }
    for sp in all_specs {
        for _ in 0..sp.count {
            let pid = match sp.name {
                "System" => 4,
                "Registry" => 124,
                _ => {
                    next_pid += 4 * (1 + (rng.next() * 40.0) as u32);
                    next_pid
                }
            };
            let ws = rng.range(sp.ws_mb.0, sp.ws_mb.1) * MIB;
            procs.push(MockProc {
                key: ProcKey { pid, create_time: 133_800_000_000_000_000 + pid as u64 * 10_000_000 },
                name: sp.name,
                exe: format!("C:\\Program Files\\{}\\{}", sp.name.trim_end_matches(".exe"), sp.name),
                ws,
                ws_target: ws,
                ws_range: (sp.ws_mb.0 * MIB, sp.ws_mb.1 * MIB),
                peak: ws * 1.1,
                private_ratio: rng.range(0.5, 0.95),
                cpu_base: rng.range(sp.cpu.0, sp.cpu.1),
                ipc_base: rng.range(sp.ipc.0, sp.ipc.1),
                mpki_base: rng.range(sp.mpki.0, sp.mpki.1),
                miss_ratio: rng.range(0.08, 0.7),
                hog: sp.hog,
                period: rng.range(8.0, 40.0),
                duty: rng.range(0.25, 0.55),
                phase: rng.range(0.0, 40.0),
                jitter: 0.0,
                env: 0.5,
                alive: true,
            });
        }
    }

    if let Some(n) = want {
        procs.truncate(n.max(1));
        log::info!("mock: RA_MOCK_PROCS={n} -> {} processes", procs.len());
    }
    let dimms = mock_dimms();
    let states = pmc_states();
    let mut state_idx = 0usize;
    let mut paused = false;
    let mut t = 0.0f64;
    let mut in_use = 17.0 * GIB;
    let mut standby = 9.0 * GIB;
    let mut next_pid_spawn = 0.0f64;
    let mut tick_n = 0u64;
    let mut congested = false;
    let mut cal_start: Option<f64> = None;
    let mut cal = CalibrationState::NotRun;
    let mut lat: Option<LatencySample> = None;
    let mut classifier = Classifier::default();
    let mut tick = TICK;
    let mut game = game::MockGame::new();

    loop {
        // Wait for the next tick, handling commands as they arrive.
        let deadline = std::time::Instant::now() + tick;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match cmd_rx.recv_timeout(left) {
                Ok(UiCommand::SetPaused(p)) => paused = p,
                Ok(UiCommand::CyclePmcStatus) => {
                    state_idx = (state_idx + 1) % states.len();
                    log::info!("mock: PmcStatus -> {:?}", states[state_idx]);
                    // Send immediately so the change is visible without waiting for the tick.
                    break;
                }
                Ok(UiCommand::RestartAsAdmin) => log::info!("mock: RestartAsAdmin requested (no-op in mock)"),
                Ok(UiCommand::RunCalibration) => {
                    if game.is_recording() {
                        log::info!("mock: calibration refused while recording");
                    } else if cal_start.is_none() {
                        log::info!("mock: calibration started");
                        cal_start = Some(t);
                        cal = CalibrationState::Running(0.0);
                    }
                }
                Ok(UiCommand::ToggleCongested) => {
                    congested = !congested;
                    log::info!("mock: congested scenario = {congested}");
                }
                Ok(UiCommand::SetTarget(t)) => game.set_target(t),
                Ok(UiCommand::StartRecording) => game.start(),
                Ok(UiCommand::ToggleRecording) => {
                    let was = game.is_recording();
                    if was { game.stop() } else { game.start() }
                    hotkey::play(match (was, game.is_recording()) {
                        (true, _) => Cue::Stopped,
                        (false, true) => Cue::Started,
                        (false, false) => Cue::Failed,
                    });
                    break;
                }
                Ok(UiCommand::StopRecording) => {
                    game.stop();
                    // Publish the report right away instead of waiting for the tick.
                    break;
                }
                Err(RecvTimeoutError::Timeout) => break,
                Ok(UiCommand::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if paused {
            continue;
        }
        let dt = tick.as_secs_f64();
        t += dt;
        // Calibration animation (fast ticks while it runs so the progress bar is smooth).
        if let Some(t0) = cal_start {
            let p = ((t - t0) / CAL_SECS) as f32;
            if p >= 1.0 {
                cal = CalibrationState::Done(mock_ceiling());
                cal_start = None;
                tick = TICK;
            } else {
                cal = CalibrationState::Running(p);
                tick = Duration::from_millis(200);
            }
        }
        tick_n += 1;
        let status = states[state_idx].clone();
        let running = status == PmcStatus::Running;

        // Process churn: occasionally one chrome tab process dies and another starts.
        if t > next_pid_spawn {
            next_pid_spawn = t + rng.range(20.0, 50.0);
            if let Some(p) = procs.iter_mut().find(|p| p.name == "chrome.exe" && p.alive && rng.next() < 0.3) {
                next_pid += 4 * (1 + (rng.next() * 30.0) as u32);
                p.key = ProcKey { pid: next_pid, create_time: 133_800_000_000_000_000 + (t * 1e7) as u64 + next_pid as u64 };
                p.ws = rng.range(70.0, 300.0) * MIB;
                p.ws_target = p.ws;
                p.peak = p.ws;
            }
        }

        let mut rows: Vec<ProcessRow> = Vec::with_capacity(procs.len());
        let mut raw: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(procs.len()); // misses, refs, instr, cycles per s
        for p in procs.iter_mut() {
            // Working set drift.
            if rng.next() < 0.02 {
                p.ws_target = rng.range(p.ws_range.0, p.ws_range.1);
            }
            p.ws += (p.ws_target - p.ws) * 0.08 + rng.noise() * p.ws * 0.004;
            p.ws = p.ws.max(1.0 * MIB);
            p.peak = p.peak.max(p.ws);
            p.jitter = (p.jitter * 0.8 + rng.noise() * 0.5).clamp(-1.0, 1.0);

            // Burst envelope: 1 in the loud phase, ~0.08 in the quiet one, smoothed edges.
            let env = if p.hog {
                let ph = ((t + p.phase) / p.period).fract();
                let target = if ph < p.duty { 1.0 } else { 0.08 };
                p.env += (target - p.env) * 0.5;
                p.env
            } else {
                0.55 + 0.25 * p.jitter
            };
            let cpu = (p.cpu_base * (0.35 + 0.9 * env) * (1.0 + 0.25 * p.jitter)).max(0.0);
            let mpki = (p.mpki_base * (0.5 + 0.9 * env) * (1.0 + 0.2 * p.jitter)).clamp(0.1, 40.0);
            let ipc = (p.ipc_base * (1.15 - 0.35 * env.min(1.0) * (mpki / 20.0).min(1.0) - 0.1 * p.jitter)).clamp(0.3, 2.5);
            let cycles = cpu / 100.0 * CLOCK_HZ;
            let instr = cycles * ipc;
            let misses = instr * mpki / 1000.0;
            let refs = (misses / p.miss_ratio).max(misses);
            raw.push((misses, refs, instr, cycles));

            rows.push(ProcessRow {
                mem: ProcessMem {
                    key: p.key,
                    name: p.name.to_string(),
                    exe_path: Some(p.exe.clone()),
                    working_set: p.ws as u64,
                    private_bytes: (p.ws * p.private_ratio) as u64,
                    peak_working_set: p.peak as u64,
                    page_faults_per_sec: (cpu * 3.0 * (1.0 + rng.noise())).max(0.0),
                    cpu_percent: cpu as f32,
                },
                pmc: None,
                est_bytes_per_sec: None,
                bottleneck: None,
            });
        }

        // Cap total traffic at ~15 GB/s by scaling all miss counts proportionally.
        let total_bw: f64 = raw.iter().map(|r| r.0 * 64.0).sum();
        // Congested scenario (F10): push the total to ~14.5 GB/s, near the mock ceiling.
        let scale = if congested && total_bw > 0.0 {
            (14.5e9 * (1.0 + 0.03 * rng.noise())) / total_bw
        } else if total_bw > 9.0e9 {
            9.0e9 / total_bw
        } else {
            1.0
        };
        let mut total = PmcCounts::default();
        let mut est_total = 0.0;
        if running {
            for (row, r) in rows.iter_mut().zip(raw.iter()) {
                let misses = (r.0 * scale).round();
                let refs = (r.1 * scale).round().max(misses);
                let c = PmcCounts {
                    llc_misses: misses as u64,
                    llc_references: refs as u64,
                    instructions: r.2.round() as u64,
                    cycles: r.3.round() as u64,
                };
                total.add(&c);
                row.est_bytes_per_sec = Some(c.est_dram_bytes() as f64);
                est_total += c.est_dram_bytes() as f64;
                row.pmc = Some(c);
            }
        }

        // Memory composition.
        let total_phys = 32.0 * GIB;
        in_use = (in_use + rng.noise() * 0.08 * GIB + (17.5 * GIB - in_use) * 0.01).clamp(12.0 * GIB, 24.0 * GIB);
        standby = (standby + rng.noise() * 0.1 * GIB + (9.0 * GIB - standby) * 0.01).clamp(3.0 * GIB, 12.0 * GIB);
        let modified = (0.35 + 0.15 * (t / 17.0).sin()) * GIB;
        let free = (total_phys - in_use - standby - modified).max(0.2 * GIB);
        let avail = standby + free;
        let mem = MemTotals {
            total_phys: total_phys as u64,
            avail_phys: avail as u64,
            used_phys: (total_phys - avail) as u64,
            commit_total: (in_use * 1.35) as u64,
            commit_limit: (total_phys * 1.5) as u64,
            system_cache: (standby * 0.8) as u64,
            kernel_paged: (0.45 * GIB) as u64,
            kernel_nonpaged: (0.38 * GIB) as u64,
            load_percent: ((total_phys - avail) / total_phys * 100.0) as u32,
            standby: Some(standby as u64),
            modified: Some(modified as u64),
            free_zero: Some(free as u64),
        };

        // Channel estimates: even interleave across populated channels, within channel by capacity.
        let mut channels: Vec<ChannelEstimate> = Vec::new();
        for (idx, d) in dimms.iter().enumerate() {
            if !d.populated {
                continue;
            }
            let ch = d.channel.unwrap_or('?');
            match channels.iter_mut().find(|c| c.socket == d.socket && c.channel == ch) {
                Some(c) => {
                    c.dimm_indices.push(idx);
                    c.peak_bytes_per_sec = c.peak_bytes_per_sec.max(d.peak_bytes_per_sec() as f64);
                }
                None => channels.push(ChannelEstimate {
                    socket: d.socket,
                    channel: ch,
                    dimm_indices: vec![idx],
                    est_bytes_per_sec: 0.0,
                    peak_bytes_per_sec: d.peak_bytes_per_sec() as f64,
                }),
            }
        }
        let n = channels.len().max(1) as f64;
        for c in channels.iter_mut() {
            c.est_bytes_per_sec = if running { est_total / n } else { 0.0 };
        }

        // Latency probe: DRAM sample every ~2 s (4 ticks), caches fixed in cycles. Paused during calibration.
        let calibrating = matches!(cal, CalibrationState::Running(_));
        if !calibrating && (lat.is_none() || tick_n % 4 == 1) {
            let ns = (loaded_ns(est_total) + rng.noise() * 3.0).max(IDLE_NS - 1.0);
            lat = Some(LatencySample {
                taken_at: SystemTime::now(),
                l1: level(1.7, 4.0),
                l2: level(5.0, 12.0),
                l3: level(L3_NS, 45.0),
                dram_ns: ns,
                dram_best_ns: (ns * 0.96).max(IDLE_NS),
                dram_idle_ns: Some(IDLE_NS),
                page_size: 4096,
                probe_cpu: 26,
                numa_node: 0,
                tsc_ghz: TSC_GHZ,
                duty_cycle: 0.001 + 0.0002 * rng.noise(),
            });
        }
        let saturation = match (&lat, running) {
            (Some(l), true) => {
                let (ceil, measured) = match &cal {
                    CalibrationState::Done(c) => (c.read_bps, true),
                    _ => (PEAK_BPS, false),
                };
                Some(classifier.update(&mut rows, l, est_total, ceil, measured, if tick_n.is_multiple_of(37) { 12 } else { 0 }))
            }
            _ => None,
        };

        let snap = Snapshot {
            taken_at: SystemTime::now(),
            mem,
            dimms: dimms.clone(),
            channels,
            processes: rows,
            pmc_status: status,
            pmc_total_per_sec: running.then_some(total),
            est_total_bytes_per_sec: running.then_some(est_total),
            events_lost: if running && tick_n.is_multiple_of(37) { 12 } else { 0 },
            cpu_name: "Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz".into(),
            logical_cpus: 28,
            numa_nodes: 1,
            self_cpu_percent: (1.2 + rng.noise() * 0.6) as f32,
            latency: lat.clone(),
            calibration: cal.clone(),
            saturation,
            game: game.tick(dt, None),
        };
        if tx.try_send(snap).is_err() {
            // UI is behind or gone; drop the snapshot (disconnected is detected via the command channel).
        }
        repaint();
    }
}
