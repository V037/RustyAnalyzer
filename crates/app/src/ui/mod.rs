//! UI root: owns the latest snapshot, the 5 minute history and per-tab state.

mod board;
mod detail;
mod flow;
mod history;
mod latency;
mod processes;
mod roofline;
mod statusbar;
mod theme;
mod topbar;
mod verdict;

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::Receiver;
use egui::{Frame, Key, Margin, Modifiers, Panel, RichText};
use model::{MemTotals, PmcStatus, ProcKey, Snapshot};

use crate::source::{SourceControl, UiCommand};

/// History window kept for plots and sparklines.
pub const HISTORY_SECS: f64 = 300.0;
/// Window of the self-CPU readout in the top bar.
pub const SELF_CPU_WINDOW: Duration = Duration::from_secs(10);
/// Sparkline window in the process table.
pub const SPARK_SECS: f64 = 60.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Processes,
    DataFlow,
    Latency,
    Roofline,
    History,
}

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

impl Tab {
    const ALL: [Tab; 5] = [Tab::Processes, Tab::DataFlow, Tab::Latency, Tab::Roofline, Tab::History];

    fn key(self) -> &'static str {
        match self {
            Tab::Processes => "processes",
            Tab::DataFlow => "flow",
            Tab::Latency => "latency",
            Tab::Roofline => "roofline",
            Tab::History => "history",
        }
    }

    fn from_key(s: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|t| t.key() == s)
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
    pub paused: bool,
    pub selected: Option<ProcKey>,
    pub procs: processes::State,
    detail: detail::State,
    pub show_board: bool,
    zoom: f32,
    pub flow: flow::State,
    pub lat: latency::State,
    pub backend: String,
    pub interval_ms: f32,
    last_rx: Option<Instant>,
    /// Recent `self_cpu_percent` samples (time, value) for the 10 s average in the top bar.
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
        // Debug aid: RA_TAB=flow|latency|roofline|history opens that tab first (read once).
        let tab = std::env::var("RA_TAB").ok().and_then(|v| Tab::from_key(&v)).or_else(|| get("tab").and_then(|v| Tab::from_key(&v))).unwrap_or(Tab::Processes);
        Self {
            rx,
            ctl,
            snap: Snapshot::default(),
            have_data: false,
            hist: History::default(),
            tab,
            paused: false,
            selected: None,
            procs: get("processes").map_or_else(processes::State::default, |p| processes::State::from_prefs(&p)),
            detail: detail::State::default(),
            show_board: get("show_board").is_none_or(|v| v != "0"),
            zoom,
            flow: flow::State::default(),
            lat: latency::State::default(),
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
            self.hist.push(self.now, &s);
            self.snap = s;
            self.have_data = true;
        }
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
}

/// Debug aid: `RA_BENCH=<settle_s>,<measure_s>` walks Processes, Latency, Data flow and Processes
/// again (the last one with a simulated pointer over the first Bottleneck chip), logging
/// `bench: begin <name>` / `bench: end <name>` at info level so an external script can read the
/// process CPU time between them. `RA_IGNORE_POINTER=1` drops real pointer input (so the user's
/// mouse cannot disturb a measurement).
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
    ("processes", Tab::Processes, false),
    ("latency", Tab::Latency, false),
    ("flow", Tab::DataFlow, false),
    ("processes+hover", Tab::Processes, true),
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
            // Simulated pointer over the first row's Bottleneck chip (debug only; window-size dependent).
            raw.events.push(egui::Event::PointerMoved(egui::pos2(1081.0, 226.0)));
        }
        // Hover-only frame: input is pointer movement alone, no snapshot waits and no drag / resize
        // (pointer button held) is in progress. Such frames are coalesced to ~30 fps in `ui`.
        self.hover_only = !raw.events.is_empty()
            && raw.events.iter().all(|e| matches!(e, egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_)))
            && self.rx.is_empty()
            && !ctx.input(|i| i.pointer.any_down());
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
        storage.set_string("show_board", (self.show_board as u8).to_string());
        storage.set_string("zoom", self.zoom.to_string());
        storage.set_string("processes", self.procs.to_prefs());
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
        if consume(Modifiers::COMMAND, Key::F) {
            self.tab = Tab::Processes;
            self.procs.request_search_focus();
        }
        // Esc also closes open menus / popups; leave it to them then.
        if !ctx.any_popup_open() && consume(Modifiers::NONE, Key::Escape) {
            let search_focused = ctx.memory(|m| m.has_focus(processes::search_id()));
            let cleared = self.procs.clear_search();
            if search_focused {
                ctx.memory_mut(|m| m.surrender_focus(processes::search_id()));
            } else if !cleared {
                self.selected = None;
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
        if consume(Modifiers::NONE, Key::B) {
            self.show_board = !self.show_board;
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

        let bar = Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(10, 6));
        Panel::top("topbar").frame(bar).show_separator_line(true).show(ui, |ui| topbar::show(ui, self));
        Panel::bottom("statusbar")
            .frame(Frame::new().fill(theme::BG).inner_margin(Margin::symmetric(10, 3)))
            .show(ui, |ui| statusbar::show(ui, self));
        let mut board_open = self.show_board;
        Panel::left("board")
            .frame(Frame::new().fill(theme::PANEL).inner_margin(Margin::same(10)))
            .exact_size(310.0)
            .resizable(false)
            .show_collapsible(ui, &mut board_open, |ui| board::show(ui, self));
        if let Some(key) = self.selected {
            let mut close = false;
            Panel::right("detail")
                .frame(Frame::new().fill(theme::PANEL).inner_margin(Margin::same(10)))
                .default_size(340.0)
                .size_range(260.0..=640.0)
                .resizable(true)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        close = detail::show(ui, &mut self.detail, key, &self.snap, &self.hist, self.now);
                    });
                });
            if close {
                self.selected = None;
            }
        }

        egui::CentralPanel::default().frame(Frame::new().fill(theme::BG).inner_margin(Margin::same(8))).show(ui, |ui| {
            ui.horizontal(|ui| {
                for (tab, label) in [
                    (Tab::Processes, "Processes"),
                    (Tab::DataFlow, "Data flow"),
                    (Tab::Latency, "Latency"),
                    (Tab::Roofline, "Roofline"),
                    (Tab::History, "History"),
                ] {
                    let sel = self.tab == tab;
                    let text = if sel { RichText::new(label).color(theme::CYAN).strong() } else { RichText::new(label) };
                    if ui.selectable_label(sel, text).clicked() {
                        self.tab = tab;
                    }
                }
                if self.paused {
                    ui.label(RichText::new("PAUSED").color(theme::AMBER).strong());
                }
            });
            ui.add_space(4.0);
            if !self.have_data {
                ui.label(theme::dim("Waiting for first snapshot..."));
                return;
            }
            match self.tab {
                Tab::Processes => processes::show(ui, &mut self.procs, &self.snap, &self.hist, self.now, &mut self.selected),
                Tab::Latency => latency::show(ui, &mut self.lat, &self.snap, &self.hist, self.now, &self.ctl),
                Tab::DataFlow => flow::show(ui, &mut self.flow, &self.snap, self.selected),
                Tab::Roofline => roofline::show(ui, &self.snap, &mut self.selected),
                Tab::History => history::show(ui, &self.hist, self.now),
            }
        });

        // Animation only on the Data flow tab; everything else repaints on new data (source wakes us).
        if self.tab == Tab::DataFlow && !self.flow.reduced_motion && !self.paused {
            // 30 fps: the particles are dt-driven and slow (phase 0.22/s); 60 fps doubled the
            // render + present cost (about 12% of a core) for no visible gain.
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}
