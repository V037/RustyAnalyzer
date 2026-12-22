//! UI root: owns the latest snapshot, the 5 minute history and per-page state.
//!
//! Pages: Game (pick + live + record), Report, My system, History (saved sessions), Advanced.

mod advanced;
mod board;
mod charts;
mod flow;
mod game;
mod game_style;
mod gauges;
pub mod hotkey;
mod latency;
mod overlay;
mod report;
mod sessions;
mod statusbar;
mod system;
mod theme;
mod topbar;
mod widgets;

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{Receiver, RecvTimeoutError};
use egui::{Frame, Key, Margin, Modifiers, Panel};
use model::{MemTotals, PmcStatus, ProcKey, RecordingState, SessionReport, Snapshot, TargetSel};

use crate::source::{SourceControl, UiCommand};

/// History window kept for plots and sparklines.
pub const HISTORY_SECS: f64 = 300.0;
/// Longest wait for the source to save and stop when the app closes.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// Window of the self-CPU readout in the status bar.
pub const SELF_CPU_WINDOW: Duration = Duration::from_secs(10);

/// RAM composition in bytes (RAMMap style when PDH data exist, otherwise used/avail only).
#[derive(Clone, Copy, Default)]
pub struct RamParts {
    pub in_use: f64,
    pub modified: f64,
    pub standby: f64,
    pub free: f64,
    pub total: f64,
    /// False when only used/avail are known (modified/standby/free are then 0 and `in_use` = used).
    pub detailed: bool,
}

pub fn ram_parts(m: &MemTotals) -> RamParts {
    let total = m.total_phys as f64;
    match (m.standby, m.modified, m.free_zero) {
        (Some(s), Some(md), Some(f)) => {
            let used = (total - s as f64 - md as f64 - f as f64).max(0.0);
            RamParts { in_use: used, modified: md as f64, standby: s as f64, free: f as f64, total, detailed: true }
        }
        _ => RamParts { in_use: m.used_phys as f64, modified: 0.0, standby: 0.0, free: m.avail_phys as f64, total, detailed: false },
    }
}

pub struct HistPoint {
    pub t: f64,
    pub ram: RamParts,
    pub bw: Option<f64>,
}

pub struct ProcSeries {
    pub name: String,
    /// (time, est bytes/s)
    pub samples: VecDeque<(f64, f32)>,
    pub last_t: f64,
}

/// One latency probe result with the est. DRAM bandwidth at that moment (for the scatter plot).
pub struct LatPoint {
    pub t: f64,
    pub dram_ns: f64,
    pub best_ns: f64,
    pub idle_ns: Option<f64>,
    pub bw: Option<f64>,
}

#[derive(Default)]
pub struct History {
    pub points: VecDeque<HistPoint>,
    pub per_proc: HashMap<ProcKey, ProcSeries>,
    pub lat: VecDeque<LatPoint>,
    last_lat_at: Option<SystemTime>,
}

impl History {
    fn push(&mut self, t: f64, s: &Snapshot) {
        self.points.push_back(HistPoint { t, ram: ram_parts(&s.mem), bw: s.est_total_bytes_per_sec });
        while self.points.front().is_some_and(|p| t - p.t > HISTORY_SECS) {
            self.points.pop_front();
        }
        if let Some(l) = &s.latency
            && self.last_lat_at != Some(l.taken_at)
        {
            self.last_lat_at = Some(l.taken_at);
            self.lat.push_back(LatPoint { t, dram_ns: l.dram_ns, best_ns: l.dram_best_ns, idle_ns: l.dram_idle_ns, bw: s.est_total_bytes_per_sec });
            while self.lat.front().is_some_and(|p| t - p.t > HISTORY_SECS) {
                self.lat.pop_front();
            }
        }
        for r in &s.processes {
            let Some(bps) = r.est_bytes_per_sec else { continue };
            let e = self.per_proc.entry(r.mem.key).or_insert_with(|| ProcSeries {
                name: r.mem.name.clone(),
                samples: VecDeque::new(),
                last_t: t,
            });
            e.last_t = t;
            e.samples.push_back((t, bps as f32));
            while e.samples.front().is_some_and(|p| t - p.0 > HISTORY_SECS) {
                e.samples.pop_front();
            }
        }
        self.per_proc.retain(|_, v| t - v.last_t <= HISTORY_SECS);
    }
}

