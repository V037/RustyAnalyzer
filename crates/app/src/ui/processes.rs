//! Sortable, searchable process table with inline bandwidth bars and 60 s sparklines.

use egui::{Align, Align2, FontId, Layout, Rect, RichText, Sense, Shape, Stroke, Vec2, pos2};
use egui_extras::{Column, TableBuilder, TableRow};
use model::{BottleneckKind, Confidence, PmcStatus, ProcKey, ProcessRow, Snapshot};

use super::theme::*;
use super::{History, SPARK_SECS, pmc_reason};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Col {
    Name,
    Pid,
    Ws,
    Private,
    Bw,
    Miss,
    Mpki,
    Ipc,
    Cpu,
    Bottleneck,
    Exposure,
}

pub struct State {
    search: String,
    sort: Col,
    desc: bool,
    order: Vec<usize>,
    /// What `order` / `max_bw` were computed for; recomputed only when it changes.
    cache_key: Option<(std::time::SystemTime, Col, bool, String)>,
    max_bw: f64,
}

impl Default for State {
    fn default() -> Self {
        Self { search: String::new(), sort: Col::Bw, desc: true, order: Vec::new(), cache_key: None, max_bw: 1.0 }
    }
}

fn key_of(r: &ProcessRow, c: Col) -> f64 {
    let none = -1.0;
    match c {
        Col::Name => 0.0,
        Col::Pid => r.mem.key.pid as f64,
        Col::Ws => r.mem.working_set as f64,
        Col::Private => r.mem.private_bytes as f64,
        Col::Bw => r.est_bytes_per_sec.unwrap_or(none),
        Col::Miss => r.pmc.and_then(|p| p.llc_miss_ratio()).unwrap_or(none),
        Col::Mpki => r.pmc.and_then(|p| p.mpki()).unwrap_or(none),
        Col::Ipc => r.pmc.and_then(|p| p.ipc()).unwrap_or(none),
        Col::Bottleneck => r.bottleneck.as_ref().map_or(none, |b| kind_rank(b.kind) as f64 + 0.1 * b.confidence as u8 as f64),
        Col::Exposure => r.bottleneck.as_ref().map_or(none, |b| b.dram_exposure),
        Col::Cpu => r.mem.cpu_percent as f64, // sort order is unaffected by the per-core -> machine scaling
    }
}

/// Neutral dusty mauve, distinct from VIOLET (streaming) and DIM (no verdict).
const MIXED: egui::Color32 = egui::Color32::from_rgb(0xC4, 0x8B, 0xB7);

fn kind_rank(k: BottleneckKind) -> u8 {
    match k {
        BottleneckKind::InsufficientData => 0,
        BottleneckKind::Compute => 1,
        BottleneckKind::L3Latency => 2,
        BottleneckKind::DramLatency => 3,
        BottleneckKind::DramStreaming => 4,
        BottleneckKind::DramBandwidth => 5,
        BottleneckKind::Mixed => 6,
    }
}

fn kind_style(k: BottleneckKind) -> (&'static str, &'static str, egui::Color32) {
    match k {
        BottleneckKind::InsufficientData => ("no verdict", "Insufficient data", DIM),
        BottleneckKind::Compute => ("compute", "Compute-bound (memory is not the limit)", GREEN),
        BottleneckKind::L3Latency => ("L3 latency", "L3 latency", CYAN),
        BottleneckKind::DramLatency => ("DRAM latency", "DRAM latency (few overlapping misses)", AMBER),
        BottleneckKind::DramStreaming => ("DRAM streaming", "DRAM streaming (overlapping misses, system not saturated)", VIOLET),
        BottleneckKind::DramBandwidth => ("DRAM bandwidth", "DRAM bandwidth (system near its ceiling)", RED),
        BottleneckKind::Mixed => ("Mixed", "Mixed / moderate memory (neither clearly core- nor memory-bound)", MIXED),
    }
}

/// Candidate verdict text ("DRAM latency 1/3") when hysteresis is holding the shown verdict.
fn held_candidate(b: &model::BottleneckInfo) -> Option<&str> {
    let i = b.reason.find("[candidate: ")?;
    let rest = &b.reason[i + "[candidate: ".len()..];
    Some(rest.split(']').next().unwrap_or(rest))
}

