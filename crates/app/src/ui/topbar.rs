use egui::{Align, Align2, Color32, FontId, Layout, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use model::{CalibrationState, CongestionLevel, PmcStatus};

use super::theme::*;
use super::{App, pmc_reason, ram_parts};
use crate::source::UiCommand;

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("RustyAnalyzer").color(CYAN).strong().size(17.0));
        ui.label(dim(&app.snap.cpu_name));
        if app.snap.logical_cpus > 0 {
            ui.label(dim_mono(format!("{} logical · {} NUMA", app.snap.logical_cpus, app.snap.numa_nodes)));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if app.paused { "Resume" } else { "Pause" };
            if ui.button(label).on_hover_text("Freeze the display and stop sampling (Space)").clicked() {
                let p = !app.paused;
                app.set_paused(p);
            }
            ui.label(mono(format!("{:.1}%", app.self_cpu_avg())))
                .on_hover_text(format!(
                    "RustyAnalyzer's own CPU, average of last 10 s (percent of one core); last sample {:.1}%",
                    app.snap.self_cpu_percent
                ));
            ui.label(dim("self CPU"));
            ui.separator();
            pmc_chip(ui, app);
        });
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ram_gauge(ui, app);
        ui.add_space(16.0);
        bw_gauge(ui, app);
    });
    ui.add_space(2.0);
    ui.horizontal(|ui| latency_strip(ui, app));
}

fn pmc_chip(ui: &mut egui::Ui, app: &mut App) {
    let (text, color) = match &app.snap.pmc_status {
        PmcStatus::Running => ("PMC running", GREEN),
        PmcStatus::Idle => ("PMC idle", DIM),
        PmcStatus::NeedsAdmin => ("PMC needs admin", AMBER),
        PmcStatus::PmuUnavailable(_) => ("PMU unavailable", RED),
        PmcStatus::SessionBusy(_) => ("PMC session busy", AMBER),
        PmcStatus::Error(_) => ("PMC error", RED),
    };
    let needs_admin = app.snap.pmc_status == PmcStatus::NeedsAdmin;
    if needs_admin && ui.button(RichText::new("Restart as admin").color(AMBER)).clicked() {
        app.ctl.send(UiCommand::RestartAsAdmin);
    }
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(12.5), color);
    let size = galley.size() + Vec2::new(24.0, 8.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 10.0, with_alpha(color, 28));
    ui.painter().rect_stroke(rect, 10.0, Stroke::new(1.0, with_alpha(color, 160)), StrokeKind::Inside);
    ui.painter().circle_filled(rect.left_center() + Vec2::new(10.0, 0.0), 3.5, color);
    ui.painter().galley(rect.left_center() + Vec2::new(19.0, -galley.size().y / 2.0), galley, color);
    let tip = match pmc_reason(&app.snap.pmc_status) {
        Some(r) => r,
        None => "Hardware counters (LLC misses/refs, instructions, cycles) are streaming. Counter values are exact; bandwidth derived from them is an estimate.".into(),
    };
    resp.on_hover_text(tip);
}

/// Horizontal stacked bar. Returns the bar rect.
fn stacked_bar(ui: &mut egui::Ui, width: f32, segs: &[(f64, Color32)], total: f64, caption: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 18.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, BG);
    let mut x = rect.left();
    if total > 0.0 {
        for (v, c) in segs {
            let w = (*v / total) as f32 * rect.width();
            if w > 0.5 {
                p.rect_filled(Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2((x + w).min(rect.right()), rect.bottom())), 0.0, *c);
                x += w;
            }
        }
    }
    p.rect_stroke(rect, 3.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
    p.text(rect.center(), Align2::CENTER_CENTER, caption, FontId::monospace(11.5), Color32::WHITE);
    resp
}

