//! Game bottleneck verdict engine, session reports and advice (docs/GAME_BOTTLENECK.md, WP-C). Pure logic.
//!
//! Counts in `ThreadStat::counts` are assumed to be deltas over the last ~1 s tick.

pub mod advice;
pub mod report;
pub mod roles;
pub mod store;

use latency::classify::{MAX_GHZ, MIN_CYCLES_PER_SEC, MIN_GHZ};
use model::{
    Advice, ChainPart, Confidence, CurvePoint, DimmInfo, FrameStats, GameAnalysis, GameVerdict,
    GpuStats, Pressure, ThreadStat,
};
use std::collections::{HashMap, VecDeque};

pub use advice::channel_advice;
pub use report::{Recorder, compare};
pub use roles::{Roles, classify_threads};

// ---- decision-rule thresholds (docs/GAME_BOTTLENECK.md) ----
pub const HARD_FAULTS_RAMSPACE: f64 = 200.0;
pub const PAGES_INPUT_RAMSPACE: f64 = 500.0;
pub const AVAILABLE_FRAC_RAMSPACE: f64 = 0.05;
pub const VRAM_FULL_FRAC: f64 = 0.90;
pub const VRAM_SHARED_GROWTH_BYTES: u64 = 64 << 20;
pub const GPU_BOUND_UTIL: f32 = 0.90;
pub const CAPPED_GPU_MAX: f32 = 0.85;
pub const CAPPED_MAIN_MAX: f32 = 0.85;
/// Frames within this fraction of the cap interval count as "on the cap".
pub const CAPPED_BAND: f32 = 0.12;
/// Share of window frames that must sit inside the band for Capped.
pub const CAPPED_BAND_SHARE: f32 = 0.60;
pub const CAP_TOLERANCE: f32 = 0.03;
pub const COMMON_CAPS: [f32; 9] = [30.0, 60.0, 72.0, 75.0, 90.0, 120.0, 144.0, 165.0, 240.0];
/// Refresh rates whose integer divisors (V-Sync intervals 1..=4) count as a cap.
pub const REFRESH_RATES: [f32; 5] = [60.0, 120.0, 144.0, 165.0, 240.0];
pub const MAX_SYNC_DIVISOR: u32 = 4;
pub const ALL_CORES_BUSY: f32 = 0.90;
pub const CPU_GPU_MAX: f32 = 0.80;
pub const CPU_MAIN_MIN: f32 = 0.85;
/// Critical thread's low RAM-wait share needed for CpuWaitingRam.
pub const WAITING_RAM_LOW: f32 = 0.30;
/// Bandwidth (fraction of the ceiling) or loaded/idle latency ratio needed for CpuWaitingRam.
pub const WAITING_RAM_BW_FRAC: f64 = 0.40;
pub const WAITING_RAM_LATENCY_RATIO: f64 = 1.3;
/// RAM exposure divisors: low = exposure / 6 (heavy overlap), high = exposure / 1.5.
pub const RAM_LOW_DIV: f64 = 6.0;
pub const RAM_HIGH_DIV: f64 = 1.5;
/// IPC at which a thread is assumed to have no stall time left (high-end bound: 1 - ipc / this).
pub const RAM_IPC_FULL: f64 = 2.0;
pub const CONTRIBUTING_RAM_SHARE: f32 = 0.15;
// ---- chain rules ----
pub const CHAIN_GPU_MAX: f32 = 0.70;
pub const CHAIN_FILL: f32 = 0.85;
pub const CHAIN_WORKER_MIN: f32 = 0.30;
pub const CHAIN_PART_MAX: f32 = 0.70;
pub const CHAIN_CPU_FALLBACK: f32 = 0.50;
pub const CHAIN_MAIN_FALLBACK: f32 = 0.60;
pub const ENGINE_ROLE_MAX: f32 = 0.60;
pub const ENGINE_CHAIN_MAX: f32 = 0.70;
pub const ENGINE_CPU_MAX: f32 = 0.70;
/// Share of window frames within `CAPPED_BAND` of the median needed to call frame pacing steady.
pub const ENGINE_STEADY_SHARE: f32 = 0.80;
pub const ENGINE_SLEEP_SHARE: f32 = 0.30;
pub const GPU_CAPACITY_MIN_UTIL: f32 = 0.05;
pub const GPU_CAPACITY_MAX_FPS: f32 = 1000.0;
pub const STUTTER_P99_FACTOR: f32 = 2.5;
pub const STUTTER_MIN_COUNT: usize = 3;
// ---- smoothing / confidence ----
pub const SMOOTH_TICKS: usize = 10;
pub const MIN_HOLD_SECS: f64 = 3.0;
pub const CONF_HIGH: f32 = 0.75;
pub const CONF_MEDIUM: f32 = 0.50;
pub const MIN_TICKS_FOR_CONFIDENCE: usize = 3;
/// Ticks (1 s each) kept for the VRAM growth window and the frame window.
pub const WINDOW_TICKS: usize = 5;
pub const HARD_FAULT_SUSTAIN_TICKS: usize = 3;
// ---- warnings ----
pub const THROTTLE_PERF_PCT: f32 = 90.0;
pub const THROTTLE_LOAD: f32 = 0.5;
pub const PRESENTER_GHZ_LOW_FACTOR: f32 = 0.75;
pub const MAX_THREADS_SHOWN: usize = 8;

pub struct TickInput<'a> {
    pub exe: &'a str,
    pub pid: u32,
    pub now_secs: f64,
    pub frames: Option<&'a FrameStats>,
    pub gpu: GpuStats,
    /// Target threads, presenter flagged.
    pub threads: &'a [ThreadStat],
    pub pressure: Pressure,
    /// 0..1 of all logical CPUs.
    pub total_cpu_busy: Option<f32>,
    pub pmc_confidence_high: bool,
    pub events_lost: u64,
    /// DRAM latency to use (curve-expected or idle).
    pub dram_ns: Option<f64>,
    /// Idle (unloaded) DRAM latency, to judge how loaded the memory is (loaded / idle ratio).
    pub idle_dram_ns: Option<f64>,
    pub curve: Option<&'a [CurvePoint]>,
    pub ceiling_bps: Option<f64>,
    pub total_bps: Option<f64>,
    /// Target process's own estimated DRAM bytes/s this tick (None if unknown).
    pub target_bps: Option<f64>,
    pub hags: bool,
    pub dimms: &'a [DimmInfo],
    /// (exe, cpu fraction, DRAM bytes/s, GPU util) of other processes.
    pub other_procs: &'a [(String, f32, f64, f32)],
}

/// Plain title and one sentence for a verdict.
pub fn verdict_text(v: GameVerdict) -> (&'static str, &'static str) {
    match v {
        GameVerdict::Capped => (
            "At its frame limit",
            "Running at its frame limit: your PC has performance to spare.",
        ),
        GameVerdict::Gpu => ("Graphics card limit", "Your graphics card is the limit."),
        GameVerdict::CpuMainThread => (
            "Main CPU thread limit",
            "The game's main CPU thread is the limit.",
        ),
        GameVerdict::CpuWaitingRam => (
            "CPU waiting on RAM speed",
            "The CPU is waiting on RAM speed.",
        ),
        GameVerdict::CpuAllCores => ("All CPU cores busy", "All CPU cores are busy."),
        GameVerdict::CpuChain => (
            "Graphics card waiting on the CPU",
            "Your graphics card is waiting on the CPU: no single core is full, but the game's CPU work runs as a chain.",
        ),
        GameVerdict::EngineLimited => (
            "The game limits itself",
            "Neither your graphics card nor any CPU core is the limit: the game is waiting on itself.",
        ),
        GameVerdict::RamSpace => (
            "Out of RAM space",
            "Running out of RAM space: Windows is swapping to disk.",
        ),
        GameVerdict::Vram => ("Out of graphics memory", "Running out of graphics memory."),
        GameVerdict::Stutters => (
            "Stutters",
            "Smooth mostly, with stutters from loading or background apps.",
        ),
        GameVerdict::NotSure => (
            "Not sure yet",
            "Not sure yet: record for longer in a busy scene.",
        ),
    }
}

const ALL_VERDICTS: [GameVerdict; 11] = [
    GameVerdict::NotSure,
    GameVerdict::Capped,
    GameVerdict::Gpu,
    GameVerdict::CpuMainThread,
    GameVerdict::CpuWaitingRam,
    GameVerdict::CpuAllCores,
    GameVerdict::CpuChain,
    GameVerdict::EngineLimited,
    GameVerdict::RamSpace,
    GameVerdict::Vram,
    GameVerdict::Stutters,
];

