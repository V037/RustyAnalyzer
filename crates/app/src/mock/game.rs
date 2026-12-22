//! Mock game-mode data: candidates, a cycling bottleneck scenario (F11), live analysis, and a
//! plausible `SessionReport` when a recording stops. Hand-built, no `analysis` crate involved.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use model::*;

/// Bumped by the UI (F11); the mock source polls it every tick.
pub static SCENARIO_BUMP: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scenario {
    Capped,
    Gpu,
    CpuMainThread,
    CpuWaitingRam,
    RamSpace,
    Stutters,
    HalfSword,
    EngineLimited,
}

const ALL: [Scenario; 8] = [
    Scenario::Capped,
    Scenario::Gpu,
    Scenario::CpuMainThread,
    Scenario::CpuWaitingRam,
    Scenario::RamSpace,
    Scenario::Stutters,
    Scenario::HalfSword,
    Scenario::EngineLimited,
];

/// Per-scenario extras that most scenarios leave at their defaults.
struct Extra {
    exe: &'static str,
    /// (name, busy, presents frames, sleep share); empty = the default thread list.
    threads: &'static [(&'static str, f32, bool, f32)],
    main_name: &'static str,
    ram_range: Option<(f32, f32)>,
    /// (label, ms, parallel); empty = no chain bar.
    chain: &'static [(&'static str, f32, bool)],
}

fn extra(s: Scenario) -> Extra {
    let base = Extra { exe: "RobloxPlayerBeta.exe", threads: &[], main_name: "GameThread", ram_range: None, chain: &[] };
    match s {
        Scenario::CpuMainThread => Extra { ram_range: Some((0.10, 0.30)), ..base },
        Scenario::CpuWaitingRam => Extra { ram_range: Some((0.40, 0.58)), ..base },
        Scenario::HalfSword => Extra {
            exe: "HalfSwordUE5-Win64-Shipping.exe",
            threads: &[
                ("RenderThread 0", 0.28, true, 0.55),
                ("Foreground Worker #1", 0.57, false, 0.30),
                ("Foreground Worker #0", 0.54, false, 0.32),
                ("GameThread", 0.45, false, 0.40),
                ("Background Workers", 0.17, false, 0.70),
            ],
            ram_range: Some((0.05, 0.25)),
            chain: &[("Game thread", 28.0, false), ("Physics/helpers (longest)", 35.0, true), ("Render thread", 17.0, false), ("Graphics card", 14.0, false)],
            ..base
        },
        Scenario::EngineLimited => Extra {
            ram_range: Some((0.02, 0.10)),
            chain: &[("Game thread", 9.0, false), ("Render thread", 7.0, false), ("Graphics card", 8.0, false)],
            ..base
        },
        _ => base,
    }
}

struct Params {
    fps: f32,
    gpu: f32,
    main: f32,
    ram_share: f32,
    faults: f64,
    verdict: GameVerdict,
    confidence: Confidence,
    reason: &'static str,
    secondary: Option<&'static str>,
    spiky: bool,
    sigma: f32,
    warnings: &'static [&'static str],
    advice: &'static [(&'static str, Option<(f32, f32)>)],
}

