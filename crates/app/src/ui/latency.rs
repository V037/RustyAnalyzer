//! Latency tab: cache/DRAM ladder, loaded DRAM latency history, bandwidth-vs-latency scatter over the
//! calibration curve, probe info and the "Measure ceiling" calibration control.

use egui::{Align2, FontId, RichText, Sense, Stroke, Vec2, pos2};
use egui_plot::{Corner, HLine, Legend, Line, LineStyle, MarkerShape, Plot, PlotPoints, Points, VLine};
use model::{CalibrationState, LatencySample, PmcStatus, Snapshot};

use super::theme::*;
use super::{HISTORY_SECS, History, pmc_reason};
use crate::source::{SourceControl, UiCommand};

#[derive(Default)]
pub struct State {
    /// "saturates RAM" confirmation modal is open.
    confirm: bool,
    /// When the saved ceiling was measured: `Some(None)` = looked, nothing found. Reset while not Done.
    measured: Option<Option<std::time::SystemTime>>,
}

fn time_fmt(v: f64) -> String {
    if v.abs() < 0.5 { "now".into() } else { format!("{v:.0}s") }
}

pub fn show(ui: &mut egui::Ui, st: &mut State, snap: &Snapshot, hist: &History, now: f64, ctl: &SourceControl) {
    if matches!(snap.calibration, CalibrationState::Done(_)) {
        if st.measured.is_none() {
            st.measured = Some(if ctl.is_mock { None } else { crate::persist::saved_at() });
        }
    } else {
        st.measured = None;
    }
    let Some(lat) = &snap.latency else {
        ui.add_space(8.0);
        ui.label(RichText::new("Latency probe has produced no data yet.").color(AMBER));
        ui.label(dim("The pointer-chase probe needs no admin rights; it reports after its first burst (a few seconds after start)."));
        calibration_box(ui, st, snap);
        confirm_modal(ui, st, ctl);
        return;
    };

    let avail = ui.available_height();
    let top_h = 232.0;
    let plot_h = (avail - top_h - 52.0).max(120.0);

    ui.columns(2, |cols| {
        // Left: ladder.
        cols[0].label(RichText::new("Latency ladder (log scale)").strong());
        ladder(&mut cols[0], lat, top_h - 28.0);
        // Right: probe info + calibration.
        probe_info(&mut cols[1], lat);
        cols[1].add_space(4.0);
        calibration_box(&mut cols[1], st, snap);
    });
    ui.add_space(6.0);

    ui.columns(2, |cols| {
        cols[0].horizontal(|ui| {
            ui.label(RichText::new("Loaded DRAM latency, last 5 min (ns)").strong());
            ui.label(dim("probe, load-to-use"));
        });
        history_plot(&mut cols[0], hist, now, plot_h);

        cols[1].horizontal(|ui| {
            ui.label(RichText::new("Bandwidth vs latency").strong());
            ui.label(est_badge());
            ui.label(dim("x: est. DRAM traffic, y: DRAM ns"));
        });
        if snap.pmc_status != PmcStatus::Running {
            let why = pmc_reason(&snap.pmc_status).unwrap_or_default();
            cols[1].label(RichText::new(format!("probe samples need PMC bandwidth: {why}")).color(AMBER).size(11.5));
        }
        scatter_plot(&mut cols[1], hist, snap, plot_h);
    });

    confirm_modal(ui, st, ctl);
}

// ---------------------------------------------------------------------------------------------