/// Coloured chip with a 3-dot confidence meter. Returns the response for tooltips.
fn bottleneck_chip(ui: &mut egui::Ui, r: &ProcessRow) -> Option<egui::Response> {
    let b = r.bottleneck.as_ref()?;
    let (short, _, base) = kind_style(b.kind);
    // Slightly faded while hysteresis holds this verdict against a different candidate.
    let color = if held_candidate(b).is_some() { with_alpha(base, 150) } else { base };
    let galley = ui.painter().layout_no_wrap(short.to_string(), FontId::proportional(12.0), color);
    let size = Vec2::new(galley.size().x + 12.0 + 24.0, 16.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 8.0, with_alpha(color, 28));
    p.rect_stroke(rect, 8.0, Stroke::new(1.0, with_alpha(color, 150)), egui::StrokeKind::Inside);
    p.galley(rect.left_center() + Vec2::new(7.0, -galley.size().y / 2.0), galley, color);
    let n = match b.confidence {
        Confidence::Low => 1,
        Confidence::Medium => 2,
        Confidence::High => 3,
    };
    for i in 0..3 {
        let c = if i < n { color } else { with_alpha(color, 50) };
        p.circle_filled(pos2(rect.right() - 20.0 + i as f32 * 6.5, rect.center().y), 2.2, c);
    }
    Some(resp)
}

fn bottleneck_tip(ui: &mut egui::Ui, r: &ProcessRow) {
    let Some(b) = &r.bottleneck else { return };
    let (_, long, color) = kind_style(b.kind);
    ui.label(RichText::new(format!("Likely: {long}")).color(color).strong());
    ui.label(dim(format!("confidence {:?} (heuristic estimate, not a measurement)", b.confidence)));
    if let Some(c) = held_candidate(b) {
        ui.label(RichText::new(format!("Held by hysteresis; candidate: {c} (a near-threshold change needs 3 consecutive updates)")).color(AMBER).size(12.0));
    }
    ui.add_space(2.0);
    ui.label(mono(format!("DRAM exposure {:.2} (est., counts prefetches, upper bound on traffic overlap)", b.dram_exposure)));
    ui.label(mono(format!("<= {:.0}% of cycles stalled on DRAM (bounded by IPC)", b.dram_stall_bound * 100.0)));
    ui.label(mono(format!("DRAM latency used: {:.0} ns (idle baseline / curve-expected; loaded median only when congested)", b.dram_ns_used)));
    ui.label(mono(format!("L3 exposure {:.2} (upper bound)", b.l3_exposure)));
    ui.add_space(2.0);
    ui.label(dim("rule that fired:"));
    ui.label(&b.reason);
}