fn params(s: Scenario) -> Params {
    match s {
        Scenario::Capped => Params {
            fps: 60.0,
            gpu: 0.42,
            main: 0.38,
            ram_share: 0.10,
            faults: 2.0,
            verdict: GameVerdict::Capped,
            confidence: Confidence::High,
            reason: "Steady 60 fps while the graphics card is 42% busy and the main thread 38% busy: the game is held at its frame limit.",
            secondary: None,
            spiky: false,
            sigma: 0.02,
            warnings: &[],
            advice: &[("Raise the game's FPS cap or the graphics quality: your PC has about 58% to spare.", None)],
        },
        Scenario::Gpu => Params {
            fps: 47.0,
            gpu: 0.97,
            main: 0.55,
            ram_share: 0.12,
            faults: 3.0,
            verdict: GameVerdict::Gpu,
            confidence: Confidence::High,
            reason: "The graphics card is 97% busy while the main thread is only 55% busy.",
            secondary: None,
            spiky: false,
            sigma: 0.06,
            warnings: &["Windows hardware GPU scheduling is on: graphics card load is approximate"],
            advice: &[("Lower the resolution, render scale or shadow quality. Faster RAM or more RAM channels will not help here.", None)],
        },
        Scenario::CpuMainThread => Params {
            fps: 52.0,
            gpu: 0.61,
            main: 0.93,
            ram_share: 0.22,
            faults: 4.0,
            verdict: GameVerdict::CpuMainThread,
            confidence: Confidence::Medium,
            reason: "The main thread is 93% busy while the graphics card is only 61% busy.",
            secondary: Some("RAM speed is a contributing factor (about 22%)."),
            spiky: false,
            sigma: 0.08,
            warnings: &[],
            advice: &[
                ("Lower view distance and object-heavy settings; a CPU with faster cores helps most.", None),
                ("A graphics card upgrade would not help.", None),
            ],
        },
        Scenario::CpuWaitingRam => Params {
            fps: 44.0,
            gpu: 0.55,
            main: 0.95,
            ram_share: 0.48,
            faults: 4.0,
            verdict: GameVerdict::CpuWaitingRam,
            confidence: Confidence::High,
            reason: "The main thread is 95% busy and up to 48% of that time is spent waiting on RAM speed.",
            secondary: Some("The graphics card is only 55% busy."),
            spiky: false,
            sigma: 0.09,
            warnings: &[],
            advice: &[
                ("You use 1 of 4 memory channels. Filling the empty slots with matching sticks gives the biggest gain.", Some((50.0, 58.0))),
                ("Close apps that move a lot of data in the background.", None),
            ],
        },
        Scenario::RamSpace => Params {
            fps: 31.0,
            gpu: 0.50,
            main: 0.60,
            ram_share: 0.15,
            faults: 480.0,
            verdict: GameVerdict::RamSpace,
            confidence: Confidence::Medium,
            reason: "Windows is swapping to disk: 480 hard faults per second while only 4% of RAM space is free.",
            secondary: None,
            spiky: true,
            sigma: 0.15,
            warnings: &[],
            advice: &[("Close other apps (browser tabs first) or add RAM capacity.", None)],
        },
        Scenario::Stutters => Params {
            fps: 58.0,
            gpu: 0.60,
            main: 0.70,
            ram_share: 0.18,
            faults: 12.0,
            verdict: GameVerdict::Stutters,
            confidence: Confidence::Low,
            reason: "Smooth most of the time, but 1 in 100 frames takes more than 3 times as long as usual.",
            secondary: Some("Most spikes line up with disk reads."),
            spiky: true,
            sigma: 0.05,
            warnings: &["CPU clock dipped to 78% of base speed (power or heat limit)"],
            advice: &[("Install the game on an SSD and close apps that wake up in the background (Chrome, updaters).", None)],
        },
        Scenario::HalfSword => Params {
            fps: 16.0,
            gpu: 0.22,
            main: 0.45,
            ram_share: 0.15,
            faults: 3.0,
            verdict: GameVerdict::CpuChain,
            confidence: Confidence::Medium,
            reason: "16 fps with the graphics card only 22% busy and no single CPU thread full: the game thread, physics helpers and render thread run one after another (about 80 ms of work per frame).",
            secondary: Some("Waiting for RAM speed plays a part (about 5 to 25% of the game thread's time)."),
            spiky: false,
            sigma: 0.08,
            warnings: &[],
            advice: &[("Lower physics-heavy settings (object and debris counts); a faster CPU or faster RAM would help most.", Some((20.0, 26.0)))],
        },
        Scenario::EngineLimited => Params {
            fps: 40.0,
            gpu: 0.35,
            main: 0.30,
            ram_share: 0.06,
            faults: 2.0,
            verdict: GameVerdict::EngineLimited,
            confidence: Confidence::Low,
            reason: "40 fps with the graphics card 35% busy and every CPU thread mostly idle: the game spends the rest of each frame waiting on itself.",
            secondary: None,
            spiky: false,
            sigma: 0.06,
            warnings: &[],
            advice: &[("Try the game's own frame limiter or V-Sync settings; hardware is not the limit here.", None)],
        },
    }
}

fn advice_of(p: &Params) -> Vec<Advice> {
    p.advice.iter().map(|(t, r)| Advice { text: (*t).into(), fps_range: *r }).collect()
}

