//! Game-mode part of the live source (docs/GAME_BOTTLENECK.md): frame capture, target resolution,
//! per-second analysis and session recording. The pure helpers at the top are unit-tested; the
//! stateful `GameState` below glues the samplers and the `analysis` crate together.
//!
//! Anti-cheat: only system-wide ETW (frames, PMC), PDH and NtQuerySystemInformation are used here;
//! see "Handles and anti-cheat" in docs/ARCHITECTURE.md for the one fallback in `pmc`.

use std::collections::HashMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use analysis::{Analyzer, Recorder, TickInput};
use crossbeam_channel::Receiver;
use frames::{FrameTracker, PresentEvent};
use model::{
    Candidate, CalibrationState, DimmInfo, GameAnalysis, GameSnapshot, PmcCounts, ProcessRow, RecordingState, Saturation,
    SessionReport, TargetSel, ThreadStat,
};

/// Frames window used for the live stats.
const STATS_WINDOW_SECS: f64 = 5.0;
/// Window for "is presenting" (candidate fps).
const PRESENT_WINDOW_SECS: f64 = 2.0;
/// Presenter busy below this is too small for a meaningful clock estimate.
const GHZ_MIN_BUSY: f32 = 0.05;
/// ThreadStat windows shorter than this are not trusted for normalisation.
const MIN_INTERVAL_SECS: f64 = 0.05;

/// Shell / system processes that own windows or present frames but are never a game.
const SYSTEM_EXES: [&str; 14] = [
    "explorer.exe",
    "dwm.exe",
    "ApplicationFrameHost.exe",
    "TextInputHost.exe",
    "SystemSettings.exe",
    "ShellExperienceHost.exe",
    "StartMenuExperienceHost.exe",
    "SearchHost.exe",
    "LockApp.exe",
    "svchost.exe",
    "csrss.exe",
    "winlogon.exe",
    "System",
    "Idle",
];

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

pub fn is_system_exe(exe: &str) -> bool {
    exe.is_empty() || SYSTEM_EXES.iter().any(|s| s.eq_ignore_ascii_case(exe))
}

/// Windowed apps (deduplicated by pid) plus presenting pids without a window, minus our own process
/// and shell/system processes. Foreground first, then fps descending, then exe name.
pub fn build_candidates(
    windows: &[(u32, String, bool)],
    names: &HashMap<u32, String>,
    presenting: &[(u32, f32)],
    own_pid: u32,
) -> Vec<Candidate> {
    let fps_of = |pid: u32| presenting.iter().find(|p| p.0 == pid).map(|p| p.1);
    let mut out: Vec<Candidate> = Vec::new();
    for (pid, title, fg) in windows {
        if *pid == own_pid {
            continue;
        }
        let Some(exe) = names.get(pid).filter(|e| !is_system_exe(e)) else { continue };
        match out.iter_mut().find(|c| c.pid == *pid) {
            Some(c) => {
                // The foreground window gives the title of the entry.
                if *fg && !c.is_foreground {
                    c.is_foreground = true;
                    c.title = title.clone();
                }
            }
            None => out.push(Candidate { pid: *pid, exe: exe.clone(), title: title.clone(), fps: fps_of(*pid), is_foreground: *fg }),
        }
    }
    for (pid, fps) in presenting {
        if *pid == own_pid || out.iter().any(|c| c.pid == *pid) {
            continue;
        }
        let Some(exe) = names.get(pid).filter(|e| !is_system_exe(e)) else { continue };
        out.push(Candidate { pid: *pid, exe: exe.clone(), title: String::new(), fps: Some(*fps), is_foreground: false });
    }
    out.sort_by(|a, b| {
        b.is_foreground
            .cmp(&a.is_foreground)
            .then_with(|| b.fps.unwrap_or(-1.0).total_cmp(&a.fps.unwrap_or(-1.0)))
            .then_with(|| a.exe.to_ascii_lowercase().cmp(&b.exe.to_ascii_lowercase()))
            .then(a.pid.cmp(&b.pid))
    });
    out
}

/// One running process, for resolving an exe name to a pid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: u32,
    pub exe: String,
    pub create_time: u64,
}