pub fn show(ui: &mut egui::Ui, st: &mut State, snap: &Snapshot, hist: &History, now: f64, selected: &mut Option<ProcKey>) {
    let ncpu = snap.logical_cpus.max(1) as f32;
    let running = snap.pmc_status == PmcStatus::Running;
    let reason = pmc_reason(&snap.pmc_status);
    // Bottleneck verdicts need both PMC counters and the latency probe.
    let bn_reason: Option<String> = reason
        .clone()
        .map(|r| format!("needs hardware counters: {r}"))
        .or_else(|| snap.latency.is_none().then(|| "latency probe has no data yet".to_string()));

    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut st.search).hint_text("Search name or PID").desired_width(220.0));
        if !st.search.is_empty() && ui.small_button("x").clicked() {
            st.search.clear();
        }
        if let Some(r) = &reason {
            ui.label(RichText::new(format!("PMC columns greyed: {r}")).color(AMBER).size(12.0));
        }
    });
    ui.add_space(4.0);

    // Filter + sort (indices only), recomputed only for a new snapshot or a changed sort/search.
    let procs = &snap.processes;
    let needle = st.search.trim().to_ascii_lowercase();
    let key = (snap.taken_at, st.sort, st.desc, needle);
    if st.cache_key.as_ref() != Some(&key) {
        let (_, sort, desc, needle) = &key;
        let (sort, desc) = (*sort, *desc);
        let mut order = std::mem::take(&mut st.order);
        order.clear();
        for (i, r) in procs.iter().enumerate() {
            if needle.is_empty() || r.mem.name.to_ascii_lowercase().contains(needle.as_str()) || r.mem.key.pid.to_string().starts_with(needle.as_str()) {
                order.push(i);
            }
        }
        if sort == Col::Name {
            // Lowercase each name once instead of twice per comparison.
            order.sort_by_cached_key(|&i| procs[i].mem.name.to_ascii_lowercase());
            if desc {
                order.reverse();
            }
        } else {
            order.sort_by(|&a, &b| {
                let o = key_of(&procs[a], sort).partial_cmp(&key_of(&procs[b], sort)).unwrap_or(std::cmp::Ordering::Equal);
                if desc { o.reverse() } else { o }
            });
        }
        st.max_bw = procs.iter().filter_map(|r| r.est_bytes_per_sec).fold(1.0f64, f64::max);
        st.order = order;
        st.cache_key = Some(key);
    }
    let order = std::mem::take(&mut st.order);
    let max_bw = st.max_bw;

    let avail_h = ui.available_height() - 20.0;
    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .sense(Sense::click())
        .max_scroll_height(avail_h)
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::initial(118.0).at_least(80.0).clip(true))
        .column(Column::exact(50.0))
        .column(Column::initial(74.0).at_least(60.0))
        .column(Column::initial(74.0).at_least(60.0))
        .column(Column::initial(104.0).at_least(90.0))
        .column(Column::initial(72.0).at_least(56.0))
        .column(Column::initial(56.0).at_least(44.0))
        .column(Column::initial(46.0).at_least(40.0))
        .column(Column::initial(52.0).at_least(44.0))
        .column(Column::initial(128.0).at_least(110.0))
        .column(Column::initial(60.0).at_least(50.0))
        .column(Column::remainder().at_least(60.0))
        .header(26.0, |mut h| {
            let rt = reason.as_deref();
            hdr(&mut h, st, Col::Name, "Name", false, None, "Process image name (exact).");
            hdr(&mut h, st, Col::Pid, "PID", false, None, "Process ID (exact).");
            hdr(&mut h, st, Col::Ws, "Working set", false, None, "Physical memory currently resident for this process (exact).");
            hdr(&mut h, st, Col::Private, "Private", false, None, "Private (committed, non-shared) bytes (exact).");
            hdr(&mut h, st, Col::Bw, "DRAM MB/s", true, rt, "Estimated DRAM read traffic = LLC misses x 64 B.\nLLC fill traffic: demand reads, RFO stores, L2 prefetch.\nExcludes writebacks, non-temporal stores and DMA.");
            hdr(&mut h, st, Col::Miss, "LLC miss %", false, rt, "LLC misses / LLC references. Exact counter values, attributed at context switches and profile ticks.");
            hdr(&mut h, st, Col::Mpki, "MPKI", false, rt, "LLC misses per 1000 retired instructions. High = memory-bound code. Exact counters.");
            hdr(&mut h, st, Col::Ipc, "IPC", false, rt, "Instructions retired per core cycle. Low IPC with high MPKI = stalled on DRAM. Exact counters.");
            hdr(&mut h, st, Col::Cpu, "CPU %", false, None, "CPU time as percent of one logical core (can exceed 100 for multi-threaded processes).");
            let bt = bn_reason.as_deref();
            hdr(&mut h, st, Col::Bottleneck, "Bottleneck", true, bt, "Likely limiting resource: compute, L3 latency, DRAM latency, DRAM streaming, DRAM bandwidth or Mixed.
Heuristic from LLC misses/refs, cycles, IPC, loaded DRAM latency and system saturation. Dots = confidence.");
            hdr(&mut h, st, Col::Exposure, "DRAM exp.", true, bt, "Fraction of cycles that would stall on DRAM if no misses overlapped:
misses/s x DRAM ns (idle baseline or curve-expected; loaded median only when congested) / (cycles/s / GHz).
An estimate that counts prefetches: an upper bound on traffic overlap, not on real stalls (see the tooltip's IPC-bounded stall %).
>= 1.2 with misses overlapping = streaming; >= 0.4 with IPC < 0.7 = latency-bound.");
            h.col(|ui| {
                let t = RichText::new("60 s DRAM est.").size(12.5).color(if running { TEXT } else { DIM });
                let r = ui.label(t);
                if let Some(why) = rt {
                    r.on_hover_text(format!("Unavailable: {why}"));
                } else {
                    r.on_hover_text("Estimated DRAM bandwidth over the last 60 seconds.");
                }
            });
        })
        .body(|body| {
            body.rows(20.0, order.len(), |mut row| {
                let r = &procs[order[row.index()]];
                let key = r.mem.key;
                row.set_selected(*selected == Some(key));
                row.col(|ui| {
                    ui.label(&r.mem.name).on_hover_text(r.mem.exe_path.as_deref().unwrap_or(""));
                });
                // Plain numeric cells are painted straight into the cell rect (no Label widget, no
                // right-to-left sub-layout): about 10 of these per row per frame.
                row.col(|ui| cell_num(ui, r.mem.key.pid.to_string(), TEXT));
                row.col(|ui| cell_num(ui, fmt_bytes(r.mem.working_set), TEXT));
                row.col(|ui| cell_num(ui, fmt_bytes(r.mem.private_bytes), TEXT));
                // Bandwidth with inline bar.
                row.col(|ui| match (running, r.est_bytes_per_sec) {
                    (true, Some(bw)) => {
                        let full = ui.max_rect();
                        let rect = Rect::from_center_size(full.center(), Vec2::new(full.width(), 16.0));
                        let u = (bw / max_bw).clamp(0.0, 1.0) as f32;
                        let bar = Rect::from_min_size(rect.min, Vec2::new(rect.width() * u, rect.height()));
                        ui.painter().rect_filled(bar, 2.0, with_alpha(heat(u.sqrt()), 90));
                        ui.painter().text(rect.right_center() - Vec2::new(3.0, 0.0), Align2::RIGHT_CENTER, format!("{:.1}", bw / 1e6), FontId::monospace(12.0), TEXT);
                    }
                    _ => cell_num(ui, "—".into(), DIM),
                });
                let pm = r.pmc.filter(|_| running);
                row.col(|ui| match pm.and_then(|p| p.llc_miss_ratio()) {
                    Some(v) => cell_num(ui, format!("{:.1}", v * 100.0), TEXT),
                    None => cell_num(ui, "—".into(), DIM),
                });
                row.col(|ui| match pm.and_then(|p| p.mpki()) {
                    Some(v) => cell_num(ui, format!("{v:.2}"), heat_text(v / 30.0)),
                    None => cell_num(ui, "—".into(), DIM),
                });
                row.col(|ui| match pm.and_then(|p| p.ipc()) {
                    Some(v) => cell_num(ui, format!("{v:.2}"), TEXT),
                    None => cell_num(ui, "—".into(), DIM),
                });
                // cpu_percent is per-core; show percent of the whole machine like Task Manager.
                row.col(|ui| cell_num(ui, format!("{:.1}", r.mem.cpu_percent / ncpu), TEXT));
                row.col(|ui| {
                    let chip = if running { bottleneck_chip(ui, r) } else { None };
                    match chip {
                        Some(resp) => {
                            resp.on_hover_ui(|ui| bottleneck_tip(ui, r));
                        }
                        None => {
                            ui.label(dim("—")).on_hover_text(bn_reason.as_deref().unwrap_or("no verdict for this process"));
                        }
                    }
                });
                row.col(|ui| match r.bottleneck.as_ref().filter(|_| running) {
                    Some(b) => cell_num(ui, format!("{:.2}", b.dram_exposure), heat_text(b.dram_exposure / 2.0)),
                    None => cell_num(ui, "—".into(), DIM),
                });
                row.col(|ui| {
                    if let (true, Some(series)) = (running, hist.per_proc.get(&key)) {
                        let full = ui.max_rect();
                        let rect = Rect::from_center_size(full.center(), Vec2::new(full.width(), 16.0));
                        sparkline(ui, rect, series, now);
                    }
                });
                if row.response().clicked() {
                    *selected = if *selected == Some(key) { None } else { Some(key) };
                }
            });
        });
    st.order = order;
}

fn heat_text(t: f64) -> egui::Color32 {
    if t < 0.33 { TEXT } else { heat(t as f32) }
}

/// Right-aligned monospace number painted into the cell rect (cheap: no widget, no layout pass).
fn cell_num(ui: &mut egui::Ui, s: String, color: egui::Color32) {
    let rect = ui.max_rect();
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    ui.painter().text(rect.right_center() - Vec2::new(ui.spacing().item_spacing.x * 0.5, 0.0), Align2::RIGHT_CENTER, s, font, color);
}

#[allow(clippy::too_many_arguments)]
fn hdr(h: &mut TableRow<'_, '_>, st: &mut State, col: Col, label: &str, est: bool, grey: Option<&str>, tip: &str) {
    h.col(|ui| {
        let active = st.sort == col;
        let arrow = if !active { "" } else if st.desc { " v" } else { " ^" };
        let color = if grey.is_some() { DIM } else if active { CYAN } else { TEXT };
        let text = RichText::new(format!("{label}{arrow}")).strong().size(12.5).color(color);
        let mut resp = ui.add(egui::Label::new(text).sense(Sense::click()));
        if est {
            ui.label(est_badge());
        }
        let tip = match grey {
            Some(why) => format!("{tip}\n\nUnavailable: {why}"),
            None => tip.to_string(),
        };
        resp = resp.on_hover_text(tip);
        if resp.clicked() {
            if st.sort == col {
                st.desc = !st.desc;
            } else {
                st.sort = col;
                st.desc = col != Col::Name;
            }
        }
    });
}

fn sparkline(ui: &egui::Ui, rect: Rect, series: &super::ProcSeries, now: f64) {
    let t0 = now - SPARK_SECS;
    let mut max = 1e6f32;
    for &(t, v) in series.samples.iter().rev() {
        if t < t0 {
            break;
        }
        max = max.max(v);
    }
    let mut pts: Vec<egui::Pos2> = Vec::with_capacity(130);
    for &(t, v) in series.samples.iter().filter(|s| s.0 >= t0) {
        let x = rect.left() + ((t - t0) / SPARK_SECS) as f32 * rect.width();
        let y = rect.bottom() - 1.0 - (v / max) * (rect.height() - 2.0);
        pts.push(pos2(x, y));
    }
    if pts.len() < 2 {
        return;
    }
    let last = series.samples.back().map(|s| s.1).unwrap_or(0.0);
    ui.painter().add(Shape::line(pts, Stroke::new(1.2, heat((last / 4.0e9).sqrt().min(1.0)))));
}
