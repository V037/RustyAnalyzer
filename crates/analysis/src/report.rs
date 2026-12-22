//! Session recorder and report builder, and before/after comparison.

use crate::{TickInput, advice, confidence_from_share, nearest_cap, pct, verdict_text};
use model::{
    Confidence, CurvePoint, DimmInfo, GameAnalysis, GameVerdict, SessionReport, Stutter,
    TimelinePoint,
};
use std::collections::{HashMap, HashSet};

/// Session NotSure share above which the session verdict is NotSure.
pub const NOT_SURE_SESSION_SHARE: f32 = 0.60;
/// CPU-limited share of the session needed before CpuWaitingRam can be the session verdict.
pub const CPU_LIMITED_SESSION_SHARE: f32 = 0.40;
/// Of the CPU-limited ticks, share that must be CpuWaitingRam for the session verdict.
pub const WAITING_OF_CPU_SHARE: f32 = 0.50;
pub const MAX_STUTTERS: usize = 10;
pub const MAX_BACKGROUND: usize = 3;
/// Stutter cause thresholds.
pub const DISK_BURST_BPS: f64 = 20e6;
/// Target DRAM traffic this many times its session median counts as a spike.
pub const MEM_SPIKE_FACTOR: f64 = 2.0;
pub const HARD_FAULT_BURST: f64 = 100.0;
pub const OTHER_CPU_SPIKE: f32 = 0.25;
pub const OTHER_CPU_SPIKE_FACTOR: f32 = 2.0;
/// Others below this CPU fraction are not tracked per tick (keeps memory small).
const OTHER_TRACK_MIN_CPU: f32 = 0.02;

struct Tick {
    at_abs: f64,
    raw: GameVerdict,
    verdict: GameVerdict,
    fps: f32,
    low1: f32,
    frame_ms: f32,
    gpu: f32,
    main: f32,
    ram_share: Option<f32>,
    ram_range: Option<(f32, f32)>,
    faults: f64,
    read_bps: f64,
    total_bps: Option<f64>,
    target_bps: Option<f64>,
    others: Vec<(String, f32)>,
}

#[derive(Default)]
struct Bg {
    cpu: f64,
    bps: f64,
    gpu: f64,
}

pub struct Recorder {
    exe: String,
    started_unix: u64,
    ticks: Vec<Tick>,
    stutters: Vec<(f64, f32)>,
    seen: HashSet<(u64, u32)>,
    warnings: Vec<String>,
    bg: HashMap<String, Bg>,
    curve: Vec<CurvePoint>,
    dimms: Vec<DimmInfo>,
    measured_bps: Option<f64>,
    events_lost: u64,
}

fn avg(it: impl Iterator<Item = f32>) -> f32 {
    let (s, n) = it.fold((0.0f64, 0usize), |(s, n), x| (s + f64::from(x), n + 1));
    if n == 0 { 0.0 } else { (s / n as f64) as f32 }
}

impl Recorder {
    pub fn start(exe: &str, started_unix: u64) -> Self {
        Recorder {
            exe: exe.to_string(),
            started_unix,
            ticks: Vec::new(),
            stutters: Vec::new(),
            seen: HashSet::new(),
            warnings: Vec::new(),
            bg: HashMap::new(),
            curve: Vec::new(),
            dimms: Vec::new(),
            measured_bps: None,
            events_lost: 0,
        }
    }