pub(crate) fn verdict_name(v: GameVerdict) -> &'static str {
    match v {
        GameVerdict::NotSure => "NotSure",
        GameVerdict::Capped => "Capped",
        GameVerdict::Gpu => "Gpu",
        GameVerdict::CpuMainThread => "CpuMainThread",
        GameVerdict::CpuWaitingRam => "CpuWaitingRam",
        GameVerdict::CpuAllCores => "CpuAllCores",
        GameVerdict::CpuChain => "CpuChain",
        GameVerdict::EngineLimited => "EngineLimited",
        GameVerdict::RamSpace => "RamSpace",
        GameVerdict::Vram => "Vram",
        GameVerdict::Stutters => "Stutters",
    }
}

pub(crate) fn verdict_from_name(s: &str) -> Option<GameVerdict> {
    ALL_VERDICTS.into_iter().find(|v| verdict_name(*v) == s)
}

pub(crate) fn confidence_from_share(share: f32) -> Confidence {
    if share >= CONF_HIGH {
        Confidence::High
    } else if share >= CONF_MEDIUM {
        Confidence::Medium
    } else {
        Confidence::Low
    }
}

/// The game's main (game logic) thread, by name and busy ranking (see `roles`).
pub fn main_thread(threads: &[ThreadStat]) -> Option<&ThreadStat> {
    classify_threads(threads).main
}

/// (low, high) fraction of the thread's time stalled on RAM; None without usable counts.
/// exposure = misses x ns x GHz / cycles; low = exposure / 6; high = min(exposure / 1.5, 1 - IPC / 2).
pub fn thread_ram_range(t: &ThreadStat, dram_ns: Option<f64>) -> Option<(f32, f32)> {
    let ns = dram_ns?;
    let c = &t.counts;
    if (c.cycles as f64) < MIN_CYCLES_PER_SEC {
        return None;
    }
    let ipc = c.ipc()?;
    let ghz = if t.busy > 0.0 {
        c.cycles as f64 / f64::from(t.busy) / 1e9
    } else {
        2.4
    }
    .clamp(MIN_GHZ, MAX_GHZ);
    let exposure = c.llc_misses as f64 * ns * ghz / c.cycles as f64;
    let high = (exposure / RAM_HIGH_DIV)
        .min(1.0 - ipc / RAM_IPC_FULL)
        .clamp(0.0, 1.0);
    let low = (exposure / RAM_LOW_DIV).clamp(0.0, 1.0).min(high);
    Some((low as f32, high as f32))
}

/// Upper end of `thread_ram_range`.
pub fn thread_ram_share(t: &ThreadStat, dram_ns: Option<f64>) -> Option<f32> {
    thread_ram_range(t, dram_ns).map(|r| r.1)
}

pub(crate) fn pct(x: f32) -> String {
    format!("{:.0}%", x * 100.0)
}

/// The cap (a common cap, or a refresh rate divided by 1..=4) that `fps` sits within tolerance of.
pub(crate) fn nearest_cap(fps: f32) -> Option<f32> {
    let divided = REFRESH_RATES
        .iter()
        .flat_map(|r| (1..=MAX_SYNC_DIVISOR).map(move |n| r / n as f32));
    COMMON_CAPS
        .iter()
        .copied()
        .chain(divided)
        .filter(|c| (fps - c).abs() <= c * CAP_TOLERANCE)
        .min_by(|a, b| (fps - a).abs().total_cmp(&(fps - b).abs()))
}

fn window_ms(f: &FrameStats) -> &[f32] {
    let n = ((f.fps_avg * WINDOW_TICKS as f32).ceil() as usize).max(1);
    let r = &f.recent_ms;
    &r[r.len().saturating_sub(n)..]
}

/// Share of frames whose time lies within `band` (fraction) of `centre_ms`.
fn share_near(ms: &[f32], centre_ms: f32, band: f32) -> f32 {
    if ms.is_empty() || centre_ms <= 0.0 {
        return 0.0;
    }
    let n = ms
        .iter()
        .filter(|&&m| (m - centre_ms).abs() <= centre_ms * band)
        .count();
    n as f32 / ms.len() as f32
}

/// The cap implied by the window's median frame time (robust against stutters and pacing jitter).
fn median_cap(f: &FrameStats) -> Option<f32> {
    let win = window_ms(f);
    if win.len() < 10 {
        return None;
    }
    let med = median(win, f.frame_ms_avg);
    if med <= 0.0 {
        return None;
    }
    nearest_cap(1000.0 / med)
}

/// Cap the game runs at: median fps near a common cap and most frames close to the cap interval.
fn detect_cap(f: &FrameStats) -> Option<f32> {
    let cap = median_cap(f)?;
    (share_near(window_ms(f), 1000.0 / cap, CAPPED_BAND) >= CAPPED_BAND_SHARE).then_some(cap)
}

/// Frame pacing is steady: most frames sit close to the window median.
fn steady_pacing(ms: &[f32]) -> bool {
    ms.len() >= 10 && share_near(ms, median(ms, 0.0), CAPPED_BAND) >= ENGINE_STEADY_SHARE
}

fn median(ms: &[f32], fallback: f32) -> f32 {
    if ms.is_empty() {
        return fallback;
    }
    let mut v = ms.to_vec();
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

struct Eval {
    verdict: GameVerdict,
    reason: String,
    secondary: Option<String>,
}

/// Per-tick derived numbers shared by the rules, the chain bar and the advice.
struct Calc<'a> {
    roles: Roles<'a>,
    frame_ms: f32,
    main_ms: f32,
    render_ms: f32,
    rhi_ms: f32,
    worker_ms: f32,
    gpu_ms: f32,
    worker: Option<&'a ThreadStat>,
    /// Busiest of main / render / RHI with its plain label.
    limit: Option<(&'a ThreadStat, &'static str)>,
    limit_busy: f32,
    /// Thread whose RAM wait matters most (ms-weighted), and its (low, high) share.
    crit: Option<&'a ThreadStat>,
    range: Option<(f32, f32)>,
    capacity: Option<f32>,
}

impl Calc<'_> {
    fn main_busy(&self) -> f32 {
        self.roles.main.map_or(0.0, |t| t.busy)
    }
    fn crit_label(&self) -> &'static str {
        match (self.crit, self.roles.main) {
            (Some(c), Some(m)) if c.tid == m.tid => "main thread",
            (Some(c), _) if self.worker.is_some_and(|w| w.tid == c.tid) => "helper thread",
            (Some(c), _) if self.limit.is_some_and(|l| l.0.tid == c.tid) => {
                self.limit.map_or("main thread", |l| l.1)
            }
            _ => "main thread",
        }
    }
}

fn calc<'a>(inp: &'a TickInput, f: Option<&FrameStats>) -> Calc<'a> {
    let roles = classify_threads(inp.threads);
    let frame_ms = f.map_or(0.0, |f| f.frame_ms_avg);
    let ms = |t: Option<&ThreadStat>| t.map_or(0.0, |t| t.busy * frame_ms);
    let worker = roles.longest_worker();
    let mut limit: Option<(&ThreadStat, &'static str)> = None;
    for (t, label) in [
        (roles.main, "main thread"),
        (roles.render, "render thread"),
        (roles.rhi, "graphics-submission (RHI) thread"),
    ] {
        if let Some(t) = t
            && limit.is_none_or(|l| t.busy > l.0.busy)
        {
            limit = Some((t, label));
        }
    }
    let limit_busy = limit.map_or(0.0, |l| l.0.busy);
    // Critical thread: highest ms-weighted upper RAM share among main, longest helper and the limiter.
    let mut crit: Option<(&ThreadStat, (f32, f32), f32)> = None;
    for t in [roles.main, worker, limit.map(|l| l.0)]
        .into_iter()
        .flatten()
    {
        if let Some(r) = thread_ram_range(t, inp.dram_ns) {
            let w = r.1 * t.busy;
            if crit.is_none_or(|c| w > c.2) {
                crit = Some((t, r, w));
            }
        }
    }
    let capacity = (inp.gpu.util >= GPU_CAPACITY_MIN_UTIL)
        .then(|| f.map_or(0.0, |f| f.fps_avg) / inp.gpu.util)
        .filter(|c| *c > 0.0)
        .map(|c| c.min(GPU_CAPACITY_MAX_FPS));
    Calc {
        main_ms: ms(roles.main),
        render_ms: ms(roles.render),
        rhi_ms: ms(roles.rhi),
        worker_ms: ms(worker),
        gpu_ms: inp.gpu.util * frame_ms,
        worker,
        limit,
        limit_busy,
        crit: crit.map(|c| c.0),
        range: crit.map(|c| c.1),
        capacity,
        frame_ms,
        roles,
    }
}