/// Among processes with `name` (case-insensitive): the one presenting the highest fps, else the newest.
fn resolve_exe(name: &str, procs: &[ProcInfo], presenting: &[(u32, f32)]) -> Option<(u32, String)> {
    let matching = || procs.iter().filter(|p| p.exe.eq_ignore_ascii_case(name));
    let best_presenting = matching()
        .filter_map(|p| presenting.iter().find(|x| x.0 == p.pid).map(|x| (p, x.1)))
        .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.pid.cmp(&a.0.pid)));
    let p = match best_presenting {
        Some((p, _)) => p,
        None => matching().max_by_key(|p| (p.create_time, p.pid))?,
    };
    Some((p.pid, p.exe.clone()))
}

/// Which process to analyse. `locked_exe` is the exe resolved earlier (used by Auto when the
/// foreground app is not a presenting one, e.g. while the user clicks in our own window).
pub fn resolve_target(
    sel: &TargetSel,
    locked_exe: Option<&str>,
    cands: &[Candidate],
    procs: &[ProcInfo],
    presenting: &[(u32, f32)],
) -> Option<(u32, String)> {
    match sel {
        TargetSel::Exe(name) => resolve_exe(name, procs, presenting),
        TargetSel::Auto => {
            if let Some(c) = cands.iter().find(|c| c.is_foreground && c.fps.is_some()) {
                return Some((c.pid, c.exe.clone()));
            }
            resolve_exe(locked_exe?, procs, presenting)
        }
    }
}

/// Per-second counts from counts accumulated over `secs` (the analysis assumes 1 s deltas).
pub fn normalise_counts(c: &PmcCounts, secs: f64) -> PmcCounts {
    let s = secs.max(MIN_INTERVAL_SECS);
    let f = |v: u64| (v as f64 / s).round() as u64;
    PmcCounts { llc_misses: f(c.llc_misses), llc_references: f(c.llc_references), instructions: f(c.instructions), cycles: f(c.cycles) }
}

/// Normalise a PMC window of `secs` to per-second counts and flag the presenter thread.
/// (`busy` is already a fraction of the window.)
pub fn prepare_threads(threads: &[ThreadStat], secs: f64, presenter_tid: Option<u32>) -> Vec<ThreadStat> {
    threads
        .iter()
        .map(|t| ThreadStat {
            counts: normalise_counts(&t.counts, secs),
            is_presenter: presenter_tid == Some(t.tid),
            ..t.clone()
        })
        .collect()
}

/// Re-flag the presenter on an already normalised list.
fn flag_presenter(threads: &mut [ThreadStat], presenter_tid: Option<u32>) {
    for t in threads {
        t.is_presenter = presenter_tid == Some(t.tid);
    }
}

/// Effective GHz of the presenter thread (cycles per second / run time per second).
pub fn presenter_ghz(threads: &[ThreadStat]) -> Option<f32> {
    let t = threads.iter().find(|t| t.is_presenter)?;
    (t.busy > GHZ_MIN_BUSY && t.counts.cycles > 0).then(|| (t.counts.cycles as f64 / (f64::from(t.busy) * 1e9)) as f32)
}

/// Plain message for a frame-capture start failure.
pub fn frames_error_message(e: &str) -> String {
    let l = e.to_ascii_lowercase();
    if l.contains("administrator") || l.contains("access") || l.contains("denied") {
        "Frame capture needs administrator rights".to_string()
    } else {
        format!("Frame capture is unavailable: {e}")
    }
}

// ---------------------------------------------------------------------------
// Stateful part
// ---------------------------------------------------------------------------

/// True at most once per 10 s per `key`: throttles the debug timing lines.
fn timing_due(key: &'static str) -> bool {
    use std::sync::Mutex;
    static LAST: Mutex<Vec<(&'static str, Instant)>> = Mutex::new(Vec::new());
    let mut g = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    match g.iter_mut().find(|(k, _)| *k == key) {
        Some((_, t)) if now.duration_since(*t).as_secs() < 10 => false,
        Some((_, t)) => {
            *t = now;
            true
        }
        None => {
            g.push((key, now));
            true
        }
    }
}

struct Rec {
    recorder: Recorder,
    /// Exe locked at start (Auto is pinned to it while recording).
    exe: String,
    started: Instant,
}

/// What the aggregator hands over once per second.
pub struct TickCtx<'a> {
    pub processes: &'a [ProcessRow],
    pub procs: &'a collector::ProcessSampler,
    pub pmc: Option<&'a pmc::PmcSession>,
    pub pmc_running: bool,
    pub events_lost: u64,
    pub logical_cpus: u32,
    pub saturation: Option<&'a Saturation>,
    pub latency_idle_ns: Option<f64>,
    pub calibration: &'a CalibrationState,
    pub ceiling_bps: f64,
    pub total_bps: Option<f64>,
    pub dimms: &'a [DimmInfo],
}