    /// Feed one tick (`a` from `Analyzer::tick`, `raw_verdict` from `Analyzer::last_raw`).
    pub fn push(&mut self, a: &GameAnalysis, raw_verdict: GameVerdict, inp: &TickInput) {
        let others: Vec<(String, f32)> = inp
            .other_procs
            .iter()
            .filter(|o| o.1 >= OTHER_TRACK_MIN_CPU)
            .map(|o| (o.0.clone(), o.1))
            .collect();
        for (name, cpu, bps, gpu) in inp.other_procs {
            let e = self.bg.entry(name.clone()).or_default();
            e.cpu += f64::from(*cpu);
            e.bps += *bps;
            e.gpu += f64::from(*gpu);
        }
        for w in &a.warnings {
            if !self.warnings.contains(w) {
                self.warnings.push(w.clone());
            }
        }
        for s in &a.frames.stutters {
            if self
                .seen
                .insert((s.at_secs.to_bits(), s.frame_ms.to_bits()))
            {
                self.stutters.push((s.at_secs, s.frame_ms));
            }
        }
        if let Some(c) = inp.curve.filter(|c| !c.is_empty()) {
            self.curve = c.to_vec();
        }
        if !inp.dimms.is_empty() {
            self.dimms = inp.dimms.to_vec();
        }
        self.measured_bps = inp.total_bps.or(self.measured_bps);
        self.events_lost = self.events_lost.max(inp.events_lost);
        self.ticks.push(Tick {
            at_abs: inp.now_secs,
            raw: raw_verdict,
            verdict: a.verdict,
            fps: a.frames.fps_avg,
            low1: a.frames.low1_fps,
            frame_ms: a.frames.frame_ms_avg,
            gpu: a.gpu.util,
            main: a.main_thread_busy,
            ram_share: a.main_thread_ram_share,
            ram_range: a.ram_share_range,
            faults: a.pressure.target_hard_faults_per_sec,
            read_bps: a.pressure.target_read_bytes_per_sec,
            total_bps: inp.total_bps,
            target_bps: inp.target_bps,
            others,
        });
    }

    pub fn elapsed_secs(&self) -> f64 {
        match (self.ticks.first(), self.ticks.last()) {
            (Some(f), Some(l)) => (l.at_abs - f.at_abs).max(0.0) + 1.0,
            _ => 0.0,
        }
    }