fn chain_parts(c: &Calc) -> Vec<ChainPart> {
    if c.frame_ms <= 0.0 {
        return Vec::new();
    }
    let part = |label: &str, ms: f32, parallel: bool| ChainPart {
        label: label.to_string(),
        ms,
        parallel,
    };
    let mut v = Vec::new();
    if c.roles.main.is_some() {
        v.push(part("Game thread", c.main_ms, false));
    }
    if c.worker.is_some() {
        v.push(part("Physics/helpers (longest)", c.worker_ms, true));
    }
    if c.roles.render.is_some() {
        v.push(part("Render thread", c.render_ms, false));
    }
    if c.roles.rhi.is_some() {
        v.push(part("Graphics submission (RHI)", c.rhi_ms, false));
    }
    v.push(part("Graphics card", c.gpu_ms, false));
    v
}

fn thread_phrase(label: &str, t: &ThreadStat) -> String {
    match t.name.as_deref().filter(|n| !n.is_empty()) {
        Some(n) => format!("{label} ({n})"),
        None => label.to_string(),
    }
}

/// Owns smoothing state for one target.
#[derive(Default)]
pub struct Analyzer {
    raw_hist: VecDeque<GameVerdict>,
    shown: Option<(GameVerdict, f64)>,
    faults: VecDeque<f64>,
    shared: VecDeque<u64>,
    reasons: HashMap<GameVerdict, (String, Option<String>)>,
    last_raw: GameVerdict,
}

fn push_cap<T>(q: &mut VecDeque<T>, v: T, cap: usize) {
    q.push_back(v);
    while q.len() > cap {
        q.pop_front();
    }
}

impl Analyzer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Target changed: drop all smoothing state.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Unsmoothed verdict of the last `tick` (feed to `Recorder::push`).
    pub fn last_raw(&self) -> GameVerdict {
        self.last_raw
    }

    pub fn tick(&mut self, inp: &TickInput) -> GameAnalysis {
        push_cap(
            &mut self.faults,
            inp.pressure.target_hard_faults_per_sec,
            HARD_FAULT_SUSTAIN_TICKS,
        );
        push_cap(&mut self.shared, inp.gpu.proc_shared_bytes, WINDOW_TICKS);

        let c = calc(inp, inp.frames);
        let ev = self.evaluate(inp, &c);
        self.last_raw = ev.verdict;
        self.reasons.insert(ev.verdict, (ev.reason, ev.secondary));
        push_cap(&mut self.raw_hist, ev.verdict, SMOOTH_TICKS);

        let verdict = self.smooth(inp.now_secs);
        let agree = self.raw_hist.iter().filter(|v| **v == verdict).count();
        let confidence = if verdict == GameVerdict::NotSure {
            None
        } else if self.raw_hist.len() < MIN_TICKS_FOR_CONFIDENCE {
            Some(Confidence::Low)
        } else {
            Some(confidence_from_share(
                agree as f32 / self.raw_hist.len() as f32,
            ))
        };
        let (reason, secondary) = self
            .reasons
            .get(&verdict)
            .cloned()
            .unwrap_or_else(|| (verdict_text(verdict).1.to_string(), None));

        let frames = inp.frames.cloned().unwrap_or_default();
        let mut threads: Vec<ThreadStat> = inp.threads.to_vec();
        threads.sort_by(|a, b| {
            b.is_presenter
                .cmp(&a.is_presenter)
                .then(b.busy.total_cmp(&a.busy))
        });
        threads.truncate(MAX_THREADS_SHOWN);

        let advice = make_advice(inp, verdict, &frames, &c);
        GameAnalysis {
            exe: inp.exe.to_string(),
            pid: inp.pid,
            frames,
            gpu: inp.gpu,
            threads,
            pressure: inp.pressure,
            main_thread_busy: c.main_busy(),
            main_thread_ram_share: c.range.map(|r| r.1),
            ram_share_range: c.range,
            main_thread_name: c.roles.main.and_then(|t| t.name.clone()),
            gpu_fps_capacity: c.capacity,
            chain: chain_parts(&c),
            verdict,
            confidence,
            reason,
            secondary,
            warnings: warnings(inp),
            advice,
        }
    }

    fn smooth(&mut self, now: f64) -> GameVerdict {
        let cur = self.shown.map(|s| s.0);
        // Majority; ties go to the shown verdict, then the most recent.
        let mut best: Option<(usize, bool, usize, GameVerdict)> = None;
        for (i, v) in self.raw_hist.iter().enumerate() {
            let n = self.raw_hist.iter().filter(|x| *x == v).count();
            let key = (n, Some(*v) == cur, i, *v);
            if best.is_none_or(|b| (key.0, key.1, key.2) > (b.0, b.1, b.2)) {
                best = Some(key);
            }
        }
        let winner = best.map_or(GameVerdict::NotSure, |b| b.3);
        match self.shown {
            None => self.shown = Some((winner, now)),
            Some((v, since)) if v != winner && now - since >= MIN_HOLD_SECS => {
                self.shown = Some((winner, now))
            }
            _ => {}
        }
        self.shown.map_or(winner, |s| s.0)
    }

    fn evaluate(&self, inp: &TickInput, c: &Calc) -> Eval {
        let ev = |verdict, reason: String, secondary| Eval {
            verdict,
            reason,
            secondary,
        };
        // 1. no frames
        let f = match inp.frames {
            Some(f) if f.fps_avg > 0.0 && f.frame_ms_avg > 0.0 => f,
            _ => {
                return ev(
                    GameVerdict::NotSure,
                    "The game is not drawing frames right now.".into(),
                    None,
                );
            }
        };
        let g = &inp.gpu;
        let p = &inp.pressure;
        let main_busy = c.main_busy();
        // 2. RAM space
        let faults_sustained = self.faults.len() >= HARD_FAULT_SUSTAIN_TICKS
            && self.faults.iter().sum::<f64>() / self.faults.len() as f64 > HARD_FAULTS_RAMSPACE;
        let ram_total: u64 = inp
            .dimms
            .iter()
            .filter(|d| d.populated)
            .map(|d| d.capacity_bytes)
            .sum();
        let low_avail = ram_total > 0
            && (p.available_bytes as f64) < ram_total as f64 * AVAILABLE_FRAC_RAMSPACE;
        if faults_sustained {
            return ev(
                GameVerdict::RamSpace,
                format!(
                    "The game is hitting the page file about {:.0} times per second (hard faults).",
                    p.target_hard_faults_per_sec
                ),
                None,
            );
        }
        if p.pages_input_per_sec > PAGES_INPUT_RAMSPACE && low_avail {
            return ev(
                GameVerdict::RamSpace,
                format!(
                    "Windows is reading {:.0} pages per second from disk and only {:.1} GB of RAM space is free.",
                    p.pages_input_per_sec,
                    p.available_bytes as f64 / 1e9
                ),
                None,
            );
        }
        // 3. graphics memory
        if g.adapter_dedicated_total > 0 {
            let full = g.adapter_dedicated_used as f64 / g.adapter_dedicated_total as f64;
            let growth = match (self.shared.front(), self.shared.back()) {
                (Some(a), Some(b)) if self.shared.len() >= 2 => b.saturating_sub(*a),
                _ => 0,
            };
            if full >= VRAM_FULL_FRAC && growth > VRAM_SHARED_GROWTH_BYTES {
                return ev(
                    GameVerdict::Vram,
                    format!(
                        "Graphics memory is {:.0}% full and the game is spilling {:.0} MB more into system memory.",
                        full * 100.0,
                        growth as f64 / 1e6
                    ),
                    None,
                );
            }
        }
        // 4. GPU
        if g.util >= GPU_BOUND_UTIL {
            return ev(
                GameVerdict::Gpu,
                format!(
                    "The graphics card is {} busy while the game's main thread is {} busy.",
                    pct(g.util),
                    pct(main_busy)
                ),
                None,
            );
        }
        // 5. capped
        let win = window_ms(f);
        let cap = detect_cap(f);
        let capped = g.util < CAPPED_GPU_MAX && c.limit_busy < CAPPED_MAIN_MAX;
        if let (true, Some(cap)) = (capped, cap) {
            let head = 1.0 - g.util.max(c.limit_busy);
            let why = if f.sync_interval.is_some_and(|s| s >= 1) {
                format!("V-Sync (about {cap:.0} FPS)")
            } else {
                format!("a {cap:.0} FPS limit")
            };
            return ev(
                GameVerdict::Capped,
                format!(
                    "Steady {:.0} FPS at {why}; your PC has about {} to spare.",
                    f.fps_avg,
                    pct(head.max(0.0))
                ),
                (f.stutters.len() >= 2).then(|| {
                    format!(
                        "Runs at its limit, with occasional stutters ({} in the last few seconds).",
                        f.stutters.len()
                    )
                }),
            );
        }
        let ctx = advice_ctx(inp, GameVerdict::CpuMainThread, f, c);
        let gain = advice::channel_gain(&ctx);
        let ram_note = || ram_secondary(c, gain);
        // 6a. one CPU thread (main / render / RHI) is the limit
        if g.util < CPU_GPU_MAX && c.limit_busy >= CPU_MAIN_MIN {
            let (t, label) = c.limit.expect("limit thread exists when limit_busy > 0");
            let who = thread_phrase(label, t);
            if waiting_on_ram(inp, c, gain) {
                let (lo, hi) = c.range.unwrap_or((0.0, 0.0));
                return ev(
                    GameVerdict::CpuWaitingRam,
                    format!(
                        "The game's {who} is {} busy and about {}-{} of the {} time is spent waiting on RAM speed.",
                        pct(c.limit_busy),
                        pct(lo),
                        pct(hi),
                        c.crit_label()
                    ),
                    None,
                );
            }
            return ev(
                GameVerdict::CpuMainThread,
                format!(
                    "The game's {who} is {} busy while the graphics card is only {} busy.",
                    pct(c.limit_busy),
                    pct(g.util)
                ),
                ram_note(),
            );
        }
        // 6b. all cores
        if let Some(t) = inp.total_cpu_busy.filter(|t| *t >= ALL_CORES_BUSY) {
            return ev(
                GameVerdict::CpuAllCores,
                format!("{} of all CPU capacity is in use.", pct(t)),
                None,
            );
        }
        // 6c. chain: GPU idle part of the time, no single core full
        let total = inp.total_cpu_busy.unwrap_or(0.0);
        let frame = c.frame_ms;
        if g.util < CHAIN_GPU_MAX {
            let fork_ms = c.main_ms + c.worker_ms;
            let fork = c.worker.is_some()
                && fork_ms >= CHAIN_FILL * frame
                && c.worker_ms >= CHAIN_WORKER_MIN * frame;
            let serial_ms = c.main_ms + c.render_ms + c.rhi_ms + c.gpu_ms;
            let largest = c.main_ms.max(c.render_ms).max(c.rhi_ms).max(c.gpu_ms);
            let serial = serial_ms >= CHAIN_FILL * frame && largest < CHAIN_PART_MAX * frame;
            let fallback = total >= CHAIN_CPU_FALLBACK || main_busy >= CHAIN_MAIN_FALLBACK;
            if fork || serial || fallback {
                let speed = match c.capacity {
                    Some(cap) => format!(
                        "it's busy only {} and could draw about {cap:.0} FPS",
                        pct(g.util)
                    ),
                    None => format!("it's busy only {}", pct(g.util)),
                };
                let why = if fork {
                    "No single core looks full because the game's main thread keeps waiting for its physics helpers."
                } else if serial {
                    "No single core looks full because the game's work runs one step after another (main thread, render thread, graphics card)."
                } else {
                    "No single core looks full, but the CPU side of the game cannot hand over frames fast enough."
                };
                return ev(
                    GameVerdict::CpuChain,
                    format!("Your graphics card is waiting on the CPU: {speed}. {why}"),
                    ram_note(),
                );
            }
        }
        // 6d. engine limited
        let role_max = c.limit_busy;
        let chains_short = c.main_ms + c.worker_ms < ENGINE_CHAIN_MAX * frame
            && c.main_ms + c.render_ms + c.rhi_ms + c.gpu_ms < ENGINE_CHAIN_MAX * frame;
        let idle_ok = g.util < CHAIN_GPU_MAX
            && role_max < ENGINE_ROLE_MAX
            && chains_short
            && total < ENGINE_CPU_MAX;
        let steady = g.util < CPU_GPU_MAX && steady_pacing(win);
        let sleeps = g.util < CPU_GPU_MAX
            && c.roles
                .main
                .is_some_and(|t| t.sleep_share >= ENGINE_SLEEP_SHARE);
        if idle_ok || steady || sleeps {
            return ev(
                GameVerdict::EngineLimited,
                "Neither your graphics card nor any CPU core is the limit. The game is waiting on itself (its own timing or synchronisation). Check the in-game FPS limit and physics settings; upgrades may not help.".into(),
                None,
            );
        }
        // 7. stutters
        let med = median(win, f.frame_ms_avg);
        if med > 0.0
            && f.frame_ms_p99 > STUTTER_P99_FACTOR * med
            && f.stutters.len() >= STUTTER_MIN_COUNT
        {
            return ev(
                GameVerdict::Stutters,
                format!(
                    "1 in 100 frames took {:.0} ms or longer (typical {:.0} ms), with {} stutters recently.",
                    f.frame_ms_p99,
                    med,
                    f.stutters.len()
                ),
                None,
            );
        }
        // 8.
        ev(
            GameVerdict::NotSure,
            format!(
                "Nothing clearly limits the game: graphics card {} busy, main thread {} busy.",
                pct(g.util),
                pct(main_busy)
            ),
            None,
        )
    }
}