pub struct GameState {
    session: Option<frames::FrameSession>,
    pub frame_rx: Option<Receiver<Vec<PresentEvent>>>,
    tracker: FrameTracker,
    /// QPC origin shared by the tracker (stutter `at_secs`) and `TickInput::now_secs`.
    base_qpc: i64,
    freq: i64,
    frames_error: Option<String>,
    gpu: Option<collector::GpuSampler>,
    pressure: Option<collector::PressureSampler>,
    hags: bool,
    analyzer: Analyzer,
    target: TargetSel,
    cur: Option<(u32, String)>,
    last_pid: u32,
    last_exe: Option<String>,
    prev_threads: Vec<ThreadStat>,
    rec: Option<Rec>,
    last_report: Option<SessionReport>,
    candidates: Vec<Candidate>,
    own_pid: u32,
}

impl GameState {
    pub fn new() -> Self {
        let (session, frame_rx, frames_error) = match frames::FrameSession::start(frames::FrameConfig::default()) {
            Ok((s, rx)) => (Some(s), Some(rx), None),
            Err(e) => {
                log::warn!("frame capture failed: {e}");
                (None, None, Some(frames_error_message(&e)))
            }
        };
        let gpu = match collector::GpuSampler::new() {
            Ok(g) => Some(g),
            Err(e) => {
                log::warn!("GPU sampler unavailable: {e}");
                None
            }
        };
        let pressure = collector::PressureSampler::new();
        if pressure.is_none() {
            log::warn!("pressure sampler unavailable");
        }
        let freq = frames::qpc_frequency();
        let base_qpc = frames::now_qpc();
        Self {
            session,
            frame_rx,
            tracker: FrameTracker::with_base(freq, base_qpc),
            base_qpc,
            freq,
            frames_error,
            gpu,
            pressure,
            hags: collector::hags_enabled(),
            analyzer: Analyzer::new(),
            target: TargetSel::Auto,
            cur: None,
            last_pid: 0,
            last_exe: None,
            prev_threads: Vec::new(),
            rec: None,
            last_report: load_last_report(),
            candidates: Vec::new(),
            own_pid: std::process::id(),
        }
    }

    pub fn on_frames(&mut self, batch: &[PresentEvent]) {
        for ev in batch {
            self.tracker.push(ev);
        }
    }

    /// The frame channel closed: the ETW session was killed or died.
    pub fn on_frames_closed(&mut self) {
        self.frame_rx = None;
        self.session = None;
        if self.frames_error.is_none() {
            self.frames_error = Some("Frame capture stopped unexpectedly".to_string());
        }
    }

    /// Stop the ETW session now (exit paths).
    pub fn shutdown(&mut self) {
        self.session = None;
    }

    pub fn set_target(&mut self, sel: TargetSel) {
        self.target = sel;
    }

    pub fn is_recording(&self) -> bool {
        self.rec.is_some()
    }

    /// Start recording the resolved target. False if there is none (or already recording).
    pub fn start_recording(&mut self) -> bool {
        if self.rec.is_some() {
            return false;
        }
        let Some((_, exe)) = self.cur.clone() else {
            log::info!("start recording ignored: no game is being analysed");
            return false;
        };
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        self.rec = Some(Rec { recorder: Recorder::start(&exe, unix), exe, started: Instant::now() });
        true
    }

    /// Finish, save and publish the report. False if not recording.
    pub fn stop_recording(&mut self) -> bool {
        let Some(r) = self.rec.take() else { return false };
        let report = r.recorder.finish();
        match analysis::store::save(&report) {
            Ok(p) => log::info!("session saved to {}", p.display()),
            Err(e) => log::warn!("saving session failed: {e}"),
        }
        self.last_report = Some(report);
        true
    }

    fn recording_state(&self) -> RecordingState {
        match &self.rec {
            Some(r) => RecordingState::Recording { exe: r.exe.clone(), elapsed_secs: r.started.elapsed().as_secs_f64() },
            None => RecordingState::Idle,
        }
    }