    pub fn finish(self) -> SessionReport {
        let n = self.ticks.len();
        let mut r = SessionReport {
            exe: self.exe.clone(),
            started_unix: self.started_unix,
            duration_secs: self.elapsed_secs(),
            ..Default::default()
        };
        if n == 0 {
            r.main_verdict = GameVerdict::NotSure;
            r.confidence = Some(Confidence::Low);
            r.summary =
                "No frames were recorded. Record again while the game is running.".to_string();
            r.advice = advice::advice_for(&advice::AdviceCtx {
                verdict: GameVerdict::NotSure,
                ram_share: None,
                ram_low: None,
                frame_ms: 0.0,
                main_busy: 0.0,
                gpu_util: 0.0,
                fps_avg: 0.0,
                cap_fps: None,
                total_bps: None,
                measured_bps: None,
                curve: None,
                events_lost: 0,
                dimms: &[],
                stutter_app: None,
            });
            return r;
        }
        let base = self.ticks[0].at_abs;
        let nf = n as f32;

        // Shares over raw verdicts.
        let mut counts: HashMap<GameVerdict, usize> = HashMap::new();
        for t in &self.ticks {
            *counts.entry(t.raw).or_default() += 1;
        }
        let mut shares: Vec<(GameVerdict, f32)> =
            counts.iter().map(|(v, c)| (*v, *c as f32 / nf)).collect();
        shares.sort_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then(crate::verdict_name(a.0).cmp(crate::verdict_name(b.0)))
        });
        let share_of = |v: GameVerdict| shares.iter().find(|s| s.0 == v).map_or(0.0, |s| s.1);

        // Main verdict: CPU main thread, waiting-on-RAM and chain compete as one CPU bucket.
        let (mt, wr, ch) = (
            share_of(GameVerdict::CpuMainThread),
            share_of(GameVerdict::CpuWaitingRam),
            share_of(GameVerdict::CpuChain),
        );
        let cpu_bucket = mt + wr + ch;
        let mut ranked: Vec<(GameVerdict, f32)> = shares
            .iter()
            .filter(|s| {
                !matches!(
                    s.0,
                    GameVerdict::CpuMainThread | GameVerdict::CpuWaitingRam | GameVerdict::CpuChain
                )
            })
            .copied()
            .collect();
        if cpu_bucket > 0.0 {
            ranked.push((GameVerdict::CpuMainThread, cpu_bucket));
        }
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let not_sure = share_of(GameVerdict::NotSure);
        let top = ranked.iter().find(|s| s.0 != GameVerdict::NotSure).copied();
        let (main_verdict, win_share) = match top {
            Some(_) if not_sure > NOT_SURE_SESSION_SHARE => (GameVerdict::NotSure, not_sure),
            Some((GameVerdict::CpuMainThread, s)) => {
                if s >= CPU_LIMITED_SESSION_SHARE && wr >= WAITING_OF_CPU_SHARE * s {
                    (GameVerdict::CpuWaitingRam, s)
                } else if ch > mt + wr {
                    (GameVerdict::CpuChain, s)
                } else {
                    (GameVerdict::CpuMainThread, s)
                }
            }
            Some(t) => t,
            None => (GameVerdict::NotSure, not_sure),
        };

        let ram_vals: Vec<f32> = self.ticks.iter().filter_map(|t| t.ram_share).collect();
        let avg_ram = (!ram_vals.is_empty()).then(|| avg(ram_vals.iter().copied()));
        let ranges: Vec<(f32, f32)> = self.ticks.iter().filter_map(|t| t.ram_range).collect();
        let avg_range = (!ranges.is_empty()).then(|| {
            (
                avg(ranges.iter().map(|r| r.0)),
                avg(ranges.iter().map(|r| r.1)),
            )
        });
        let med_target_bps = {
            let mut v: Vec<f64> = self.ticks.iter().filter_map(|t| t.target_bps).collect();
            v.sort_by(f64::total_cmp);
            v.get(v.len() / 2).copied().unwrap_or(0.0)
        };
        let avg_gpu = avg(self.ticks.iter().map(|t| t.gpu));
        let avg_main = avg(self.ticks.iter().map(|t| t.main));
        let fps_avg = avg(self.ticks.iter().filter(|t| t.fps > 0.0).map(|t| t.fps));
        let low1 = avg(self.ticks.iter().filter(|t| t.low1 > 0.0).map(|t| t.low1));
        let frame_ms = avg(self
            .ticks
            .iter()
            .filter(|t| t.frame_ms > 0.0)
            .map(|t| t.frame_ms));

        // Stutters with causes.
        let mut st: Vec<(f64, f32)> = self.stutters.clone();
        st.sort_by(|a, b| b.1.total_cmp(&a.1));
        st.truncate(MAX_STUTTERS);
        let mut other_avg: HashMap<&str, f32> = HashMap::new();
        for t in &self.ticks {
            for (name, cpu) in &t.others {
                *other_avg.entry(name.as_str()).or_default() += cpu / nf;
            }
        }
        let worst: Vec<Stutter> = st
            .iter()
            .map(|(at, ms)| {
                let tick = self
                    .ticks
                    .iter()
                    .find(|t| t.at_abs >= *at)
                    .or(self.ticks.last());
                let cause = tick.and_then(|t| attribute_cause(t, &other_avg, med_target_bps));
                Stutter {
                    at_secs: (at - base).max(0.0),
                    frame_ms: *ms,
                    cause,
                }
            })
            .collect();
        let stutter_app = worst
            .iter()
            .filter_map(|s| s.cause.as_deref())
            .find_map(|c| c.strip_suffix(" used a lot of CPU"));

        // Background top 3 by CPU.
        let mut bg: Vec<(&String, &Bg)> = self
            .bg
            .iter()
            .filter(|(_, b)| b.cpu > 0.0 || b.bps > 0.0 || b.gpu > 0.0)
            .collect();
        bg.sort_by(|a, b| b.1.cpu.total_cmp(&a.1.cpu).then(a.0.cmp(b.0)));
        let background: Vec<(String, String)> = bg
            .into_iter()
            .take(MAX_BACKGROUND)
            .map(|(name, b)| {
                let d = n as f64;
                (
                    name.clone(),
                    format!(
                        "CPU {:.0}% on average, about {:.1} GB/s of RAM speed use, graphics card {:.0}%",
                        b.cpu / d * 100.0,
                        b.bps / d / 1e9,
                        b.gpu / d * 100.0
                    ),
                )
            })
            .collect();

        let timeline: Vec<TimelinePoint> = self
            .ticks
            .iter()
            .map(|t| TimelinePoint {
                at_secs: t.at_abs - base,
                verdict: t.verdict,
                fps: t.fps,
                gpu_util: t.gpu,
                main_thread_busy: t.main,
            })
            .collect();

        let total_bps = {
            let v: Vec<f32> = self
                .ticks
                .iter()
                .filter_map(|t| t.total_bps.map(|b| b as f32))
                .collect();
            (!v.is_empty()).then(|| f64::from(avg(v.into_iter())))
        };
        let cap = {
            let mut v: Vec<f32> = self.ticks.iter().map(|t| t.fps).filter(|f| *f > 0.0).collect();
            v.sort_by(f32::total_cmp);
            v.get(v.len() / 2).and_then(|m| nearest_cap(*m))
        };
        let ctx_gain = advice::AdviceCtx {
            verdict: main_verdict,
            ram_share: avg_range.map(|r| r.1).or(avg_ram),
            ram_low: avg_range.map(|r| r.0),
            frame_ms,
            main_busy: avg_main,
            gpu_util: avg_gpu,
            fps_avg,
            cap_fps: cap,
            total_bps,
            measured_bps: total_bps.or(self.measured_bps),
            curve: (!self.curve.is_empty()).then_some(self.curve.as_slice()),
            events_lost: self.events_lost,
            dimms: &self.dimms,
            stutter_app,
        };
        let gain = advice::channel_gain(&ctx_gain);
        let advice = advice::advice_for(&ctx_gain);
        let secondary = matches!(
            main_verdict,
            GameVerdict::CpuMainThread | GameVerdict::CpuChain
        )
        .then(|| {
            let (lo, hi) = avg_range.or(avg_ram.map(|s| (s * 0.5, s)))?;
            (hi >= crate::CONTRIBUTING_RAM_SHARE).then(|| {
                let tail = if gain.is_none_or(|g| g < advice::FPS_RANGE_MIN_GAIN) {
                    "; more memory channels would gain little here"
                } else {
                    ""
                };
                format!(
                    "Waiting on RAM speed costs about {:.0}\u{2013}{:.0}% of the busiest thread's time{tail}.",
                    lo * 100.0,
                    hi * 100.0
                )
            })
        })
        .flatten();

        let sentence = verdict_text(main_verdict).1;
        let headroom = (1.0 - avg_gpu.max(avg_main)).max(0.0);
        let extra = if main_verdict == GameVerdict::Capped {
            let mut e = format!(" Your PC has about {} to spare.", pct(headroom));
            if self.stutters.len() >= 5 {
                e.push_str(&format!(
                    " It had {} stutters during the session.",
                    self.stutters.len()
                ));
            }
            e
        } else {
            String::new()
        };
        r.fps_avg = fps_avg;
        r.low1_fps = low1;
        r.verdict_shares = shares;
        r.main_verdict = main_verdict;
        r.confidence = Some(confidence_from_share(win_share));
        r.summary = format!(
            "{} averaged {:.0} FPS over {}. {} ({} of the session).{}",
            self.exe,
            fps_avg,
            fmt_duration(r.duration_secs),
            sentence.trim_end_matches('.'),
            pct(win_share),
            extra
        );
        r.secondary = secondary;
        r.avg_gpu_util = avg_gpu;
        r.avg_main_thread_busy = avg_main;
        r.avg_main_thread_ram_share = avg_ram;
        r.avg_ram_share_range = avg_range;
        r.timeline = timeline;
        r.worst_stutters = worst;
        r.background = background;
        r.warnings = self.warnings;
        r.advice = advice;
        r
    }
}