fn ram_gauge(ui: &mut egui::Ui, app: &App) {
    let m = &app.snap.mem;
    let r = ram_parts(m);
    ui.label(dim("RAM"));
    let segs = [
        (r.in_use, CYAN),
        (r.modified, AMBER),
        (r.standby, with_alpha(CYAN, 90)),
        (r.free, Color32::TRANSPARENT),
    ];
    let cap = format!("{} / {}  ({}%)", fmt_bytes(m.used_phys), fmt_bytes(m.total_phys), m.load_percent);
    let resp = stacked_bar(ui, 330.0, &segs, r.total, &cap);
    resp.on_hover_ui(|ui| {
        ui.label(mono(format!("In use    {}", fmt_bytes(r.in_use as u64))));
        if r.detailed {
            ui.label(mono(format!("Modified  {}", fmt_bytes(r.modified as u64))));
            ui.label(mono(format!("Standby   {}", fmt_bytes(r.standby as u64))));
            ui.label(mono(format!("Free      {}", fmt_bytes(r.free as u64))));
        } else {
            ui.label(dim("Modified/standby/free unavailable (PDH failed)"));
            ui.label(mono(format!("Available {}", fmt_bytes(r.free as u64))));
        }
    });
    legend(ui, "in use", CYAN);
    if r.detailed {
        legend(ui, "modified", AMBER);
        legend(ui, "standby", with_alpha(CYAN, 90));
        legend(ui, "free", LINE);
    }
}

fn legend(ui: &mut egui::Ui, text: &str, c: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), Sense::hover());
    ui.painter().rect_filled(rect, 1.0, c);
    ui.label(RichText::new(text).size(11.0).color(DIM));
}

fn bw_gauge(ui: &mut egui::Ui, app: &App) {
    let s = &app.snap;
    let theo: f64 = s.channels.iter().map(|c| c.peak_bytes_per_sec).sum();
    // Gauge against the measured read ceiling once calibrated, else the theoretical peak.
    let (peak, measured) = match &s.calibration {
        CalibrationState::Done(c) if c.read_bps > 0.0 => (c.read_bps, true),
        _ => (theo, false),
    };
    ui.label(dim("DRAM"));
    ui.label(est_badge());
    match s.est_total_bytes_per_sec {
        Some(bw) if peak > 0.0 => {
            let u = (bw / peak).clamp(0.0, 1.0);
            let kind = if measured { "measured" } else { "peak" };
            let cap = format!("{} / {} {kind}  ({:.0}%)", fmt_rate(bw), fmt_rate(peak), u * 100.0);
            let tip = if measured {
                format!("Estimated DRAM traffic = LLC misses x 64 B (LLC fill: demand reads, RFO, L2 prefetch).
Excludes writebacks, non-temporal stores and DMA.
Scale = MEASURED read ceiling from the calibration run ({}); theoretical peak is {}.", fmt_rate(peak), fmt_rate(theo))
            } else {
                "Estimated DRAM traffic = LLC misses x 64 B (LLC fill: demand reads, RFO, L2 prefetch).
Excludes writebacks, non-temporal stores and DMA.
Scale = THEORETICAL peak (sum of populated channels, configured MT/s x 8 B). Real hardware tops out lower: use \"Measure ceiling\" on the Latency tab.".to_string()
            };
            stacked_bar(ui, 300.0, &[(bw, heat(u as f32))], peak, &cap).on_hover_text(tip);
        }
        _ => {
            let why = pmc_reason(&s.pmc_status).unwrap_or_else(|| "no data".into());
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(300.0, 18.0), Sense::hover());
            ui.painter().rect_stroke(rect, 3.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, "unavailable", FontId::monospace(11.5), DIM);
            resp.on_hover_text(why);
        }
    }
}