fn verdict_title(v: GameVerdict) -> &'static str {
    match v {
        GameVerdict::Capped => "ran at its frame limit",
        GameVerdict::Gpu => "was limited by your graphics card",
        GameVerdict::CpuMainThread => "was limited by its main CPU thread",
        GameVerdict::CpuWaitingRam => "was held back by the CPU waiting on RAM speed",
        GameVerdict::CpuAllCores => "had every CPU core busy",
        GameVerdict::CpuChain => "had its graphics card waiting on the CPU",
        GameVerdict::EngineLimited => "was waiting on itself",
        GameVerdict::RamSpace => "ran short of RAM space",
        GameVerdict::Vram => "ran short of graphics memory",
        GameVerdict::Stutters => "was mostly smooth with stutters",
        GameVerdict::NotSure => "could not be classified",
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }
    fn noise(&mut self) -> f32 {
        self.next() + self.next() + self.next() - 1.5
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.next()
    }
}

struct Rec {
    exe: String,
    started_unix: u64,
    t0: f64,
    last_point: f64,
    /// Newest stutter time (snapshot clock) already copied into `stutters`.
    seen_abs: f64,
    points: Vec<TimelinePoint>,
    stutters: Vec<Stutter>,
    ram_sum: f32,
    range_sum: (f32, f32),
    range_n: u32,
    fps_sum: f32,
    n: u32,
}

pub struct MockGame {
    scen: usize,
    seen_bump: u32,
    t: f64,
    frames: VecDeque<f32>,
    spikes: VecDeque<Stutter>,
    spike_cd: f64,
    rng: Rng,
    target: TargetSel,
    rec: Option<Rec>,
    last_report: Option<SessionReport>,
}

const CAUSES: [&str; 4] = ["disk read burst", "hard-fault burst", "another app's CPU spike (chrome.exe)", "loading a new area"];

impl MockGame {
    pub fn new() -> Self {
        Self {
            scen: 0,
            seen_bump: SCENARIO_BUMP.load(Ordering::Relaxed),
            t: 0.0,
            frames: VecDeque::new(),
            spikes: VecDeque::new(),
            spike_cd: 3.0,
            rng: Rng(0xC0FF_EE12_3456_789B),
            target: TargetSel::Auto,
            rec: None,
            last_report: None,
        }
    }

    pub fn scenario(&self) -> Scenario {
        ALL[self.scen]
    }

    pub fn set_target(&mut self, t: TargetSel) {
        self.target = t;
    }

    pub fn is_recording(&self) -> bool {
        self.rec.is_some()
    }

