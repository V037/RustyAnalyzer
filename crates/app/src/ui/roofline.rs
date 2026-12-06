//! Roofline-style scatter: IPC (y) against MPKI (x, log10) per process.

use egui::{Align2, RichText};
use egui_plot::{HoverPosition, Line, Plot, PlotPoint, PlotPoints, Points, Text, VLine};
use model::{PmcStatus, ProcKey, Snapshot};

use super::pmc_reason;
use super::theme::*;

const MPKI_FLOOR: f64 = 0.05;

pub fn show(ui: &mut egui::Ui, snap: &Snapshot, selected: &mut Option<ProcKey>) {
    if snap.pmc_status != PmcStatus::Running {
        ui.add_space(20.0);
        ui.label(RichText::new("Roofline unavailable").size(16.0).color(DIM));
        if let Some(r) = pmc_reason(&snap.pmc_status) {
            ui.label(RichText::new(r).color(AMBER));
        }
        ui.label(dim("Needs IPC and MPKI from the hardware counters."));
        return;
    }
    ui.label(dim("Each dot is a process: x = LLC misses per 1000 instructions (log), y = IPC, size = working set. Top-right-to-bottom-left drift = more memory-bound. Click a dot to select."));

    struct Pt {
        key: ProcKey,
        name: String,
        x: f64,
        y: f64,
        mpki: f64,
        ws: f64,
        bw: f64,
    }
    let mut pts: Vec<Pt> = Vec::with_capacity(snap.processes.len());
    for r in &snap.processes {
        let (Some(c), bw) = (r.pmc, r.est_bytes_per_sec.unwrap_or(0.0)) else { continue };
        let (Some(mpki), Some(ipc)) = (c.mpki(), c.ipc()) else { continue };
        pts.push(Pt { key: r.mem.key, name: r.mem.name.clone(), x: mpki.max(MPKI_FLOOR).log10(), y: ipc, mpki, ws: r.mem.working_set as f64, bw });
    }
    let mut top: Vec<usize> = (0..pts.len()).collect();
    top.sort_by(|&a, &b| pts[b].bw.partial_cmp(&pts[a].bw).unwrap_or(std::cmp::Ordering::Equal));
    top.truncate(10);

    let sel = *selected;
    let resp = Plot::new("roofline")
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_boxed_zoom(false)
        .allow_drag(false)
        .include_x(MPKI_FLOOR.log10() - 0.1)
        .include_x(2.0)
        .include_y(0.0)
        .include_y(3.0)
        .x_axis_label("LLC misses per 1000 instructions (MPKI, log scale)")
        .y_axis_label("IPC")
        .x_axis_formatter(|m, _| {
            let v = 10f64.powf(m.value);
            if v >= 10.0 { format!("{v:.0}") } else if v >= 1.0 { format!("{v:.1}") } else { format!("{v:.2}") }
        })
        .label_formatter(|pos| match pos {
            HoverPosition::NearDataPoint { plot_name, position, .. } if !plot_name.is_empty() => {
                Some(format!("{plot_name}\nMPKI {:.2}  IPC {:.2}", 10f64.powf(position.x), position.y))
            }
            _ => None,
        })
        .show(ui, |pu| {
            // Memory-bound threshold guide.
            pu.vline(VLine::new("memory-bound (MPKI >= 10)", 1.0).color(with_alpha(RED, 90)).style(egui_plot::LineStyle::dashed_dense()));
            pu.line(Line::new("ipc 1", PlotPoints::from(vec![[MPKI_FLOOR.log10() - 0.1, 1.0], [2.0, 1.0]])).color(with_alpha(DIM, 50)).style(egui_plot::LineStyle::dashed_loose()));
            for p in &pts {
                let r = (3.0 + 11.0 * (p.ws / (2.0 * 1024.0 * 1024.0 * 1024.0)).sqrt()).clamp(3.0, 16.0) as f32;
                let is_sel = sel == Some(p.key);
                let color = if is_sel { VIOLET } else { with_alpha(heat((p.mpki / 30.0) as f32), 200) };
                pu.points(Points::new(p.name.clone(), PlotPoints::from(vec![[p.x, p.y]])).radius(if is_sel { r + 3.0 } else { r }).color(color).filled(true));
            }
            for &i in &top {
                let p = &pts[i];
                pu.text(Text::new("", PlotPoint::new(p.x, p.y), RichText::new(&p.name).size(11.0).color(TEXT)).anchor(Align2::LEFT_BOTTOM).color(TEXT));
            }
        });

    let click = resp.response.clicked().then(|| resp.response.interact_pointer_pos()).flatten();
    if let Some(pos) = click {
        let best = pts
            .iter()
            .map(|p| (resp.transform.position_from_point(&PlotPoint::new(p.x, p.y)).distance(pos), p.key))
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        if let Some((_, k)) = best.filter(|b| b.0 < 20.0) {
            *selected = if *selected == Some(k) { None } else { Some(k) };
        }
    }
}