/// Short human reason when PMC data are unavailable; None while running.
pub fn pmc_reason(s: &PmcStatus) -> Option<String> {
    match s {
        PmcStatus::Running => None,
        PmcStatus::Idle => Some("PMC session not started yet".into()),
        PmcStatus::NeedsAdmin => Some("needs administrator rights (ETW PMC session)".into()),
        PmcStatus::PmuUnavailable(m) => Some(format!("PMU unavailable: {m}")),
        PmcStatus::SessionBusy(m) => Some(format!("PMC session busy: {m}")),
        PmcStatus::Error(m) => Some(format!("PMC error: {m}")),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Game,
    Report,
    System,
    History,
    Advanced,
}

impl Tab {
    const ALL: [Tab; 5] = [Tab::Game, Tab::Report, Tab::System, Tab::History, Tab::Advanced];

    fn key(self) -> &'static str {
        match self {
            Tab::Game => "game",
            Tab::Report => "report",
            Tab::System => "system",
            Tab::History => "history",
            Tab::Advanced => "advanced",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tab::Game => "Game",
            Tab::Report => "Report",
            Tab::System => "My system",
            Tab::History => "History",
            Tab::Advanced => "Advanced",
        }
    }

    fn from_key(s: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.key() == s)
    }
}

/// Persistence string for the remembered target ("auto" or "exe:<name>").
fn target_to_pref(t: &TargetSel) -> String {
    match t {
        TargetSel::Auto => "auto".into(),
        TargetSel::Exe(e) => format!("exe:{e}"),
    }
}

fn target_from_pref(s: &str) -> TargetSel {
    match s.strip_prefix("exe:") {
        Some(e) if !e.is_empty() => TargetSel::Exe(e.to_string()),
        _ => TargetSel::Auto,
    }
}

/// Frames carrying only pointer movement are rate-limited to this interval.
const HOVER_FRAME: Duration = Duration::from_millis(33);