/// x position of `ns` on a log axis from 0.5 ns to 400 ns.
fn log_x(ns: f64, x0: f32, x1: f32) -> f32 {
    let (lo, hi) = (0.5f64.ln(), 400.0f64.ln());
    let f = ((ns.max(0.5).ln() - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
    x0 + (x1 - x0) * f
}

fn ladder(ui: &mut egui::Ui, lat: &LatencySample, h: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, BG);
    let (x0, x1) = (rect.left() + 56.0, rect.right() - 150.0);
    let axis_h = 18.0;
    let rows_h = rect.height() - axis_h - 8.0;
    let row_h = rows_h / 4.0;

    // Decade grid + axis labels.
    for ns in [1.0, 10.0, 100.0] {
        let x = log_x(ns, x0, x1);
        p.line_segment([pos2(x, rect.top() + 4.0), pos2(x, rect.bottom() - axis_h)], Stroke::new(1.0, LINE));
        p.text(pos2(x, rect.bottom() - 4.0), Align2::CENTER_BOTTOM, format!("{ns:.0} ns"), FontId::monospace(10.5), DIM);
    }

    let loaded = lat.dram_ns;
    let idle = lat.dram_idle_ns;
    let ratio = idle.map(|i| (loaded / i).max(1.0)).unwrap_or(1.0);
    let dram_col = heat(((ratio - 1.0) / 0.8) as f32);
    let levels = [
        ("L1", lat.l1, CYAN),
        ("L2", lat.l2, CYAN),
        ("L3", lat.l3, CYAN),
        ("DRAM", Some(model::LevelLatency { ns: loaded, cycles: loaded * lat.tsc_ghz }), dram_col),
    ];
    for (i, (name, l, color)) in levels.iter().enumerate() {
        let y = rect.top() + 6.0 + i as f32 * row_h;
        let bar = egui::Rect::from_min_size(pos2(x0, y + 4.0), Vec2::new(0.0, row_h - 10.0));
        p.text(pos2(rect.left() + 8.0, bar.center().y), Align2::LEFT_CENTER, *name, FontId::proportional(13.5), TEXT);
        let Some(l) = l else {
            p.text(pos2(x0 + 6.0, bar.center().y), Align2::LEFT_CENTER, "not measured yet", FontId::proportional(11.5), DIM);
            continue;
        };
        let xe = log_x(l.ns, x0, x1);
        if *name == "DRAM" {
            // Idle part in cyan, extra latency under load in the heat colour.
            let xi = idle.map(|i| log_x(i.min(l.ns), x0, x1)).unwrap_or(xe);
            p.rect_filled(egui::Rect::from_min_max(pos2(x0, bar.top()), pos2(xi, bar.bottom())), 2.0, with_alpha(CYAN, 150));
            if xe > xi {
                p.rect_filled(egui::Rect::from_min_max(pos2(xi, bar.top()), pos2(xe, bar.bottom())), 2.0, with_alpha(*color, 220));
            }
            if let Some(i) = idle {
                let xm = log_x(i, x0, x1);
                p.line_segment([pos2(xm, bar.top() - 3.0), pos2(xm, bar.bottom() + 3.0)], Stroke::new(2.0, MARK));
            }
        } else {
            p.rect_filled(egui::Rect::from_min_max(pos2(x0, bar.top()), pos2(xe, bar.bottom())), 2.0, with_alpha(*color, 150));
        }
        let main = if l.ns < 10.0 { format!("{:.1} ns · {:.0} cyc", l.ns, l.cycles) } else { format!("{:.0} ns · {:.0} cyc", l.ns, l.cycles) };
        p.text(pos2(x1 + 12.0, bar.center().y - if *name == "DRAM" { 7.0 } else { 0.0 }), Align2::LEFT_CENTER, main, FontId::monospace(12.0), TEXT);
        if *name == "DRAM" {
            let sub = match idle {
                Some(i) => format!("idle {i:.0} · best {:.0}", lat.dram_best_ns),
                None => format!("best {:.0}", lat.dram_best_ns),
            };
            p.text(pos2(x1 + 12.0, bar.center().y + 7.0), Align2::LEFT_CENTER, sub, FontId::monospace(10.5), DIM);
        }
    }
    p.text(rect.right_top() + Vec2::new(-6.0, 4.0), Align2::RIGHT_TOP, "white tick = idle DRAM", FontId::proportional(10.5), DIM);
}

/// Near-white marker colour.
const MARK: egui::Color32 = egui::Color32::from_rgb(0xE6, 0xED, 0xF3);

fn probe_info(ui: &mut egui::Ui, lat: &LatencySample) {
    ui.label(RichText::new("Probe").strong());
    egui::Grid::new("probe_info").num_columns(2).spacing([14.0, 2.0]).show(ui, |ui| {
        let row = |ui: &mut egui::Ui, k: &str, v: String| {
            ui.label(dim(k));
            ui.label(mono(v));
            ui.end_row();
        };
        row(ui, "pinned to", format!("logical CPU {} (NUMA node {})", lat.probe_cpu, lat.numa_node));
        let pg = if lat.page_size >= 1 << 20 { format!("{} MiB", lat.page_size >> 20) } else { format!("{} KiB", lat.page_size >> 10) };
        row(ui, "page size", format!("{pg}, DRAM incl. TLB walk"));
        row(ui, "TSC", format!("{:.3} GHz", lat.tsc_ghz));
        row(ui, "duty cycle", format!("{:.2}% of wall time", lat.duty_cycle * 100.0));
    });
}

fn calibration_box(ui: &mut egui::Ui, st: &mut State, snap: &Snapshot) {
    let peak: f64 = snap.channels.iter().map(|c| c.peak_bytes_per_sec).sum();
    ui.label(RichText::new("Bandwidth ceiling").strong());
    let mut can_start = true;
    match &snap.calibration {
        CalibrationState::NotRun => {
            ui.label(dim("Not measured. The DRAM gauge compares against the theoretical peak, which real hardware never reaches."));
        }
        CalibrationState::Running(p) => {
            can_start = false;
            ui.add(egui::ProgressBar::new(*p).show_percentage().desired_width(260.0).fill(AMBER));
            ui.label(RichText::new("saturating RAM, latency probe paused...").color(AMBER).size(11.5));
        }
        CalibrationState::Done(c) => {
            let pct = if peak > 0.0 { format!("  ({:.0}% of {} theoretical)", c.read_bps / peak * 100.0, fmt_rate(peak)) } else { String::new() };
            ui.label(mono(format!("read  {}{pct}", fmt_rate(c.read_bps))));
            ui.label(mono(format!("copy  {} (read + write bytes)", fmt_rate(c.copy_bps))));
            if let Some(r) = c.read_pmc_ratio {
                ui.label(mono(format!("read -> LLC-miss factor {r:.2}")));
            }
            if let Some(Some(t)) = st.measured {
                ui.label(dim(format!("measured {}", crate::persist::describe_age(t))));
            }
            ui.label(dim(format!("{} sweep points; the DRAM gauge now uses the measured read ceiling.", c.curve.len())));
        }
        CalibrationState::Failed(e) => {
            ui.label(RichText::new(format!("Calibration failed: {e}")).color(RED));
        }
    }
    let label = if matches!(snap.calibration, CalibrationState::Done(_)) { "Re-measure ceiling..." } else { "Measure ceiling..." };
    if ui.add_enabled(can_start, egui::Button::new(label)).on_hover_text("Runs a ~5 s multi-threaded streaming benchmark").clicked() {
        st.confirm = true;
    }
}

fn confirm_modal(ui: &mut egui::Ui, st: &mut State, ctl: &SourceControl) {
    if !st.confirm {
        return;
    }
    let mut start = false;
    let mut cancel = false;
    let resp = egui::Modal::new(egui::Id::NULL.with("cal_confirm")).show(ui.ctx(), |ui| {
        ui.set_width(380.0);
        ui.heading("Measure DRAM bandwidth ceiling");
        ui.add_space(6.0);
        ui.label("This saturates RAM for ~5 s; other apps will stutter.");
        ui.label(dim("It runs read and copy kernels on several cores while the latency probe records the latency-vs-load curve. The result becomes the 100% mark of the DRAM gauge."));
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button(RichText::new("Start measurement").color(AMBER)).clicked() {
                start = true;
            }
            if ui.button("Cancel").clicked() {
                cancel = true;
            }
        });
    });
    if start {
        ctl.send(UiCommand::RunCalibration);
    }
    if start || cancel || resp.should_close() {
        st.confirm = false;
    }
}