    pub fn start(&mut self) {
        if self.rec.is_some() {
            return;
        }
        let Some(exe) = self.resolve().filter(|(_, fps)| fps.is_some()).map(|(e, _)| e) else {
            log::info!("mock: StartRecording ignored (nothing drawing frames)");
            return;
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        log::info!("mock: recording {exe}");
        self.rec = Some(Rec { exe, started_unix: now, t0: self.t, last_point: self.t, seen_abs: self.t, points: Vec::new(), stutters: Vec::new(), ram_sum: 0.0, range_sum: (0.0, 0.0), range_n: 0, fps_sum: 0.0, n: 0 });
    }

    pub fn stop(&mut self) {
        if let Some(r) = self.rec.take() {
            log::info!("mock: report built ({} points)", r.points.len());
            self.last_report = Some(self.build_report(r));
        }
    }

    /// (exe, fps if presenting) of the resolved target.
    fn resolve(&self) -> Option<(String, Option<f32>)> {
        let cands = self.candidates();
        let c = match &self.target {
            TargetSel::Auto => cands.iter().find(|c| c.is_foreground && c.fps.is_some()),
            TargetSel::Exe(e) => cands.iter().find(|c| c.exe.eq_ignore_ascii_case(e)),
        }?;
        Some((c.exe.clone(), c.fps))
    }

    fn candidates(&self) -> Vec<Candidate> {
        let p = params(self.scenario());
        vec![
            Candidate { pid: 4120, exe: extra(self.scenario()).exe.into(), title: "Game window".into(), fps: Some(p.fps), is_foreground: true },
            Candidate { pid: 7340, exe: "Discord.exe".into(), title: "Discord".into(), fps: None, is_foreground: false },
            Candidate { pid: 9812, exe: "chrome.exe".into(), title: "YouTube - Google Chrome".into(), fps: Some(30.0), is_foreground: false },
        ]
    }

    /// Advance by `dt` seconds and produce the game part of the snapshot.
    pub fn tick(&mut self, dt: f64, frames_error: Option<String>) -> GameSnapshot {
        let bump = SCENARIO_BUMP.load(Ordering::Relaxed);
        if bump != self.seen_bump {
            self.seen_bump = bump;
            self.scen = (self.scen + 1) % ALL.len();
            log::info!("mock: game scenario -> {:?}", self.scenario());
        }
        self.t += dt;
        let p = params(self.scenario());
        let resolved = self.resolve().filter(|(_, fps)| fps.is_some() && frames_error.is_none());
        let analysis = resolved.map(|(exe, _)| self.analysis(&exe, &p, dt));
        if analysis.is_none() {
            self.frames.clear();
            self.spikes.clear();
        }

        if let (Some(rec), Some(a)) = (self.rec.as_mut(), analysis.as_ref()) {
            rec.ram_sum += a.main_thread_ram_share.unwrap_or(0.0);
            if let Some((lo, hi)) = a.ram_share_range {
                rec.range_sum = (rec.range_sum.0 + lo, rec.range_sum.1 + hi);
                rec.range_n += 1;
            }
            rec.fps_sum += a.frames.fps_avg;
            rec.n += 1;
            let rel = self.t - rec.t0;
            for s in a.frames.stutters.iter().filter(|s| s.at_secs > rec.seen_abs) {
                rec.stutters.push(Stutter { at_secs: s.at_secs - rec.t0, frame_ms: s.frame_ms, cause: s.cause.clone() });
            }
            if let Some(m) = a.frames.stutters.iter().map(|s| s.at_secs).reduce(f64::max) {
                rec.seen_abs = rec.seen_abs.max(m);
            }
            if self.t - rec.last_point >= 1.0 {
                rec.last_point = self.t;
                rec.points.push(TimelinePoint { at_secs: rel, verdict: a.verdict, fps: a.frames.fps_avg, gpu_util: a.gpu.util, main_thread_busy: a.main_thread_busy });
            }
        }
        let recording = match &self.rec {
            Some(r) => RecordingState::Recording { exe: r.exe.clone(), elapsed_secs: self.t - r.t0 },
            None => RecordingState::Idle,
        };
        GameSnapshot { target: self.target.clone(), candidates: self.candidates(), analysis, recording, last_report: self.last_report.clone(), frames_error }
    }

    fn analysis(&mut self, exe: &str, p: &Params, dt: f64) -> GameAnalysis {
        // Frame times for this tick.
        let fps = if exe.eq_ignore_ascii_case("chrome.exe") { 30.0 } else { p.fps * (1.0 + 0.01 * self.rng.noise()) };
        let base = 1000.0 / fps;
        let n = (dt as f32 * fps).round().max(1.0) as usize;
        self.spike_cd -= dt;
        for _ in 0..n {
            let ms = (base * (1.0 + p.sigma * self.rng.noise())).max(2.0);
            self.frames.push_back(ms);
        }
        if p.spiky && self.spike_cd <= 0.0 {
            self.spike_cd = self.rng.range(2.0, 5.0) as f64;
            let ms = self.rng.range(60.0, 140.0);
            self.frames.push_back(ms);
            let cause = CAUSES[(self.rng.next() * CAUSES.len() as f32) as usize % CAUSES.len()];
            self.spikes.push_back(Stutter { at_secs: self.t, frame_ms: ms, cause: Some(cause.into()) });
        }
        while self.frames.len() > 600 {
            self.frames.pop_front();
        }
        while self.spikes.front().is_some_and(|s| self.t - s.at_secs > 5.0) {
            self.spikes.pop_front();
        }
        let recent: Vec<f32> = self.frames.iter().copied().collect();
        let mut sorted = recent.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let p99 = sorted[((sorted.len() as f32 * 0.99) as usize).min(sorted.len() - 1)];
        let avg_ms = recent.iter().sum::<f32>() / recent.len() as f32;

        let main = (p.main + 0.02 * self.rng.noise()).clamp(0.0, 1.0);
        let gpu = (p.gpu + 0.02 * self.rng.noise()).clamp(0.0, 1.0);
        let ram = (p.ram_share + 0.02 * self.rng.noise()).clamp(0.0, 1.0);
        let mk_counts = |busy: f32, ipc: f64, mpki: f64| {
            let cycles = busy as f64 * 3.0e9;
            let instr = cycles * ipc;
            PmcCounts { cycles: cycles as u64, instructions: instr as u64, llc_misses: (instr * mpki / 1000.0) as u64, llc_references: (instr * mpki / 1000.0 * 2.5) as u64 }
        };
        let main_mpki = 4.0 + 20.0 * ram as f64;
        let ex = extra(self.scenario());
        let threads: Vec<ThreadStat> = if ex.threads.is_empty() {
            vec![
                ThreadStat { tid: 5120, name: Some("GameThread".into()), busy: main, counts: mk_counts(main, 1.6 - ram as f64, main_mpki), is_presenter: true, sleep_share: (1.0 - main) * 0.3 },
                ThreadStat { tid: 5188, name: Some("RenderThread".into()), busy: 0.42, counts: mk_counts(0.42, 1.4, 3.0), is_presenter: false, sleep_share: 0.35 },
                ThreadStat { tid: 5204, name: Some("Worker-1".into()), busy: 0.31, counts: mk_counts(0.31, 1.2, 5.0), is_presenter: false, sleep_share: 0.5 },
                ThreadStat { tid: 5212, name: Some("Worker-2".into()), busy: 0.24, counts: mk_counts(0.24, 1.2, 5.5), is_presenter: false, sleep_share: 0.55 },
                ThreadStat { tid: 5340, name: None, busy: 0.08, counts: mk_counts(0.08, 0.9, 2.0), is_presenter: false, sleep_share: 0.1 },
            ]
        } else {
            ex.threads
                .iter()
                .enumerate()
                .map(|(i, &(name, busy, presenter, sleep))| ThreadStat {
                    tid: 6100 + 12 * i as u32,
                    name: Some(name.into()),
                    busy,
                    counts: mk_counts(busy, 1.3, if name == ex.main_name { main_mpki } else { 4.0 }),
                    is_presenter: presenter,
                    sleep_share: sleep,
                })
                .collect()
        };
        let presenter_tid = threads.iter().find(|t| t.is_presenter).map(|t| t.tid);
        GameAnalysis {
            exe: exe.to_string(),
            pid: 4120,
            frames: FrameStats {
                pid: 4120,
                fps_avg: 1000.0 / avg_ms,
                frame_ms_avg: avg_ms,
                frame_ms_p99: p99,
                low1_fps: 1000.0 / p99,
                sync_interval: Some(if p.verdict == GameVerdict::Capped { 1 } else { 0 }),
                present_mode: PresentMode::IndependentFlip,
                presenter_tid,
                recent_ms: recent,
                stutters: self.spikes.iter().cloned().collect(),
            },
            gpu: GpuStats {
                util: gpu,
                adapter_util: (gpu + 0.03).min(1.0),
                proc_dedicated_bytes: 3 << 30,
                proc_shared_bytes: 256 << 20,
                adapter_dedicated_used: 4 << 30,
                adapter_dedicated_total: 8 << 30,
            },
            threads,
            pressure: Pressure {
                target_hard_faults_per_sec: p.faults,
                target_read_bytes_per_sec: 2.0e6,
                pages_input_per_sec: p.faults * 2.0,
                available_bytes: 6 << 30,
                commit_bytes: 20 << 30,
                commit_limit_bytes: 48 << 30,
                cpu_perf_pct: 100.0,
                presenter_ghz: Some(3.1),
            },
            main_thread_busy: main,
            main_thread_ram_share: Some(ram),
            ram_share_range: ex.ram_range,
            main_thread_name: Some(ex.main_name.into()),
            gpu_fps_capacity: (p.gpu >= 0.1).then(|| p.fps / p.gpu),
            chain: ex.chain.iter().map(|&(label, ms, parallel)| ChainPart { label: label.into(), ms, parallel }).collect(),
            verdict: p.verdict,
            confidence: Some(p.confidence),
            reason: p.reason.into(),
            secondary: p.secondary.map(Into::into),
            warnings: p.warnings.iter().map(|s| s.to_string()).collect(),
            advice: advice_of(p),
        }
    }

    fn build_report(&self, r: Rec) -> SessionReport {
        let n = r.points.len().max(1) as f32;
        let mut counts: Vec<(GameVerdict, f32)> = Vec::new();
        for pt in &r.points {
            match counts.iter_mut().find(|(v, _)| *v == pt.verdict) {
                Some(e) => e.1 += 1.0,
                None => counts.push((pt.verdict, 1.0)),
            }
        }
        if counts.is_empty() {
            counts.push((params(self.scenario()).verdict, 1.0));
        }
        let mut shares: Vec<(GameVerdict, f32)> = counts.into_iter().map(|(v, c)| (v, c / n)).collect();
        shares.sort_by(|a, b| b.1.total_cmp(&a.1));
        let not_sure = shares.iter().find(|(v, _)| *v == GameVerdict::NotSure).map_or(0.0, |s| s.1);
        let (main_verdict, share) = if not_sure > 0.6 {
            (GameVerdict::NotSure, not_sure)
        } else {
            shares.iter().find(|(v, _)| *v != GameVerdict::NotSure).copied().unwrap_or((GameVerdict::NotSure, 1.0))
        };
        let confidence = Some(if share >= 0.75 {
            Confidence::High
        } else if share >= 0.5 {
            Confidence::Medium
        } else {
            Confidence::Low
        });
        let main_p = params(ALL.iter().copied().find(|s| params(*s).verdict == main_verdict).unwrap_or(Scenario::Capped));
        let samples = r.n.max(1) as f32;
        let avg_ram = r.ram_sum / samples;
        let avg_range = (r.range_n > 0).then(|| (r.range_sum.0 / r.range_n as f32, r.range_sum.1 / r.range_n as f32));
        let fps_avg = r.fps_sum / samples;
        let p99_ms = if r.stutters.is_empty() {
            1000.0 / fps_avg.max(1.0) * 1.25
        } else {
            r.stutters.iter().map(|s| s.frame_ms).sum::<f32>() / r.stutters.len() as f32 * 0.5
        };
        let low1 = 1000.0 / p99_ms;
        let mut worst = r.stutters.clone();
        worst.sort_by(|a, b| b.frame_ms.total_cmp(&a.frame_ms));
        worst.truncate(10);
        let avg = |f: fn(&TimelinePoint) -> f32| r.points.iter().map(f).sum::<f32>() / n;
        SessionReport {
            exe: r.exe.clone(),
            started_unix: r.started_unix,
            duration_secs: (self.t - r.t0).max(1.0),
            fps_avg,
            low1_fps: low1.min(fps_avg),
            verdict_shares: shares,
            main_verdict,
            confidence,
            summary: format!("Over this session the game {}.", verdict_title(main_verdict)),
            secondary: matches!(main_verdict, GameVerdict::CpuMainThread | GameVerdict::CpuWaitingRam).then(|| match avg_range {
                Some((lo, hi)) => format!("Waiting on RAM speed costs about {:.0}\u{2013}{:.0}% of the busiest thread's time.", lo * 100.0, hi * 100.0),
                None => format!("RAM speed is a contributing factor (about {:.0}%).", avg_ram * 100.0),
            }),
            avg_gpu_util: avg(|p| p.gpu_util),
            avg_main_thread_busy: avg(|p| p.main_thread_busy),
            avg_main_thread_ram_share: Some(avg_ram),
            avg_ram_share_range: avg_range,
            timeline: r.points,
            worst_stutters: worst,
            background: vec![
                ("MsMpEng.exe".into(), "up to 12% CPU (Windows Defender scan)".into()),
                ("chrome.exe".into(), "8% CPU, about 1.1 GB/s of RAM traffic".into()),
                ("Discord.exe".into(), "3% CPU".into()),
            ],
            warnings: main_p.warnings.iter().map(|s| s.to_string()).collect(),
            advice: advice_of(&main_p),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_produces_report() {
        let mut g = MockGame::new();
        g.start();
        assert!(g.is_recording());
        for _ in 0..40 {
            g.tick(0.5, None);
        }
        let snap = g.tick(0.5, None);
        assert!(matches!(snap.recording, RecordingState::Recording { .. }));
        g.stop();
        let snap = g.tick(0.5, None);
        let r = snap.last_report.expect("report");
        assert_eq!(r.exe, "RobloxPlayerBeta.exe");
        assert!(r.timeline.len() >= 15);
        assert_eq!(r.main_verdict, GameVerdict::Capped);
        let total: f32 = r.verdict_shares.iter().map(|s| s.1).sum();
        assert!((total - 1.0).abs() < 1e-3);
    }

    #[test]
    fn discord_target_has_no_analysis() {
        let mut g = MockGame::new();
        g.set_target(TargetSel::Exe("discord.exe".into()));
        assert!(g.tick(0.5, None).analysis.is_none());
        g.start();
        assert!(!g.is_recording());
    }

    #[test]
    fn scenarios_cycle() {
        let mut g = MockGame::new();
        for (i, want) in ALL.into_iter().enumerate() {
            g.scen = i;
            let a = g.tick(0.5, None).analysis.unwrap();
            assert_eq!(g.scenario(), want);
            assert_eq!(a.verdict, params(want).verdict);
            assert!(!a.reason.is_empty());
        }
    }
}