/// CpuWaitingRam gate: critical thread's low share, memory actually loaded, and a real predicted gain.
fn waiting_on_ram(inp: &TickInput, c: &Calc, gain: Option<f64>) -> bool {
    let low_ok = c.range.is_some_and(|r| r.0 >= WAITING_RAM_LOW);
    let bw_ok = match (inp.total_bps, inp.ceiling_bps) {
        (Some(b), Some(ceil)) if ceil > 0.0 => b / ceil >= WAITING_RAM_BW_FRAC,
        _ => false,
    };
    let lat_ok = match (inp.dram_ns, inp.idle_dram_ns) {
        (Some(l), Some(i)) if i > 0.0 => l / i >= WAITING_RAM_LATENCY_RATIO,
        _ => false,
    };
    inp.pmc_confidence_high
        && inp.events_lost == 0
        && low_ok
        && (bw_ok || lat_ok)
        && gain.is_none_or(|g| g >= advice::FPS_RANGE_MIN_GAIN)
}

/// Secondary line when RAM speed matters a little but not enough to be the verdict.
fn ram_secondary(c: &Calc, gain: Option<f64>) -> Option<String> {
    let (lo, hi) = c.range.filter(|r| r.1 >= CONTRIBUTING_RAM_SHARE)?;
    let tail = if gain.is_none_or(|g| g < advice::FPS_RANGE_MIN_GAIN) {
        "; more memory channels would gain little here"
    } else {
        ""
    };
    Some(format!(
        "Waiting on RAM speed costs about {:.0}\u{2013}{:.0}% of the {}'s time{tail}.",
        lo * 100.0,
        hi * 100.0,
        c.crit_label()
    ))
}

fn advice_ctx<'a>(
    inp: &'a TickInput,
    verdict: GameVerdict,
    f: &FrameStats,
    c: &Calc,
) -> advice::AdviceCtx<'a> {
    advice::AdviceCtx {
        verdict,
        ram_share: c.range.map(|r| r.1),
        ram_low: c.range.map(|r| r.0),
        frame_ms: f.frame_ms_avg,
        main_busy: c.crit.map_or(c.main_busy(), |t| t.busy),
        gpu_util: inp.gpu.util,
        fps_avg: f.fps_avg,
        cap_fps: median_cap(f),
        total_bps: inp.total_bps,
        measured_bps: inp.total_bps,
        curve: inp.curve,
        events_lost: inp.events_lost,
        dimms: inp.dimms,
        stutter_app: None,
    }
}