pub struct App {
    rx: Receiver<Snapshot>,
    pub ctl: SourceControl,
    pub snap: Snapshot,
    pub have_data: bool,
    pub hist: History,
    pub tab: Tab,
    prev_tab: Option<Tab>,
    pub paused: bool,
    zoom: f32,
    pub flow: flow::State,
    pub lat: latency::State,
    adv: advanced::State,
    sys: system::State,
    sessions: sessions::State,
    pub backend: String,
    pub interval_ms: f32,
    last_rx: Option<Instant>,
    /// Recent `self_cpu_percent` samples (time, value) for the 10 s average in the status bar.
    self_cpu: VecDeque<(Instant, f32)>,
    bench: Option<Bench>,
    prof: Prof,
    start: Instant,
    pub now: f64,
    /// `RA_IGNORE_POINTER`, read once at startup.
    ignore_pointer: bool,
    /// The current frame's input is pointer movement only (set by `raw_input_hook`).
    hover_only: bool,
    last_frame: Instant,
    /// Last target the user picked (persisted, re-sent on startup).
    target_pref: TargetSel,
    /// A report from the History page shown on the Report page instead of the latest one.
    viewed_report: Option<SessionReport>,
    /// A recording just finished and the user has not opened its report yet.
    report_ready: bool,
    was_recording: bool,
    /// Stutters seen since the recording started (for the overlay), and the newest counted time.
    rec_stutters: u32,
    rec_stutter_mark: f64,
    overlay: bool,
    overlay_pos: Option<egui::Pos2>,
    _hotkey: Option<hotkey::Handle>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, rx: Receiver<Snapshot>, ctl: SourceControl) -> Self {
        theme::apply(&cc.egui_ctx);
        let backend = cc
            .wgpu_render_state
            .as_ref()
            .map(|rs| {
                let i = rs.adapter.get_info();
                log::info!("wgpu adapter: {} ({:?}, {:?})", i.name, i.backend, i.device_type);
                format!("{:?} · {}", i.backend, i.name)
            })
            .unwrap_or_else(|| "unknown".into());
        let get = |k: &str| cc.storage.and_then(|s| s.get_string(k));
        let zoom = get("zoom").and_then(|z| z.parse::<f32>().ok()).filter(|z| (0.5..=3.0).contains(z)).unwrap_or(1.0);
        if (zoom - 1.0).abs() > f32::EPSILON {
            cc.egui_ctx.set_zoom_factor(zoom);
        }
        // Debug aid: RA_TAB=report|system|history|advanced opens that page first (read once).
        let tab = std::env::var("RA_TAB").ok().and_then(|v| Tab::from_key(&v)).or_else(|| get("tab").and_then(|v| Tab::from_key(&v))).unwrap_or(Tab::Game);
        let target_pref = get("game_target").map(|v| target_from_pref(&v)).unwrap_or_default();
        // Re-send the remembered target so the source follows it from the first snapshot on.
        ctl.send(UiCommand::SetTarget(target_pref.clone()));
        let overlay = get("overlay").is_some_and(|v| v == "1");
        let overlay_pos = get("overlay_pos").and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some(egui::pos2(x.parse().ok()?, y.parse().ok()?))
        });
        let hotkey = hotkey::start(ctl.sender());
        Self {
            rx,
            ctl,
            snap: Snapshot::default(),
            have_data: false,
            hist: History::default(),
            tab,
            prev_tab: None,
            paused: false,
            zoom,
            flow: flow::State::default(),
            lat: latency::State::default(),
            adv: advanced::State::from_pref(get("adv_sub").as_deref()),
            sys: system::State::default(),
            sessions: sessions::State::default(),
            backend,
            interval_ms: 500.0,
            last_rx: None,
            self_cpu: VecDeque::new(),
            bench: Bench::from_env(),
            prof: Prof::default(),
            start: Instant::now(),
            now: 0.0,
            ignore_pointer: std::env::var_os("RA_IGNORE_POINTER").is_some(),
            hover_only: false,
            last_frame: Instant::now(),
            target_pref,
            viewed_report: None,
            report_ready: false,
            was_recording: false,
            rec_stutters: 0,
            rec_stutter_mark: f64::NEG_INFINITY,
            overlay,
            overlay_pos,
            _hotkey: hotkey,
        }
    }

    fn ingest(&mut self) {
        while let Ok(s) = self.rx.try_recv() {
            if self.paused {
                continue;
            }
            let now = Instant::now();
            if let Some(l) = self.last_rx {
                let dt = (now - l).as_secs_f32() * 1000.0;
                self.interval_ms = self.interval_ms * 0.8 + dt * 0.2;
            }
            self.last_rx = Some(now);
            self.self_cpu.push_back((now, s.self_cpu_percent));
            while self.self_cpu.front().is_some_and(|(t, _)| now.duration_since(*t) > SELF_CPU_WINDOW) {
                self.self_cpu.pop_front();
            }
            self.now = (now - self.start).as_secs_f64();
            self.track_recording(&s);
            self.hist.push(self.now, &s);
            self.snap = s;
            self.have_data = true;
        }
    }

    /// Recording transitions, the "report ready" hint and the stutter counter of the overlay.
    fn track_recording(&mut self, s: &Snapshot) {
        let rec = matches!(s.game.recording, RecordingState::Recording { .. });
        let newest = s.game.analysis.as_ref().and_then(|a| a.frames.stutters.iter().map(|x| x.at_secs).reduce(f64::max));
        if rec && !self.was_recording {
            self.rec_stutters = 0;
            self.rec_stutter_mark = newest.unwrap_or(f64::NEG_INFINITY);
            self.report_ready = false;
            self.viewed_report = None;
        } else if rec && let Some(a) = &s.game.analysis {
            let mark = self.rec_stutter_mark;
            self.rec_stutters += a.frames.stutters.iter().filter(|x| x.at_secs > mark).count() as u32;
            if let Some(n) = newest {
                self.rec_stutter_mark = self.rec_stutter_mark.max(n);
            }
        }
        if self.was_recording && !rec && s.game.last_report.is_some() {
            self.report_ready = true;
        }
        self.was_recording = rec;
    }

    /// Average of the self-CPU samples of the last [`SELF_CPU_WINDOW`] (falls back to the latest).
    pub fn self_cpu_avg(&self) -> f32 {
        if self.self_cpu.is_empty() {
            return self.snap.self_cpu_percent;
        }
        self.self_cpu.iter().map(|s| s.1).sum::<f32>() / self.self_cpu.len() as f32
    }

    pub fn set_paused(&mut self, p: bool) {
        self.paused = p;
        self.ctl.send(UiCommand::SetPaused(p));
    }

    pub fn is_recording(&self) -> bool {
        matches!(self.snap.game.recording, RecordingState::Recording { .. })
    }

    pub fn set_target(&mut self, sel: TargetSel) {
        self.target_pref = sel.clone();
        self.ctl.send(UiCommand::SetTarget(sel));
    }

    pub fn set_recording(&mut self, start: bool) {
        if start && self.paused {
            self.set_paused(false); // nothing is sampled (or recorded) while paused
        }
        self.ctl.send(if start { UiCommand::StartRecording } else { UiCommand::StopRecording });
    }

    /// Show the newest finished report (or `r`, from the History page) on the Report page.
    pub fn open_report(&mut self, r: Option<SessionReport>) {
        self.viewed_report = r;
        self.report_ready = false;
        self.tab = Tab::Report;
    }
}