    /// One 1 Hz step: candidates, target, analysis, recording.
    pub fn tick(&mut self, c: &TickCtx) -> GameSnapshot {
        let now_q = frames::now_qpc();
        let now_secs = (now_q - self.base_qpc) as f64 / self.freq as f64;
        self.tracker.prune(now_q);
        let presenting = self.tracker.presenting(now_q, PRESENT_WINDOW_SECS);

        // Candidates.
        let names: HashMap<u32, String> = c.processes.iter().map(|r| (r.mem.key.pid, r.mem.name.clone())).collect();
        let t_win = Instant::now();
        let windows = collector::top_level_windows();
        if timing_due("windows") {
            log::debug!("game timing: top_level_windows {:.2} ms", t_win.elapsed().as_secs_f64() * 1e3);
        }
        self.candidates = build_candidates(&windows, &names, &presenting, self.own_pid);

        // Target. While recording, Auto is pinned to the exe resolved at start.
        let procs: Vec<ProcInfo> = c
            .processes
            .iter()
            .filter(|r| !is_system_exe(&r.mem.name))
            .map(|r| ProcInfo { pid: r.mem.key.pid, exe: r.mem.name.clone(), create_time: r.mem.key.create_time })
            .collect();
        let sel = match &self.rec {
            Some(r) => TargetSel::Exe(r.exe.clone()),
            None => self.target.clone(),
        };
        let resolved = resolve_target(&sel, self.last_exe.as_deref(), &self.candidates, &procs, &presenting);
        let new_pid = resolved.as_ref().map(|r| r.0);
        if new_pid != self.cur.as_ref().map(|x| x.0) {
            if let Some(p) = c.pmc {
                p.set_target(new_pid);
            }
            self.prev_threads.clear();
            if let Some((pid, exe)) = &resolved {
                // A relaunch of the same exe keeps smoothing and recording going.
                if self.last_exe.as_deref().is_some_and(|l| !l.eq_ignore_ascii_case(exe)) {
                    self.analyzer.reset();
                }
                self.last_exe = Some(exe.clone());
                self.last_pid = *pid;
            }
        }
        self.cur = resolved;

        let analysis = self.cur.clone().map(|(pid, exe)| self.analyse(c, pid, &exe, now_q, now_secs));

        GameSnapshot {
            target: self.target.clone(),
            candidates: self.candidates.clone(),
            analysis,
            recording: self.recording_state(),
            last_report: self.last_report.clone(),
            frames_error: self.frames_error.clone(),
        }
    }

    fn analyse(&mut self, c: &TickCtx, pid: u32, exe: &str, now_q: i64, now_secs: f64) -> GameAnalysis {
        let frames = self.tracker.stats(pid, now_q, STATS_WINDOW_SECS);
        let presenter_tid = frames.as_ref().and_then(|f| f.presenter_tid);

        if let Some(tt) = c.pmc.and_then(|p| p.take_target_threads()) {
            self.prev_threads = prepare_threads(&tt.threads, tt.interval.as_secs_f64(), presenter_tid);
        }
        flag_presenter(&mut self.prev_threads, presenter_tid);

        let gpu_ok = self.gpu.is_some();
        if let Some(g) = &mut self.gpu {
            let t = Instant::now();
            g.sample();
            if timing_due("gpu") {
                log::debug!("game timing: GpuSampler::sample {:.2} ms", t.elapsed().as_secs_f64() * 1e3);
            }
        }
        let gpu = self.gpu.as_ref().map(|g| g.stats_for(pid)).unwrap_or_default();

        let t_pr = Instant::now();
        let mut pressure = self.pressure.as_mut().map(|p| p.sample()).unwrap_or_default();
        if timing_due("pressure") {
            log::debug!("game timing: PressureSampler::sample {:.2} ms", t_pr.elapsed().as_secs_f64() * 1e3);
        }
        let (faults, read_bytes) = c.procs.pressure_for(pid);
        pressure.target_hard_faults_per_sec = faults;
        pressure.target_read_bytes_per_sec = read_bytes;
        pressure.presenter_ghz = presenter_ghz(&self.prev_threads);

        let ncpu = f64::from(c.logical_cpus.max(1));
        let other_procs: Vec<(String, f32, f64, f32)> = c
            .processes
            .iter()
            .filter(|r| r.mem.key.pid != pid && r.mem.key.pid != std::process::id() && !is_system_exe(&r.mem.name))
            .filter_map(|r| {
                let cpu = (f64::from(r.mem.cpu_percent) / 100.0 / ncpu).clamp(0.0, 1.0) as f32;
                let bps = r.est_bytes_per_sec.unwrap_or(0.0);
                let gpu_u = self.gpu.as_ref().map_or(0.0, |g| g.stats_for(r.mem.key.pid).util);
                (cpu > 0.001 || bps > 0.0 || gpu_u > 0.01).then(|| (r.mem.name.clone(), cpu, bps, gpu_u))
            })
            .collect();

        let curve = match c.calibration {
            CalibrationState::Done(b) if !b.curve.is_empty() => Some(b.curve.as_slice()),
            _ => None,
        };
        let inp = TickInput {
            exe,
            pid,
            now_secs,
            frames: frames.as_ref(),
            gpu,
            threads: &self.prev_threads,
            pressure,
            total_cpu_busy: c.pmc.and_then(|p| p.last_total_busy()),
            pmc_confidence_high: c.pmc_running && c.events_lost == 0,
            events_lost: c.events_lost,
            dram_ns: c.saturation.and_then(|s| s.expected_dram_ns).or(c.latency_idle_ns),
            idle_dram_ns: c.latency_idle_ns,
            curve,
            ceiling_bps: (c.ceiling_bps > 0.0).then_some(c.ceiling_bps),
            total_bps: c.total_bps,
            target_bps: c.processes.iter().find(|r| r.mem.key.pid == pid).and_then(|r| r.est_bytes_per_sec),
            hags: self.hags,
            dimms: c.dimms,
            other_procs: &other_procs,
        };
        let mut a = self.analyzer.tick(&inp);
        if !gpu_ok {
            a.warnings.push("Graphics card usage is unavailable on this PC, so GPU limits cannot be detected.".to_string());
        }
        if let Some(r) = &mut self.rec {
            r.recorder.push(&a, self.analyzer.last_raw(), &inp);
        }
        a
    }
}