/// "Latency  DRAM 97 ns est. (idle 92) · L3 18 ns   [OK]"
fn latency_strip(ui: &mut egui::Ui, app: &App) {
    let s = &app.snap;
    ui.label(dim("Latency"));
    let Some(l) = &s.latency else {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(300.0, 18.0), Sense::hover());
        ui.painter().rect_stroke(rect, 3.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, "probe: no data yet", FontId::monospace(11.5), DIM);
        resp.on_hover_text("The pointer-chase latency probe has not reported yet (needs no admin rights).");
        return;
    };
    let ratio = l.dram_idle_ns.map(|i| (l.dram_ns / i).max(1.0)).unwrap_or(1.0);
    let dram_col = heat(((ratio - 1.0) / 0.8) as f32);
    let resp = ui
        .horizontal(|ui| {
            ui.label(RichText::new("DRAM").color(DIM));
            ui.label(RichText::new(format!("{:.0} ns", l.dram_ns)).monospace().color(dram_col).strong());
            ui.label(est_badge());
            if let Some(i) = l.dram_idle_ns {
                ui.label(dim_mono(format!("(idle {i:.0})")));
            }
            if let Some(l3) = l.l3 {
                ui.label(dim("·"));
                ui.label(RichText::new("L3").color(DIM));
                ui.label(RichText::new(format!("{:.0} ns", l3.ns)).monospace());
            }
        })
        .response;
    resp.on_hover_ui(|ui| {
        ui.label(mono(format!("DRAM  {:.0} ns loaded (median) · best {:.0} · idle {}", l.dram_ns, l.dram_best_ns, l.dram_idle_ns.map_or("n/a".into(), |i| format!("{i:.0}")))));
        ui.label(mono(format!("      = {:.0} cycles @ {:.2} GHz TSC", l.dram_ns * l.tsc_ghz, l.tsc_ghz)));
        for (n, v) in [("L1  ", l.l1), ("L2  ", l.l2), ("L3  ", l.l3)] {
            if let Some(v) = v {
                ui.label(mono(format!("{n}  {:.1} ns = {:.0} cycles", v.ns, v.cycles)));
            }
        }
        ui.label(dim(format!("Pointer chase on CPU {} (node {}), {} KiB pages, includes TLB walk. Probe duty {:.2}%.", l.probe_cpu, l.numa_node, l.page_size >> 10, l.duty_cycle * 100.0)));
    });
    ui.add_space(8.0);
    congestion_chip(ui, app);
}

fn congestion_chip(ui: &mut egui::Ui, app: &App) {
    let (text, color, tip) = match &app.snap.saturation {
        None => (
            "congestion n/a",
            DIM,
            format!("Congestion needs bandwidth estimates: {}", pmc_reason(&app.snap.pmc_status).unwrap_or_else(|| "no data".into())),
        ),
        Some(sat) => {
            let ratio = sat.latency_ratio.unwrap_or(1.0);
            let vs = if sat.bw_vs_measured { "measured ceiling" } else { "theoretical peak" };
            let measured = app.snap.latency.as_ref().map(|l| l.dram_ns);
            let expect = match (sat.expected_dram_ns, app.snap.est_total_bytes_per_sec) {
                (Some(e), Some(b)) => {
                    let m = measured.map_or(String::new(), |m| format!("measured {m:.0} ns, "));
                    format!("
{m}expected at {:.1} GB/s: {e:.0} ns from calibration curve", b / 1e9)
                }
                _ => String::new(),
            };
            let stats = format!("Bandwidth {:.0}% of {vs}; loaded/idle DRAM latency x{ratio:.2}.{expect}", sat.bw_utilisation * 100.0);
            match sat.level {
                CongestionLevel::Ok => ("OK", GREEN, stats),
                CongestionLevel::PowerJitter => (
                    "OK · power-saving jitter",
                    DIM,
                    format!("{stats}
At low bandwidth, latency above idle comes from the core/uncore clocking down, not from contention."),
                ),
                CongestionLevel::Loaded => ("Loaded", AMBER, format!("{stats}
Substantial bandwidth use with latency rising.")),
                CongestionLevel::Congested => (
                    "Congested",
                    RED,
                    format!("{stats}
Congested = latency >= 1.25x idle for 3 samples AND utilisation > 50%."),
                ),
                CongestionLevel::Unknown => (
                    "latency only",
                    DIM,
                    "No bandwidth data: needs admin/PMC to tell contention from power saving.".to_string(),
                ),
            }
        }
    };
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(12.5), color);
    let size = galley.size() + Vec2::new(24.0, 8.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 10.0, with_alpha(color, 28));
    ui.painter().rect_stroke(rect, 10.0, Stroke::new(1.0, with_alpha(color, 160)), StrokeKind::Inside);
    ui.painter().circle_filled(rect.left_center() + Vec2::new(10.0, 0.0), 3.5, color);
    ui.painter().galley(rect.left_center() + Vec2::new(19.0, -galley.size().y / 2.0), galley, color);
    resp.on_hover_text(tip);
}