/// Debug aid: `RA_BENCH=<settle_s>,<measure_s>` walks Game, Advanced, My system and Game again
/// (the last one with a simulated pointer), logging `bench: begin <name>` / `bench: end <name>` at
/// info level so an external script can read the process CPU time between them.
/// `RA_IGNORE_POINTER=1` drops real pointer input (so the user's mouse cannot disturb a measurement).
struct Bench {
    start: Instant,
    settle: f64,
    measure: f64,
    seg: usize,
    phase: u8,
    hover: bool,
    injected: bool,
}

const BENCH_SEGMENTS: [(&str, Tab, bool); 4] = [
    ("game", Tab::Game, false),
    ("advanced", Tab::Advanced, false),
    ("system", Tab::System, false),
    ("game+hover", Tab::Game, true),
];

impl Bench {
    fn from_env() -> Option<Bench> {
        let v = std::env::var("RA_BENCH").ok()?;
        let mut it = v.split(',').filter_map(|x| x.trim().parse::<f64>().ok());
        let settle = it.next().unwrap_or(6.0);
        let measure = it.next().unwrap_or(15.0);
        Some(Bench { start: Instant::now(), settle, measure, seg: 0, phase: 0, hover: false, injected: false })
    }

    /// Returns the tab to show now, or None once finished.
    fn step(&mut self) -> Option<Tab> {
        let el = self.start.elapsed().as_secs_f64();
        let per = self.settle + self.measure;
        let seg = (el / per) as usize;
        if seg >= BENCH_SEGMENTS.len() {
            if self.phase != 3 {
                if self.phase == 1 {
                    log::info!("bench: end {}", BENCH_SEGMENTS[self.seg].0);
                }
                self.phase = 3;
                log::info!("bench: done");
            }
            return None;
        }
        if seg != self.seg {
            if self.phase == 1 {
                log::info!("bench: end {}", BENCH_SEGMENTS[self.seg].0);
            }
            self.seg = seg;
            self.phase = 0;
        }
        let (name, tab, hover) = BENCH_SEGMENTS[seg];
        self.hover = hover;
        let in_seg = el - seg as f64 * per;
        if self.phase == 0 && in_seg >= self.settle {
            self.phase = 1;
            log::info!("bench: begin {name}");
        } else if self.phase == 1 && in_seg >= per - 0.05 {
            self.phase = 2;
            log::info!("bench: end {name}");
        }
        Some(tab)
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.ignore_pointer {
            raw.events.retain(|e| {
                !matches!(e, egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. } | egui::Event::MouseWheel { .. } | egui::Event::PointerGone)
            });
        }
        if let Some(b) = self.bench.as_mut().filter(|b| b.hover && !b.injected) {
            b.injected = true;
            // Simulated pointer over the verdict card (debug only; window-size dependent).
            raw.events.push(egui::Event::PointerMoved(egui::pos2(700.0, 250.0)));
        }
        // Hover-only frame: input is pointer movement alone, no snapshot waits and no drag / resize
        // (pointer button held) is in progress. Such frames are coalesced to ~30 fps in `ui`.
        self.hover_only = !raw.events.is_empty()
            && raw.events.iter().all(|e| matches!(e, egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_)))
            && self.rx.is_empty()
            && !ctx.input(|i| i.pointer.any_down());
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // The compact overlay is a transparent window; the main window paints its own background.
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let t0 = Instant::now();
        let ctx = ui.ctx().clone();
        if log::log_enabled!(log::Level::Trace) {
            log::trace!("frame {} pass {} idx {} causes: {:?}", ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr(), ctx.current_pass_index(), ctx.repaint_causes());
        }
        self.ui_inner(ui);
        self.prof.record(t0.elapsed(), ctx.cumulative_pass_nr(), ctx.cumulative_frame_nr());
        // Final pass of a hover-only frame: sleep out the rest of the 33 ms slot. The event loop is
        // blocked meanwhile, so further pointer events pile up and are delivered as one frame.
        if self.hover_only
            && !ctx.will_discard()
            && let Some(rest) = HOVER_FRAME.checked_sub(self.last_frame.elapsed())
        {
            std::thread::sleep(rest);
        }
        if !ctx.will_discard() {
            self.last_frame = t0;
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string("tab", self.tab.key().to_string());
        storage.set_string("zoom", self.zoom.to_string());
        storage.set_string("game_target", target_to_pref(&self.target_pref));
        storage.set_string("overlay", (self.overlay as u8).to_string());
        if let Some(p) = self.overlay_pos {
            storage.set_string("overlay_pos", format!("{:.0},{:.0}", p.x, p.y));
        }
        storage.set_string("adv_sub", self.adv.to_pref().to_string());
    }

    /// Let the source save a running recording before the process ends. The source closes the
    /// snapshot channel when it is done; draining it meanwhile keeps its sends from blocking.
    fn on_exit(&mut self) {
        self.ctl.send(UiCommand::Shutdown);
        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        loop {
            match self.rx.recv_deadline(deadline) {
                Ok(_) => {}
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    log::warn!("the data source did not stop in time");
                    break;
                }
            }
        }
    }
}