fn load_last_report() -> Option<SessionReport> {
    analysis::store::list().into_iter().take(3).find_map(|(p, _, _)| match analysis::store::load(&p) {
        Ok(r) => Some(r),
        Err(e) => {
            log::warn!("cannot load session {}: {e}", p.display());
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[(u32, &str)]) -> HashMap<u32, String> {
        v.iter().map(|(p, n)| (*p, n.to_string())).collect()
    }

    fn w(pid: u32, title: &str, fg: bool) -> (u32, String, bool) {
        (pid, title.to_string(), fg)
    }

    #[test]
    fn candidates_filter_dedupe_and_sort() {
        let n = names(&[(1, "explorer.exe"), (2, "game.exe"), (3, "notepad.exe"), (4, "rusty-analyzer.exe"), (5, "vk.exe"), (6, "DWM.exe")]);
        let wins = vec![w(1, "Desktop", false), w(2, "Game", false), w(2, "Game launcher", false), w(3, "Untitled", true), w(4, "RA", false), w(9, "ghost", false)];
        let pres = vec![(2, 140.0), (5, 60.0), (6, 60.0), (4, 60.0)];
        let c = build_candidates(&wins, &n, &pres, 4);
        let ids: Vec<u32> = c.iter().map(|c| c.pid).collect();
        // foreground notepad first (no fps), then game (140), then windowless vk (60).
        assert_eq!(ids, vec![3, 2, 5]);
        assert!(c[0].is_foreground && c[0].fps.is_none());
        assert_eq!(c[1].fps, Some(140.0));
        assert_eq!(c[1].title, "Game"); // deduped, first title
        assert_eq!(c[2].title, "");
    }

    #[test]
    fn candidates_foreground_title_wins_on_dedupe() {
        let n = names(&[(2, "game.exe")]);
        let wins = vec![w(2, "tool window", false), w(2, "Main", true)];
        let c = build_candidates(&wins, &n, &[], 0);
        assert_eq!(c.len(), 1);
        assert!(c[0].is_foreground);
        assert_eq!(c[0].title, "Main");
    }

    #[test]
    fn candidates_sorted_by_fps_then_name() {
        let n = names(&[(1, "b.exe"), (2, "a.exe"), (3, "c.exe")]);
        let wins = vec![w(1, "b", false), w(2, "a", false), w(3, "c", false)];
        let c = build_candidates(&wins, &n, &[(3, 30.0), (1, 30.0)], 0);
        assert_eq!(c.iter().map(|c| c.pid).collect::<Vec<_>>(), vec![1, 3, 2]);
    }

    fn p(pid: u32, exe: &str, ct: u64) -> ProcInfo {
        ProcInfo { pid, exe: exe.to_string(), create_time: ct }
    }

    fn cand(pid: u32, exe: &str, fps: Option<f32>, fg: bool) -> Candidate {
        Candidate { pid, exe: exe.to_string(), title: String::new(), fps, is_foreground: fg }
    }

    #[test]
    fn auto_prefers_foreground_presenter() {
        let cands = vec![cand(2, "game.exe", Some(60.0), true), cand(3, "other.exe", Some(200.0), false)];
        let procs = vec![p(2, "game.exe", 1), p(3, "other.exe", 1)];
        let r = resolve_target(&TargetSel::Auto, Some("other.exe"), &cands, &procs, &[(2, 60.0), (3, 200.0)]);
        assert_eq!(r, Some((2, "game.exe".to_string())));
    }

    #[test]
    fn auto_keeps_locked_exe_when_foreground_is_not_presenting() {
        let cands = vec![cand(7, "notepad.exe", None, true), cand(3, "game.exe", Some(90.0), false)];
        let procs = vec![p(7, "notepad.exe", 1), p(3, "game.exe", 1)];
        let r = resolve_target(&TargetSel::Auto, Some("GAME.EXE"), &cands, &procs, &[(3, 90.0)]);
        assert_eq!(r, Some((3, "game.exe".to_string())));
        // Nothing locked, nothing presenting in front: no target.
        assert_eq!(resolve_target(&TargetSel::Auto, None, &cands, &procs, &[(3, 90.0)]), None);
        // Locked exe no longer running: lost.
        assert_eq!(resolve_target(&TargetSel::Auto, Some("gone.exe"), &cands, &procs, &[]), None);
    }

    #[test]
    fn exe_picks_highest_fps_else_newest() {
        let procs = vec![p(10, "Roblox.exe", 100), p(11, "roblox.exe", 200), p(12, "Roblox.exe", 300), p(13, "x.exe", 999)];
        let sel = TargetSel::Exe("ROBLOX.EXE".into());
        let r = resolve_target(&sel, None, &[], &procs, &[(10, 30.0), (11, 75.0), (13, 500.0)]);
        assert_eq!(r.map(|x| x.0), Some(11));
        let r = resolve_target(&sel, None, &[], &procs, &[]);
        assert_eq!(r.map(|x| x.0), Some(12)); // newest
        assert_eq!(resolve_target(&TargetSel::Exe("none.exe".into()), None, &[], &procs, &[]), None);
    }

    #[test]
    fn counts_are_normalised_to_per_second() {
        let c = PmcCounts { llc_misses: 1000, llc_references: 2000, instructions: 6_000_000, cycles: 9_000_000 };
        let n = normalise_counts(&c, 2.0);
        assert_eq!(n, PmcCounts { llc_misses: 500, llc_references: 1000, instructions: 3_000_000, cycles: 4_500_000 });
        assert_eq!(normalise_counts(&c, 1.0), c);
        // Degenerate interval does not blow up.
        assert_eq!(normalise_counts(&c, 0.0).llc_misses, 20_000);
    }

    #[test]
    fn threads_normalised_and_presenter_flagged() {
        let t = |tid, busy, cycles| ThreadStat { tid, busy, counts: PmcCounts { cycles, ..Default::default() }, ..Default::default() };
        let out = prepare_threads(&[t(1, 0.9, 4_000_000_000), t(2, 0.2, 100)], 2.0, Some(2));
        assert_eq!(out[0].counts.cycles, 2_000_000_000);
        assert_eq!(out[0].busy, 0.9);
        assert!(!out[0].is_presenter && out[1].is_presenter);
        assert!(prepare_threads(&[t(1, 0.9, 1)], 1.0, None).iter().all(|t| !t.is_presenter));
    }

    #[test]
    fn presenter_clock_estimate() {
        let mut t = ThreadStat { tid: 1, busy: 0.5, is_presenter: true, ..Default::default() };
        t.counts.cycles = 1_500_000_000;
        let g = presenter_ghz(&[t.clone()]).unwrap();
        assert!((g - 3.0).abs() < 1e-3, "{g}");
        t.busy = 0.01;
        assert_eq!(presenter_ghz(&[t.clone()]), None);
        t.busy = 0.5;
        t.is_presenter = false;
        assert_eq!(presenter_ghz(&[t]), None);
    }

    #[test]
    fn frame_error_messages() {
        assert_eq!(frames_error_message("frame capture needs administrator rights (or Performance Log Users membership)"), "Frame capture needs administrator rights");
        assert!(frames_error_message("StartTrace failed: busy").starts_with("Frame capture is unavailable"));
    }

    #[test]
    fn system_exes() {
        assert!(is_system_exe("Explorer.EXE") && is_system_exe("") && !is_system_exe("game.exe"));
    }
}