fn attribute_cause(t: &Tick, other_avg: &HashMap<&str, f32>, med_target_bps: f64) -> Option<String> {
    if t.read_bps >= DISK_BURST_BPS {
        return Some("the game was reading from disk".to_string());
    }
    if t.faults >= HARD_FAULT_BURST {
        return Some("paging (a burst of hard faults)".to_string());
    }
    let other = t
        .others
        .iter()
        .filter(|(name, cpu)| {
            *cpu >= OTHER_CPU_SPIKE
                && *cpu
                    >= OTHER_CPU_SPIKE_FACTOR * other_avg.get(name.as_str()).copied().unwrap_or(0.0)
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(name, _)| format!("{name} used a lot of CPU"));
    if other.is_some() {
        return other;
    }
    if med_target_bps > 0.0 && t.target_bps.is_some_and(|b| b >= MEM_SPIKE_FACTOR * med_target_bps)
    {
        return Some("the game's memory traffic spiked".to_string());
    }
    if t.fps <= 0.0 {
        return None; // no frame data that second
    }
    Some("inside the game (loading, shader compiling or a hitch in its own code)".to_string())
}

fn fmt_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    if s >= 60 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

fn delta_line(label: &str, a: f32, b: f32, unit: &str) -> String {
    if a > 0.0 {
        let d = (b - a) / a * 100.0;
        format!("{label}: {a:.0}{unit} -> {b:.0}{unit} ({d:+.0}%)")
    } else {
        format!("{label}: {a:.0}{unit} -> {b:.0}{unit}")
    }
}

/// Plain before/after lines (a = before, b = after).
pub fn compare(a: &SessionReport, b: &SessionReport) -> Vec<String> {
    let mut v = Vec::new();
    v.push(delta_line("Average FPS", a.fps_avg, b.fps_avg, ""));
    v.push(delta_line(
        "Slowest 1% of frames (1% low FPS)",
        a.low1_fps,
        b.low1_fps,
        "",
    ));
    if a.main_verdict == b.main_verdict {
        v.push(format!(
            "Limit unchanged: {}",
            verdict_text(a.main_verdict).0
        ));
    } else {
        v.push(format!(
            "Limit changed: {} -> {}",
            verdict_text(a.main_verdict).0,
            verdict_text(b.main_verdict).0
        ));
    }
    v.push(format!(
        "Graphics card busy: {} -> {}",
        pct(a.avg_gpu_util),
        pct(b.avg_gpu_util)
    ));
    v.push(format!(
        "Main CPU thread busy: {} -> {}",
        pct(a.avg_main_thread_busy),
        pct(b.avg_main_thread_busy)
    ));
    if let (Some(x), Some(y)) = (a.avg_main_thread_ram_share, b.avg_main_thread_ram_share) {
        v.push(format!(
            "Time waiting on RAM speed (up to): {} -> {}",
            pct(x),
            pct(y)
        ));
    }
    let worst = |r: &SessionReport| {
        r.worst_stutters
            .iter()
            .map(|s| s.frame_ms)
            .fold(0.0f32, f32::max)
    };
    v.push(format!(
        "Worst stutter: {:.0} ms -> {:.0} ms ({} -> {} noted)",
        worst(a),
        worst(b),
        a.worst_stutters.len(),
        b.worst_stutters.len()
    ));
    if a.fps_avg > 0.0 {
        let d = (b.fps_avg - a.fps_avg) / a.fps_avg;
        v.push(
            if d >= 0.03 {
                "Overall: faster than before."
            } else if d <= -0.03 {
                "Overall: slower than before."
            } else {
                "Overall: about the same speed."
            }
            .to_string(),
        );
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Analyzer;
    use crate::tests::{Fix, frames, thread};
    use model::PmcCounts;

    /// Run `n` ticks of a fixture through analyzer + recorder.
    fn run(
        rec: &mut Recorder,
        an: &mut Analyzer,
        f: &mut Fix,
        t0: f64,
        n: usize,
        others: &[(String, f32, f64, f32)],
    ) {
        for i in 0..n {
            f.now = t0 + i as f64;
            let mut inp = f.input();
            inp.other_procs = others;
            let a = an.tick(&inp);
            rec.push(&a, an.last_raw(), &inp);
        }
    }

    fn waiting() -> PmcCounts {
        PmcCounts {
            llc_misses: 20_000_000,
            llc_references: 30_000_000,
            instructions: 1_500_000_000,
            cycles: 3_000_000_000,
        }
    }

    #[test]
    fn shares_and_main_verdict() {
        let mut rec = Recorder::start("game.exe", 1000);
        let mut an = Analyzer::new();
        let mut f = Fix::new();
        f.gpu.util = 0.95;
        run(&mut rec, &mut an, &mut f, 0.0, 6, &[]);
        f.gpu.util = 0.5;
        f.threads = vec![thread(0.95, PmcCounts::default())];
        run(&mut rec, &mut an, &mut f, 6.0, 4, &[]);
        assert_eq!(rec.elapsed_secs(), 10.0);
        let r = rec.finish();
        assert_eq!(r.main_verdict, GameVerdict::Gpu);
        assert_eq!(r.verdict_shares[0].0, GameVerdict::Gpu);
        assert!((r.verdict_shares[0].1 - 0.6).abs() < 1e-6);
        assert_eq!(r.confidence, Some(Confidence::Medium));
        assert_eq!(r.timeline.len(), 10);
        assert!(r.summary.contains("graphics card"), "{}", r.summary);
        assert!(
            r.advice[0].text.contains("RAM speed or RAM space won't"),
            "{}",
            r.advice[0].text
        );
        assert!((r.avg_gpu_util - 0.77).abs() < 1e-3);
    }

    #[test]
    fn not_sure_dominates() {
        let mut rec = Recorder::start("g.exe", 1);
        let mut an = Analyzer::new();
        let mut f = Fix::new();
        f.f = None;
        run(&mut rec, &mut an, &mut f, 0.0, 7, &[]);
        f.f = Some(frames(53.0));
        f.gpu.util = 0.95;
        run(&mut rec, &mut an, &mut f, 7.0, 3, &[]);
        assert_eq!(rec.finish().main_verdict, GameVerdict::NotSure);
        assert_eq!(
            Recorder::start("e", 1).finish().main_verdict,
            GameVerdict::NotSure
        );
    }

    #[test]
    fn waiting_ram_session_gate() {
        // 5 waiting + 2 main-thread of 10 ticks (3 GPU): cpu bucket 70% >= 40%, waiting 5/7 >= 50%.
        let build = |wait: usize, plain: usize, gpu: usize| {
            let mut rec = Recorder::start("g.exe", 1);
            let mut an = Analyzer::new();
            let mut f = Fix::new();
            let mut t = 0.0;
            f.threads = vec![thread(0.95, waiting())];
            run(&mut rec, &mut an, &mut f, t, wait, &[]);
            t += wait as f64;
            f.threads = vec![thread(0.95, PmcCounts::default())];
            run(&mut rec, &mut an, &mut f, t, plain, &[]);
            t += plain as f64;
            f.threads = vec![thread(0.4, PmcCounts::default())];
            f.gpu.util = 0.95;
            run(&mut rec, &mut an, &mut f, t, gpu, &[]);
            rec.finish()
        };
        let r = build(5, 2, 3);
        assert_eq!(r.main_verdict, GameVerdict::CpuWaitingRam);
        assert!(r.avg_main_thread_ram_share.is_some());
        // Mostly plain main-thread: stays CpuMainThread, with a secondary line.
        let r = build(2, 5, 3);
        assert_eq!(r.main_verdict, GameVerdict::CpuMainThread);
        assert!(
            r.secondary
                .as_deref()
                .is_some_and(|s| s.contains("Waiting on RAM speed")),
            "{:?}",
            r.secondary
        );
        // Waiting share high but CPU bucket < 40% and GPU wins.
        let r = build(3, 0, 7);
        assert_eq!(r.main_verdict, GameVerdict::Gpu);
    }

    #[test]
    fn stutters_dedup_top10_and_causes() {
        let mut rec = Recorder::start("g.exe", 1);
        let mut an = Analyzer::new();
        let mut f = Fix::new();
        f.gpu.util = 0.95;
        let chrome = vec![("chrome.exe".to_string(), 0.6f32, 1e9, 0.1f32)];
        let calm = vec![("chrome.exe".to_string(), 0.05f32, 1e9, 0.0f32)];
        // 12 distinct stutters; each repeated in two consecutive windows.
        let mk = |i: usize| model::Stutter {
            at_secs: 100.0 + i as f64 + 0.5,
            frame_ms: 50.0 + i as f32,
            cause: None,
        };
        for i in 0..14usize {
            let mut fr = frames(53.0);
            fr.stutters = (0..12).filter(|k| *k <= i && i - *k <= 1).map(mk).collect();
            f.f = Some(fr);
            f.now = 100.0 + i as f64;
            f.pressure.target_read_bytes_per_sec = if i == 3 { 200e6 } else { 0.0 };
            f.pressure.target_hard_faults_per_sec = if i == 5 { 300.0 } else { 0.0 };
            let others = if i == 8 { &chrome } else { &calm };
            let mut inp = f.input();
            inp.other_procs = others;
            let a = an.tick(&inp);
            rec.push(&a, an.last_raw(), &inp);
        }
        let r = rec.finish();
        assert_eq!(r.worst_stutters.len(), 10);
        assert!(
            r.worst_stutters
                .windows(2)
                .all(|w| w[0].frame_ms >= w[1].frame_ms)
        );
        assert_eq!(r.worst_stutters[0].frame_ms, 61.0);
        let cause = |ms: f32| {
            r.worst_stutters
                .iter()
                .find(|s| s.frame_ms == ms)
                .and_then(|s| s.cause.clone())
        };
        // Stutter i (at 100+i+0.5) is covered by the first tick with at_abs >= at, i.e. tick i+1.
        // Disk burst at tick 3 -> stutter i=2 (52 ms); hard faults at tick 5 -> i=4 (54 ms); chrome at tick 8 -> i=7 (57 ms).
        assert!(cause(52.0).unwrap().contains("disk"), "{:?}", cause(52.0));
        assert!(cause(54.0).unwrap().contains("paging"), "{:?}", cause(54.0));
        assert_eq!(cause(57.0).as_deref(), Some("chrome.exe used a lot of CPU"));
        assert!(cause(60.0).unwrap().contains("inside the game"), "{:?}", cause(60.0));
    }

    #[test]
    fn ram_range_in_report_and_new_causes() {
        let mut rec = Recorder::start("g.exe", 1);
        let mut an = Analyzer::new();
        let mut f = Fix::new();
        f.gpu.util = 0.4;
        f.threads = vec![thread(0.95, waiting())];
        let mk = |i: usize| model::Stutter {
            at_secs: 100.0 + i as f64 + 0.5,
            frame_ms: 100.0 + i as f32,
            cause: None,
        };
        for i in 0..12usize {
            let mut fr = frames(53.0);
            fr.stutters = (0..6).filter(|k| *k <= i && i - *k <= 1).map(mk).collect();
            f.f = Some(fr);
            f.now = 100.0 + i as f64;
            f.target_bps = Some(if i == 4 { 5e9 } else { 1e9 });
            f.pressure.target_read_bytes_per_sec = if i == 2 { 25e6 } else { 0.0 };
            let inp = f.input();
            let a = an.tick(&inp);
            rec.push(&a, an.last_raw(), &inp);
        }
        let r = rec.finish();
        let (lo, hi) = r.avg_ram_share_range.expect("range");
        assert!(lo < hi && hi <= 1.0);
        let cause = |ms: f32| {
            r.worst_stutters
                .iter()
                .find(|s| s.frame_ms == ms)
                .and_then(|s| s.cause.clone())
        };
        assert_eq!(cause(101.0).as_deref(), Some("the game was reading from disk"));
        assert_eq!(cause(103.0).as_deref(), Some("the game's memory traffic spiked"));
        assert!(cause(105.0).unwrap().starts_with("inside the game"));
    }

    #[test]
    fn capped_session_mentions_stutters() {
        let mut rec = Recorder::start("g.exe", 1);
        let mut an = Analyzer::new();
        let mut f = Fix::new();
        f.gpu.util = 0.2;
        f.threads = vec![thread(0.5, PmcCounts::default())];
        for i in 0..8usize {
            let mut fr = frames(60.0);
            fr.stutters = (0..i.min(7))
                .map(|k| model::Stutter {
                    at_secs: 50.0 + k as f64,
                    frame_ms: 150.0,
                    cause: None,
                })
                .collect();
            f.f = Some(fr);
            f.now = i as f64;
            let inp = f.input();
            let a = an.tick(&inp);
            rec.push(&a, an.last_raw(), &inp);
        }
        let r = rec.finish();
        assert_eq!(r.main_verdict, GameVerdict::Capped);
        assert!(r.summary.contains("7 stutters"), "{}", r.summary);
    }

    #[test]
    fn background_top3() {
        let mut rec = Recorder::start("g.exe", 1);
        let mut an = Analyzer::new();
        let mut f = Fix::new();
        let others: Vec<(String, f32, f64, f32)> = vec![
            ("a.exe".into(), 0.5, 2e9, 0.0),
            ("b.exe".into(), 0.3, 0.0, 0.2),
            ("c.exe".into(), 0.1, 0.0, 0.0),
            ("d.exe".into(), 0.05, 0.0, 0.0),
        ];
        run(&mut rec, &mut an, &mut f, 0.0, 4, &others);
        let r = rec.finish();
        let names: Vec<_> = r.background.iter().map(|b| b.0.as_str()).collect();
        assert_eq!(names, ["a.exe", "b.exe", "c.exe"]);
        assert!(
            r.background[0].1.contains("2.0 GB/s"),
            "{}",
            r.background[0].1
        );
    }

    #[test]
    fn warnings_deduped() {
        let mut rec = Recorder::start("g.exe", 1);
        let mut an = Analyzer::new();
        let mut f = Fix::new();
        f.hags = true;
        run(&mut rec, &mut an, &mut f, 0.0, 5, &[]);
        let r = rec.finish();
        assert_eq!(r.warnings.iter().filter(|w| w.contains("HAGS")).count(), 1);
    }

    #[test]
    fn compare_lines() {
        let a = SessionReport {
            fps_avg: 50.0,
            low1_fps: 30.0,
            main_verdict: GameVerdict::CpuWaitingRam,
            ..Default::default()
        };
        let b = SessionReport {
            fps_avg: 60.0,
            low1_fps: 45.0,
            main_verdict: GameVerdict::Gpu,
            ..Default::default()
        };
        let l = compare(&a, &b);
        assert!(l[0].contains("50 -> 60 (+20%)"), "{l:?}");
        assert!(l.iter().any(|x| x.contains("Limit changed")));
        assert!(l.iter().any(|x| x.contains("faster")));
    }
}