/// Frame-time instrumentation, reported through `log::debug!` every 5 s (RUST_LOG=app=debug).
#[derive(Default)]
struct Prof {
    frames: u32,
    total: Duration,
    max: Duration,
    since: Option<Instant>,
    /// (cumulative pass, cumulative frame) numbers when the window started.
    nrs: Option<(u64, u64)>,
}

impl Prof {
    fn record(&mut self, d: Duration, pass_nr: u64, frame_nr: u64) {
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        let (p0, f0) = *self.nrs.get_or_insert((pass_nr, frame_nr));
        let since = *self.since.get_or_insert_with(Instant::now);
        self.frames += 1;
        self.total += d;
        self.max = self.max.max(d);
        if since.elapsed() >= Duration::from_secs(5) {
            let secs = since.elapsed().as_secs_f64();
            log::debug!(
                "ui: {:.1} frames/s, {:.2} ms/frame avg, {:.2} ms max, {:.2}% of one core in ui(), {} passes / {} frames",
                self.frames as f64 / secs,
                self.total.as_secs_f64() * 1000.0 / self.frames as f64,
                self.max.as_secs_f64() * 1000.0,
                self.total.as_secs_f64() / secs * 100.0,
                pass_nr.saturating_sub(p0),
                frame_nr.saturating_sub(f0)
            );
            *self = Prof { since: Some(Instant::now()), nrs: Some((pass_nr, frame_nr)), ..Default::default() };
        }
    }
}