fn make_advice(inp: &TickInput, verdict: GameVerdict, f: &FrameStats, c: &Calc) -> Vec<Advice> {
    advice::advice_for(&advice_ctx(inp, verdict, f, c))
}

fn thread_ghz(t: &ThreadStat) -> Option<f32> {
    (t.busy >= 0.3 && t.counts.cycles as f64 >= MIN_CYCLES_PER_SEC)
        .then(|| (t.counts.cycles as f64 / f64::from(t.busy) / 1e9) as f32)
}

pub(crate) fn warnings(inp: &TickInput) -> Vec<String> {
    let mut w = Vec::new();
    if inp.hags {
        w.push(
            "Hardware GPU scheduling (HAGS) is on: the graphics card busy figure is less accurate."
                .to_string(),
        );
    }
    let main_busy = main_thread(inp.threads).map_or(0.0, |t| t.busy);
    let loaded = inp.total_cpu_busy.unwrap_or(0.0) >= THROTTLE_LOAD || main_busy >= THROTTLE_LOAD;
    let perf_low =
        inp.pressure.cpu_perf_pct > 0.0 && inp.pressure.cpu_perf_pct < THROTTLE_PERF_PCT && loaded;
    let others_ghz = inp
        .threads
        .iter()
        .filter(|t| !t.is_presenter)
        .filter_map(thread_ghz)
        .fold(0.0f32, f32::max);
    let presenter_low = inp
        .pressure
        .presenter_ghz
        .is_some_and(|p| others_ghz > 0.0 && p < others_ghz * PRESENTER_GHZ_LOW_FACTOR);
    if perf_low || presenter_low {
        w.push("The CPU may be throttling (heat or power limits): its clock speed is lower than expected under load.".to_string());
    }
    if !inp.threads.iter().any(|t| t.counts.cycles > 0) {
        w.push("RAM-speed analysis unavailable (run as admin).".to_string());
    }
    if inp.events_lost > 0 {
        w.push(format!(
            "{} measurement events were lost; RAM speed figures may be less accurate.",
            inp.events_lost
        ));
    }
    w
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use model::PmcCounts;

    pub(crate) fn frames(fps: f32) -> FrameStats {
        let ms = 1000.0 / fps;
        FrameStats {
            pid: 1,
            fps_avg: fps,
            frame_ms_avg: ms,
            frame_ms_p99: ms * 1.1,
            low1_fps: fps / 1.1,
            sync_interval: Some(0),
            presenter_tid: Some(10),
            recent_ms: vec![ms; 300],
            ..Default::default()
        }
    }

    pub(crate) fn thread(busy: f32, counts: PmcCounts) -> ThreadStat {
        ThreadStat {
            tid: 10,
            name: None,
            busy,
            counts,
            is_presenter: true,
            sleep_share: 0.0,
        }
    }

    /// A tick input bundle owning its data.
    #[derive(Clone)]
    pub(crate) struct Fix {
        pub f: Option<FrameStats>,
        pub gpu: GpuStats,
        pub threads: Vec<ThreadStat>,
        pub pressure: Pressure,
        pub cpu: Option<f32>,
        pub high: bool,
        pub lost: u64,
        pub dram_ns: Option<f64>,
        pub idle_ns: Option<f64>,
        pub bps: Option<f64>,
        pub target_bps: Option<f64>,
        pub ceiling: Option<f64>,
        pub dimms: Vec<DimmInfo>,
        pub hags: bool,
        pub now: f64,
    }

    impl Fix {
        pub fn new() -> Self {
            Fix {
                f: Some(frames(53.0)),
                gpu: GpuStats {
                    util: 0.5,
                    ..Default::default()
                },
                threads: vec![thread(0.5, PmcCounts::default())],
                pressure: Pressure {
                    cpu_perf_pct: 100.0,
                    ..Default::default()
                },
                cpu: Some(0.3),
                high: true,
                lost: 0,
                dram_ns: Some(100.0),
                idle_ns: None,
                bps: Some(20e9),
                target_bps: None,
                ceiling: Some(40e9),
                dimms: vec![],
                hags: false,
                now: 0.0,
            }
        }
        pub fn input(&self) -> TickInput<'_> {
            TickInput {
                exe: "game.exe",
                pid: 1,
                now_secs: self.now,
                frames: self.f.as_ref(),
                gpu: self.gpu,
                threads: &self.threads,
                pressure: self.pressure,
                total_cpu_busy: self.cpu,
                pmc_confidence_high: self.high,
                events_lost: self.lost,
                dram_ns: self.dram_ns,
                idle_dram_ns: self.idle_ns,
                curve: None,
                ceiling_bps: self.ceiling,
                total_bps: self.bps,
                target_bps: self.target_bps,
                hags: self.hags,
                dimms: &self.dimms,
                other_procs: &[],
            }
        }
        /// Fresh analyzer, one tick: (analysis, raw verdict).
        pub fn one(&self) -> (GameAnalysis, GameVerdict) {
            let mut a = Analyzer::new();
            let r = a.tick(&self.input());
            (r, a.last_raw())
        }
    }

    fn raw(f: &Fix) -> GameVerdict {
        f.one().1
    }

    fn waiting_counts() -> PmcCounts {
        PmcCounts {
            llc_misses: 20_000_000,
            llc_references: 30_000_000,
            instructions: 1_500_000_000,
            cycles: 3_000_000_000,
        }
    }

    #[test]
    fn rule1_no_frames() {
        let mut f = Fix::new();
        f.f = None;
        assert_eq!(raw(&f), GameVerdict::NotSure);
        assert!(f.one().0.reason.contains("not drawing frames"));
        f.f = Some(frames(0.0001).tap(|x| x.fps_avg = 0.0));
        assert_eq!(raw(&f), GameVerdict::NotSure);
    }

    trait Tap: Sized {
        fn tap(mut self, f: impl FnOnce(&mut Self)) -> Self {
            f(&mut self);
            self
        }
    }
    impl Tap for FrameStats {}

    #[test]
    fn rule2_ram_space() {
        let mut f = Fix::new();
        f.gpu.util = 0.99;
        f.pressure.target_hard_faults_per_sec = 500.0;
        let mut a = Analyzer::new();
        // Needs to be sustained: first ticks are not enough.
        a.tick(&f.input());
        assert_ne!(a.last_raw(), GameVerdict::RamSpace);
        a.tick(&f.input());
        a.tick(&f.input());
        assert_eq!(a.last_raw(), GameVerdict::RamSpace);
        // Pages input + low available RAM.
        let mut f = Fix::new();
        f.dimms = vec![advice::tests::dimm("A1", 'A', 1, true)]; // 32 GB
        f.pressure.pages_input_per_sec = 900.0;
        f.pressure.available_bytes = 1 << 30;
        assert_eq!(raw(&f), GameVerdict::RamSpace);
        f.pressure.available_bytes = 20 << 30;
        assert_ne!(raw(&f), GameVerdict::RamSpace);
    }

    #[test]
    fn rule3_vram() {
        let mut f = Fix::new();
        f.gpu.adapter_dedicated_total = 8 << 30;
        f.gpu.adapter_dedicated_used = 7_800_000_000;
        let mut a = Analyzer::new();
        f.gpu.proc_shared_bytes = 100 << 20;
        a.tick(&f.input());
        f.gpu.proc_shared_bytes = 400 << 20;
        a.tick(&f.input());
        assert_eq!(a.last_raw(), GameVerdict::Vram);
        // Not growing -> not VRAM.
        let mut a = Analyzer::new();
        a.tick(&f.input());
        a.tick(&f.input());
        assert_ne!(a.last_raw(), GameVerdict::Vram);
    }

    #[test]
    fn rule4_gpu_beats_cpu() {
        let mut f = Fix::new();
        f.gpu.util = 0.95;
        f.threads = vec![thread(0.99, waiting_counts())];
        f.cpu = Some(0.95);
        assert_eq!(raw(&f), GameVerdict::Gpu);
        assert!(f.one().0.secondary.is_none());
    }

    #[test]
    fn rule5_capped() {
        let mut f = Fix::new();
        f.f = Some(frames(60.0));
        f.gpu.util = 0.4;
        f.threads = vec![thread(0.4, PmcCounts::default())];
        assert_eq!(raw(&f), GameVerdict::Capped);
        let r = f.one().0.reason;
        assert!(r.contains("60 FPS limit") && r.contains("60%"), "{r}");
        // V-Sync at a non-standard rate.
        f.f = Some(frames(79.94).tap(|x| x.sync_interval = Some(1)));
        assert_eq!(raw(&f), GameVerdict::Capped);
        // Free-running at a non-cap rate, steady: not capped.
        f.f = Some(frames(100.0));
        assert_ne!(raw(&f), GameVerdict::Capped);
        // Jittery: not capped.
        let mut fr = frames(60.0);
        for (i, m) in fr.recent_ms.iter_mut().enumerate() {
            *m = if i % 2 == 0 { 8.0 } else { 25.3 };
        }
        f.f = Some(fr);
        assert_ne!(raw(&f), GameVerdict::Capped);
        // Main thread busy: not capped.
        f.f = Some(frames(60.0));
        f.threads = vec![thread(0.9, PmcCounts::default())];
        assert_ne!(raw(&f), GameVerdict::Capped);
    }

    #[test]
    fn rule6_all_cores() {
        let mut f = Fix::new();
        f.cpu = Some(0.95);
        f.threads = vec![thread(0.5, PmcCounts::default())];
        assert_eq!(raw(&f), GameVerdict::CpuAllCores);
    }

    #[test]
    fn rule7_main_thread_and_waiting_ram() {
        let mut f = Fix::new();
        f.threads = vec![thread(0.95, PmcCounts::default())];
        assert_eq!(raw(&f), GameVerdict::CpuMainThread);
        assert!(f.one().0.secondary.is_none());
        assert!(
            f.one().0.reason.contains("main thread"),
            "{}",
            f.one().0.reason
        );
        // Counts that qualify (bandwidth at 50% of the ceiling).
        f.threads = vec![thread(0.95, waiting_counts())];
        let a = f.one().0;
        assert_eq!(a.verdict, GameVerdict::CpuWaitingRam);
        let (lo, hi) = a.ram_share_range.unwrap();
        assert!(
            lo >= 0.30 && hi >= lo && Some(hi) == a.main_thread_ram_share,
            "{lo} {hi}"
        );
        assert!(a.reason.contains("waiting on RAM speed"), "{}", a.reason);
        // GPU at 0.85 (>= 0.80): not a CPU verdict.
        f.gpu.util = 0.85;
        assert_ne!(raw(&f), GameVerdict::CpuMainThread);
        assert_ne!(raw(&f), GameVerdict::CpuWaitingRam);
    }

    #[test]
    fn waiting_ram_gate() {
        let mut f = Fix::new();
        f.threads = vec![thread(0.95, waiting_counts())];
        assert_eq!(raw(&f), GameVerdict::CpuWaitingRam);
        f.high = false;
        assert_eq!(raw(&f), GameVerdict::CpuMainThread);
        assert!(
            f.one()
                .0
                .secondary
                .unwrap()
                .contains("Waiting on RAM speed costs about")
        );
        f.high = true;
        f.lost = 2;
        assert_eq!(raw(&f), GameVerdict::CpuMainThread);
        f.lost = 0;
        // Low share (< 0.30): not waiting; secondary only when high >= 0.15.
        let mut c = waiting_counts();
        c.llc_misses = 6_000_000; // exposure ~0.63: low ~0.105, high ~0.42
        f.threads = vec![thread(0.95, c)];
        let a = f.one().0;
        assert_eq!(a.verdict, GameVerdict::CpuMainThread);
        assert!(a.secondary.is_some());
        c.llc_misses = 500_000; // tiny
        f.threads = vec![thread(0.95, c)];
        let a = f.one().0;
        assert_eq!(a.verdict, GameVerdict::CpuMainThread);
        assert!(a.secondary.is_none());
        // Memory not loaded (low bandwidth, no latency rise): not waiting.
        f.threads = vec![thread(0.95, waiting_counts())];
        f.bps = Some(5e9);
        assert_eq!(raw(&f), GameVerdict::CpuMainThread);
        // ...unless loaded latency is >= 1.3x idle.
        f.idle_ns = Some(70.0);
        assert_eq!(raw(&f), GameVerdict::CpuWaitingRam);
        f.idle_ns = Some(90.0);
        assert_eq!(raw(&f), GameVerdict::CpuMainThread);
        // No dram latency: no share, no RAM verdict.
        f.bps = Some(20e9);
        f.dram_ns = None;
        let a = f.one().0;
        assert_eq!(a.verdict, GameVerdict::CpuMainThread);
        assert!(a.main_thread_ram_share.is_none() && a.ram_share_range.is_none());
    }

    #[test]
    fn waiting_ram_needs_predicted_gain() {
        // 4 of 4 channels filled: filling channels gains nothing, so not CpuWaitingRam.
        let mut f = Fix::new();
        f.threads = vec![thread(0.95, waiting_counts())];
        assert_eq!(raw(&f), GameVerdict::CpuWaitingRam);
        let full: Vec<_> = ["A", "B", "C", "D"]
            .iter()
            .map(|c| advice::tests::dimm("x", c.chars().next().unwrap(), 1, true))
            .collect();
        let curve = vec![model::CurvePoint {
            threads: 1,
            bytes_per_sec: 10e9,
            dram_ns: Some(90.0),
        }];
        let mut inp = f.input();
        inp.dimms = &full;
        inp.curve = Some(&curve);
        let mut a = Analyzer::new();
        let r = a.tick(&inp);
        assert_eq!(r.verdict, GameVerdict::CpuMainThread);
    }

    #[test]
    fn rule8_stutters_and_not_sure() {
        let mut f = Fix::new();
        f.gpu.util = 0.75; // not chain (>= 0.7), not engine-limited
        let mut fr = frames(53.0);
        for (i, m) in fr.recent_ms.iter_mut().enumerate() {
            *m = if i % 2 == 0 { 15.0 } else { 23.0 };
        }
        fr.frame_ms_p99 = 80.0;
        fr.stutters = (0..3)
            .map(|i| model::Stutter {
                at_secs: i as f64,
                frame_ms: 80.0,
                cause: None,
            })
            .collect();
        f.f = Some(fr.clone());
        assert_eq!(raw(&f), GameVerdict::Stutters);
        fr.stutters.truncate(2);
        f.f = Some(fr);
        assert_eq!(raw(&f), GameVerdict::NotSure);
        assert_eq!(f.one().0.confidence, None);
    }

    #[test]
    fn main_thread_selection_and_share_none_without_counts() {
        let mut f = Fix::new();
        let mut busy = thread(0.9, PmcCounts::default());
        busy.is_presenter = false;
        busy.tid = 11;
        f.threads = vec![
            busy,
            ThreadStat {
                tid: 12,
                busy: 0.3,
                is_presenter: true,
                ..Default::default()
            },
        ];
        let a = f.one().0;
        // The busiest non-worker thread is the main thread, not the presenter.
        assert_eq!(a.main_thread_busy, 0.9);
        assert!(a.main_thread_ram_share.is_none());
        assert_eq!(a.threads[0].tid, 12);
        // Only a presenter and workers: presenter.
        f.threads = vec![
            ThreadStat {
                tid: 12,
                busy: 0.3,
                is_presenter: true,
                ..Default::default()
            },
            ThreadStat {
                tid: 13,
                name: Some("Foreground Worker #0".into()),
                busy: 0.9,
                ..Default::default()
            },
        ];
        assert_eq!(f.one().0.main_thread_busy, 0.3);
    }

    /// Counts for a thread with the given busy share, IPC and misses per 1000 instructions at `ghz`.
    fn counts_for(busy: f32, ipc: f64, mpki: f64, ghz: f64) -> PmcCounts {
        let cycles = f64::from(busy) * ghz * 1e9;
        let instr = cycles * ipc;
        PmcCounts {
            cycles: cycles as u64,
            instructions: instr as u64,
            llc_misses: (instr / 1000.0 * mpki) as u64,
            llc_references: 0,
        }
    }

    fn named(tid: u32, name: &str, busy: f32, ipc: f64, mpki: f64, presenter: bool) -> ThreadStat {
        ThreadStat {
            tid,
            name: Some(name.into()),
            busy,
            counts: counts_for(busy, ipc, mpki, 2.9),
            is_presenter: presenter,
            sleep_share: 0.0,
        }
    }

    /// Half Sword (UE5, Xeon E5-2680 v4, 1 of 4 channels, RX 6800), 16 fps.
    fn half_sword() -> Fix {
        let mut f = Fix::new();
        let mut fr = frames(16.0);
        fr.sync_interval = Some(1);
        f.f = Some(fr);
        f.gpu.util = 0.22;
        f.cpu = Some(0.34);
        f.threads = vec![
            named(1, "RenderThread 0", 0.28, 0.45, 10.8, true),
            named(2, "Foreground Worker #1", 0.57, 0.81, 1.2, false),
            named(3, "Foreground Worker #0", 0.54, 0.80, 1.2, false),
            named(4, "GameThread", 0.45, 0.82, 5.1, false),
            named(5, "Background Worker #0", 0.17, 0.8, 1.0, false),
        ];
        f.dram_ns = Some(130.0);
        f.idle_ns = Some(114.0);
        f.bps = Some(2.8e9);
        f.ceiling = Some(16.8e9);
        f.dimms = advice::tests::one_of_four();
        f
    }

    #[test]
    fn half_sword_is_cpu_chain() {
        let f = half_sword();
        let a = f.one().0;
        assert_eq!(a.verdict, GameVerdict::CpuChain, "{}", a.reason);
        assert_eq!(a.main_thread_name.as_deref(), Some("GameThread"));
        assert!((a.main_thread_busy - 0.45).abs() < 1e-6);
        let cap = a.gpu_fps_capacity.unwrap();
        assert!((cap - 72.7).abs() < 1.0, "{cap}");
        assert!(
            a.reason.contains("waiting on the CPU")
                && a.reason.contains("22%")
                && a.reason.contains("73 FPS"),
            "{}",
            a.reason
        );
        assert!(a.reason.contains("physics helpers"), "{}", a.reason);
        assert!(a.advice.iter().any(|x| x.text.contains("faster cores")));
        let labels: Vec<_> = a.chain.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Game thread",
                "Physics/helpers (longest)",
                "Render thread",
                "Graphics card"
            ]
        );
        assert!((a.chain[0].ms - 28.1).abs() < 0.2 && a.chain[1].parallel);
        // RAM latency is a small factor: range given, no WaitingRam, small-gain note.
        let (lo, hi) = a.ram_share_range.unwrap();
        assert!(lo < 0.30 && hi >= 0.15, "{lo} {hi}");
        assert!(
            a.secondary
                .as_deref()
                .is_some_and(|s| s.contains("RAM speed") && s.contains("little")),
            "{:?}",
            a.secondary
        );
        assert!(a.confidence.is_some());
    }

    /// Half Sword at a 60 fps limit: ~10% stutters plus frame pacing jitter (CoV about 0.2).
    fn capped_with_stutters() -> Fix {
        let mut f = half_sword();
        let mut fr = frames(59.0);
        fr.sync_interval = Some(0);
        for (i, m) in fr.recent_ms.iter_mut().enumerate() {
            *m = if i % 10 == 0 {
                92.0 + (i % 7) as f32 * 40.0
            } else {
                16.67 * (1.0 + 0.09 * ((i as f32) * 1.7).sin())
            };
        }
        fr.stutters = (0..3)
            .map(|k| model::Stutter {
                at_secs: k as f64,
                frame_ms: 120.0,
                cause: None,
            })
            .collect();
        f.f = Some(fr);
        f.gpu.util = 0.17;
        f.threads = vec![
            named(1, "RenderThread 0", 0.35, 0.45, 10.8, true),
            named(4, "GameThread", 0.60, 0.82, 5.1, false),
        ];
        f
    }

    #[test]
    fn capped_despite_stutters_and_jitter() {
        let f = capped_with_stutters();
        let win = window_ms(f.f.as_ref().unwrap());
        let n = win.len() as f64;
        let mean = win.iter().map(|&x| f64::from(x)).sum::<f64>() / n;
        let sd = (win.iter().map(|&x| (f64::from(x) - mean).powi(2)).sum::<f64>() / n).sqrt();
        assert!(sd / mean > 0.15, "cov {}", sd / mean);
        let a = f.one().0;
        assert_eq!(a.verdict, GameVerdict::Capped, "{}", a.reason);
        assert!(a.reason.contains("60 FPS limit"), "{}", a.reason);
        assert!(
            a.secondary
                .as_deref()
                .is_some_and(|s| s.contains("occasional stutters (3")),
            "{:?}",
            a.secondary
        );
        // One stutter alone is not worth a note.
        let mut f = f;
        f.f.as_mut().unwrap().stutters.truncate(1);
        assert!(f.one().0.secondary.is_none());
    }

    #[test]
    fn spread_out_frames_are_not_capped() {
        let mut f = capped_with_stutters();
        let fr = f.f.as_mut().unwrap();
        fr.stutters.clear();
        // 35% fast, 30% near 16.7 ms, 35% slow: median is 16.7 but only 30% sit on it.
        let n = fr.recent_ms.len();
        for (i, m) in fr.recent_ms.iter_mut().enumerate() {
            *m = if i * 100 < n * 35 {
                9.0
            } else if i * 100 < n * 65 {
                16.7
            } else {
                28.0
            };
        }
        let a = f.one().0;
        assert_eq!(a.verdict, GameVerdict::CpuChain, "{}", a.reason);
    }

    #[test]
    fn sync_interval_alone_is_not_capped() {
        let mut f = half_sword();
        f.gpu.util = 0.22;
        let mut fr = frames(16.0);
        fr.sync_interval = Some(1);
        f.f = Some(fr);
        assert_ne!(raw(&f), GameVerdict::Capped);
        // Divisors of the refresh rate do count: 60 / 2 = 30, 144 / 3 = 48.
        for fps in [30.0, 48.0] {
            let mut f = Fix::new();
            f.threads = vec![thread(0.4, PmcCounts::default())];
            f.gpu.util = 0.4;
            f.f = Some(frames(fps).tap(|x| x.sync_interval = Some(1)));
            assert_eq!(raw(&f), GameVerdict::Capped, "{fps}");
        }
    }

    #[test]
    fn engine_limited_cases() {
        // Nothing busy, jittery frames at a non-standard rate.
        let mut f = Fix::new();
        let mut fr = frames(53.0);
        for (i, m) in fr.recent_ms.iter_mut().enumerate() {
            *m = if i % 2 == 0 { 12.0 } else { 25.7 };
        }
        f.f = Some(fr);
        f.gpu.util = 0.3;
        f.cpu = Some(0.2);
        f.threads = vec![thread(0.3, PmcCounts::default())];
        let a = f.one().0;
        assert_eq!(a.verdict, GameVerdict::EngineLimited, "{}", a.reason);
        assert!(a.reason.contains("waiting on itself"), "{}", a.reason);
        assert!(a.advice[0].text.contains("in-game FPS limit"));
        // Very steady non-standard rate with a mid-busy main thread.
        let mut f = Fix::new();
        f.gpu.util = 0.3;
        f.cpu = Some(0.3);
        f.threads = vec![thread(0.35, PmcCounts::default()), named_other(11, 0.1)];
        f.f = Some(frames(53.0));
        let (_, v) = f.one();
        assert_eq!(v, GameVerdict::EngineLimited);
        // Main thread mostly sleeping (engine limiter), jittery frames.
        let mut f = Fix::new();
        let mut fr = frames(53.0);
        for (i, m) in fr.recent_ms.iter_mut().enumerate() {
            *m = if i % 2 == 0 { 12.0 } else { 25.7 };
        }
        f.f = Some(fr);
        f.gpu.util = 0.3;
        f.cpu = Some(0.45);
        let mut t = thread(0.5, PmcCounts::default());
        t.sleep_share = 0.5;
        f.threads = vec![t.clone()];
        assert_eq!(raw(&f), GameVerdict::EngineLimited);
        t.sleep_share = 0.1;
        f.threads = vec![t];
        assert_ne!(raw(&f), GameVerdict::EngineLimited);
    }

    fn named_other(tid: u32, busy: f32) -> ThreadStat {
        ThreadStat {
            tid,
            busy,
            ..Default::default()
        }
    }

    #[test]
    fn render_thread_full_is_cpu_main_thread() {
        let mut f = Fix::new();
        f.f = Some(frames(40.0));
        f.gpu.util = 0.4;
        f.cpu = Some(0.4);
        f.threads = vec![
            named(1, "RenderThread 0", 0.9, 1.5, 1.0, true),
            named(2, "GameThread", 0.5, 1.5, 1.0, false),
        ];
        let a = f.one().0;
        assert_eq!(a.verdict, GameVerdict::CpuMainThread);
        assert!(
            a.reason.contains("render thread") && a.reason.contains("RenderThread 0"),
            "{}",
            a.reason
        );
        assert_eq!(a.main_thread_name.as_deref(), Some("GameThread"));
    }

    #[test]
    fn unity_names_map_to_roles() {
        let mut f = Fix::new();
        f.f = Some(frames(40.0));
        f.gpu.util = 0.4;
        f.cpu = Some(0.4);
        f.threads = vec![
            ThreadStat {
                tid: 1,
                busy: 0.9,
                ..Default::default()
            },
            ThreadStat {
                tid: 2,
                name: Some("UnityGfxDeviceWorker".into()),
                busy: 0.3,
                is_presenter: true,
                ..Default::default()
            },
            ThreadStat {
                tid: 3,
                name: Some("Job.Worker 0".into()),
                busy: 0.95,
                ..Default::default()
            },
        ];
        let a = f.one().0;
        assert_eq!(a.main_thread_busy, 0.9);
        assert_eq!(a.verdict, GameVerdict::CpuMainThread);
        assert!(a.reason.contains("main thread"), "{}", a.reason);
    }

    #[test]
    fn ram_range_math() {
        // exposure = misses x ns x ghz / cycles = 2e7 x 100 x 3.158 / 3e9 = 2.105.
        let t = thread(0.95, waiting_counts());
        let (lo, hi) = thread_ram_range(&t, Some(100.0)).unwrap();
        assert!((lo - 0.35).abs() < 0.01, "{lo}");
        // IPC 0.5: 1 - 0.25 = 0.75 < 2.105 / 1.5.
        assert!((hi - 0.75).abs() < 1e-3, "{hi}");
        // Small exposure: high = exposure / 1.5, low = exposure / 6.
        let mut c = waiting_counts();
        c.llc_misses = 2_000_000; // exposure ~0.21
        let (lo, hi) = thread_ram_range(&thread(0.95, c), Some(100.0)).unwrap();
        assert!(
            (hi - 0.1403).abs() < 0.005 && (lo - 0.0351).abs() < 0.002,
            "{lo} {hi}"
        );
        assert!(lo <= hi);
        // No counts / no latency.
        assert!(thread_ram_range(&thread(0.9, PmcCounts::default()), Some(100.0)).is_none());
        assert!(thread_ram_range(&t, None).is_none());
        // Very high IPC: nothing left to stall.
        let hi_ipc = PmcCounts {
            instructions: 9_000_000_000,
            ..waiting_counts()
        };
        assert_eq!(
            thread_ram_range(&thread(0.95, hi_ipc), Some(100.0)).unwrap(),
            (0.0, 0.0)
        );
    }

    #[test]
    fn smoothing_majority() {
        let mut f = Fix::new();
        let mut a = Analyzer::new();
        f.gpu.util = 0.95; // Gpu
        for i in 0..10 {
            f.now = f64::from(i);
            assert_eq!(a.tick(&f.input()).verdict, GameVerdict::Gpu);
        }
        // Switch raw to CpuMainThread; majority flips on the 6th CPU tick (6:4).
        f.gpu.util = 0.5;
        f.threads = vec![thread(0.95, PmcCounts::default())];
        let mut flipped_at = None;
        for i in 10..30 {
            f.now = f64::from(i);
            if a.tick(&f.input()).verdict == GameVerdict::CpuMainThread && flipped_at.is_none() {
                flipped_at = Some(i);
            }
        }
        assert_eq!(flipped_at, Some(15));
    }

    #[test]
    fn min_hold_blocks_early_flip() {
        let mut f = Fix::new();
        let mut a = Analyzer::new();
        f.gpu.util = 0.95;
        f.now = 0.0;
        assert_eq!(a.tick(&f.input()).verdict, GameVerdict::Gpu);
        f.gpu.util = 0.5;
        f.threads = vec![thread(0.95, PmcCounts::default())];
        // Majority flips to CPU from the 2nd tick (tie goes to the newest), but the hold keeps Gpu until 3 s.
        for t in [1.0, 2.0, 2.5] {
            f.now = t;
            assert_eq!(a.tick(&f.input()).verdict, GameVerdict::Gpu, "t={t}");
        }
        f.now = 3.0;
        assert_eq!(a.tick(&f.input()).verdict, GameVerdict::CpuMainThread);
    }

    #[test]
    fn confidence_levels() {
        let mut f = Fix::new();
        let mut a = Analyzer::new();
        f.gpu.util = 0.95;
        assert_eq!(a.tick(&f.input()).confidence, Some(Confidence::Low)); // too few ticks
        for i in 1..10 {
            f.now = f64::from(i);
            a.tick(&f.input());
        }
        assert_eq!(a.tick(&f.input()).confidence, Some(Confidence::High));
        // 6 Gpu / 4 CPU in the window -> Medium (shown stays Gpu, 60% agree).
        for i in 0..4 {
            f.now = 10.0 + f64::from(i) * 0.1;
            f.gpu.util = 0.5;
            f.threads = vec![thread(0.95, PmcCounts::default())];
            a.tick(&f.input());
        }
        let r = a.tick(&f.input());
        assert_eq!(r.verdict, GameVerdict::Gpu);
        assert_eq!(r.confidence, Some(Confidence::Medium));
        // Evenly mixed three ways -> Low.
        let mut a = Analyzer::new();
        let mut last = None;
        for i in 0..12 {
            f.now = f64::from(i) * 0.1;
            f.f = Some(frames(53.0));
            match i % 3 {
                0 => {
                    f.gpu.util = 0.95;
                    f.threads = vec![thread(0.5, PmcCounts::default())];
                }
                1 => {
                    f.gpu.util = 0.5;
                    f.threads = vec![thread(0.95, PmcCounts::default())];
                }
                _ => f.f = None,
            }
            last = a.tick(&f.input()).confidence;
        }
        assert_eq!(last, Some(Confidence::Low));
    }

    #[test]
    fn reset_clears_state() {
        let mut f = Fix::new();
        let mut a = Analyzer::new();
        f.gpu.util = 0.95;
        for i in 0..5 {
            f.now = f64::from(i);
            a.tick(&f.input());
        }
        a.reset();
        f.gpu.util = 0.5;
        f.threads = vec![thread(0.95, PmcCounts::default())];
        f.now = 0.0;
        assert_eq!(a.tick(&f.input()).verdict, GameVerdict::CpuMainThread);
    }

    #[test]
    fn warnings_cases() {
        let mut f = Fix::new();
        f.hags = true;
        f.lost = 4;
        f.pressure.cpu_perf_pct = 70.0;
        f.threads = vec![thread(0.9, PmcCounts::default())];
        let w = f.one().0.warnings;
        assert!(w.iter().any(|x| x.contains("HAGS")), "{w:?}");
        assert!(w.iter().any(|x| x.contains("throttling")), "{w:?}");
        assert!(
            w.iter()
                .any(|x| x == "RAM-speed analysis unavailable (run as admin)."),
            "{w:?}"
        );
        assert!(
            w.iter()
                .any(|x| x.contains("4 measurement events were lost")),
            "{w:?}"
        );
        // No load: no throttling warning; counts present: no PMC warning.
        let mut f = Fix::new();
        f.pressure.cpu_perf_pct = 70.0;
        f.cpu = Some(0.1);
        f.threads = vec![thread(0.1, waiting_counts())];
        let w = f.one().0.warnings;
        assert!(w.is_empty(), "{w:?}");
        // Presenter clock far below another busy thread.
        f.pressure.cpu_perf_pct = 100.0;
        f.pressure.presenter_ghz = Some(1.5);
        f.threads.push(ThreadStat {
            tid: 5,
            busy: 0.8,
            counts: waiting_counts(),
            ..Default::default()
        });
        assert!(f.one().0.warnings.iter().any(|x| x.contains("throttling")));
    }

    #[test]
    fn verdict_names_roundtrip_and_text() {
        use GameVerdict::*;
        for v in ALL_VERDICTS {
            assert_eq!(verdict_from_name(verdict_name(v)), Some(v));
            let (t, s) = verdict_text(v);
            assert!(!t.is_empty() && !s.is_empty());
        }
        assert!(verdict_text(CpuWaitingRam).1.contains("RAM speed"));
        assert_eq!(ALL_VERDICTS.len(), 11);
        assert!(verdict_text(CpuChain).1.contains("waiting on the CPU"));
        assert!(verdict_text(RamSpace).1.contains("RAM space"));
    }
}