// ---------------------------------------------------------------------------------------------

fn history_plot(ui: &mut egui::Ui, hist: &History, now: f64, h: f32) {
    Plot::new("lat_hist")
        .height(h)
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_boxed_zoom(false)
        .include_x(-HISTORY_SECS)
        .include_x(0.0)
        .legend(Legend::default().position(Corner::LeftTop))
        .x_axis_formatter(|m, _| time_fmt(m.value))
        .show(ui, |pu| {
            let loaded: Vec<[f64; 2]> = hist.lat.iter().map(|p| [p.t - now, p.dram_ns]).collect();
            let best: Vec<[f64; 2]> = hist.lat.iter().map(|p| [p.t - now, p.best_ns]).collect();
            pu.line(Line::new("best (p10)", PlotPoints::from(best)).color(with_alpha(CYAN, 110)).width(1.2));
            pu.line(Line::new("loaded (median)", PlotPoints::from(loaded)).color(AMBER).width(2.0));
            if let Some(idle) = hist.lat.back().and_then(|p| p.idle_ns) {
                pu.hline(HLine::new("idle baseline", idle).color(GREEN).style(LineStyle::dashed_dense()));
            }
        });
}

fn scatter_plot(ui: &mut egui::Ui, hist: &History, snap: &Snapshot, h: f32) {
    Plot::new("lat_scatter")
        .height(h)
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_boxed_zoom(false)
        .include_x(0.0)
        .include_x(16.0)
        .legend(Legend::default().position(Corner::LeftTop))
        .x_axis_label("est. DRAM traffic (GB/s)")
        .show(ui, |pu| {
            if let CalibrationState::Done(c) = &snap.calibration {
                let pts: Vec<[f64; 2]> = c.curve.iter().filter_map(|p| p.dram_ns.map(|ns| [p.bytes_per_sec / 1e9, ns])).collect();
                pu.line(Line::new("calibration curve", PlotPoints::from(pts.clone())).color(AMBER).width(1.8));
                pu.points(Points::new("calibration points", PlotPoints::from(pts)).color(AMBER).shape(MarkerShape::Diamond).radius(4.5));
                pu.vline(VLine::new("measured read ceiling", c.read_bps / 1e9).color(RED).style(LineStyle::dashed_loose()));
            }
            let samples: Vec<[f64; 2]> = hist.lat.iter().filter_map(|p| p.bw.map(|b| [b / 1e9, p.dram_ns])).collect();
            if let Some(last) = samples.last().copied() {
                pu.points(Points::new("probe samples (5 min)", PlotPoints::from(samples)).color(with_alpha(CYAN, 170)).radius(2.5));
                pu.points(Points::new("latest", PlotPoints::from(vec![last])).color(MARK).shape(MarkerShape::Circle).radius(4.5));
            }
        });
    if !matches!(snap.calibration, CalibrationState::Done(_)) {
        ui.label(dim("Run \"Measure ceiling\" to overlay the machine's latency-vs-load curve."));
    }
}