impl App {
    /// Every shortcut goes through `consume_key`, so a key is handled once (a focused button no
    /// longer also reacts to Space).
    fn keyboard(&mut self, ctx: &egui::Context) {
        let consume = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        if consume(Modifiers::NONE, Key::F9) {
            self.ctl.send(UiCommand::CyclePmcStatus);
        }
        if consume(Modifiers::NONE, Key::F10) {
            self.ctl.send(UiCommand::ToggleCongested);
        }
        if consume(Modifiers::NONE, Key::F11) {
            crate::mock::cycle_scenario();
        }
        // Esc also closes open menus / popups; leave it to them then.
        if !ctx.any_popup_open() && consume(Modifiers::NONE, Key::Escape) {
            if self.viewed_report.is_some() {
                self.viewed_report = None;
            } else if self.tab != Tab::Game {
                self.tab = Tab::Game;
            }
        }
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        for (i, t) in Tab::ALL.into_iter().enumerate() {
            let k = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5][i];
            if consume(Modifiers::NONE, k) {
                self.tab = t;
            }
        }
        if consume(Modifiers::NONE, Key::Space) {
            let p = !self.paused;
            self.set_paused(p);
        }
    }

    fn ui_inner(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.ingest();
        if let Some(b) = self.bench.as_mut()
            && let Some(t) = b.step()
        {
            self.tab = t;
        }
        self.zoom = ctx.zoom_factor();
        self.keyboard(&ctx);
        if self.prev_tab != Some(self.tab) {
            self.prev_tab = Some(self.tab);
            if self.tab == Tab::History {
                self.sessions.refresh();
            }
        }

        let bar = Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(10, 6));
        Panel::top("topbar").frame(bar).show_separator_line(true).show(ui, |ui| topbar::show(ui, self));
        Panel::bottom("statusbar")
            .frame(Frame::new().fill(theme::BG).inner_margin(Margin::symmetric(10, 3)))
            .show(ui, |ui| statusbar::show(ui, self));

        egui::CentralPanel::default().frame(Frame::new().fill(theme::BG).inner_margin(Margin::same(8))).show(ui, |ui| {
            if !self.have_data {
                ui.label(theme::dim("Waiting for first snapshot..."));
                return;
            }
            match self.tab {
                Tab::Game => game::show(ui, self),
                Tab::Report => report::show(ui, self),
                Tab::System => system::show(ui, self),
                Tab::History => sessions::show(ui, self),
                Tab::Advanced => advanced::show(ui, self),
            }
        });

        if self.overlay {
            overlay::show(&ctx, self);
        }

        // Animation only on Advanced > Data flow; everything else repaints on new data (source wakes us).
        if self.tab == Tab::Advanced && self.adv.animating() && !self.flow.reduced_motion && !self.paused {
            // 30 fps: the particles are dt-driven and slow (phase 0.22/s); 60 fps doubled the
            // render + present cost (about 12% of a core) for no visible gain.
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}
