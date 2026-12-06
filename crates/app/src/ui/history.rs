//! 5-minute plots: RAM composition (stacked) and est. DRAM bandwidth (total + top 5 processes).

use egui::{Color32, RichText};
use egui_plot::{Corner, Legend, Line, Plot, PlotPoints};

use super::theme::*;
use super::{HISTORY_SECS, History};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

fn time_fmt(v: f64) -> String {
    if v.abs() < 0.5 { "now".into() } else { format!("{:.0}s", v) }
}

pub fn show(ui: &mut egui::Ui, hist: &History, now: f64) {
    let h = (ui.available_height() - 40.0) / 2.0;
    ui.label(RichText::new("RAM composition (GB)").strong());
    Plot::new("hist_ram")
        .height(h)
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_boxed_zoom(false)
        .include_x(-HISTORY_SECS)
        .include_x(0.0)
        .include_y(0.0)
        .legend(Legend::default().position(Corner::LeftTop))
        .x_axis_formatter(|m, _| time_fmt(m.value))
        .show(ui, |pu| {
            let cum = |f: &dyn Fn(&super::RamParts) -> f64| -> PlotPoints<'static> {
                hist.points.iter().map(|p| [p.t - now, f(&p.ram) / GIB]).collect::<Vec<_>>().into()
            };
            let any_detail = hist.points.back().is_some_and(|p| p.ram.detailed);
            // Draw from the tallest stack down so each fill overlays the one below.
            if any_detail {
                pu.line(Line::new("free", cum(&|r| r.in_use + r.modified + r.standby + r.free)).color(LINE).fill(0.0));
                pu.line(Line::new("standby", cum(&|r| r.in_use + r.modified + r.standby)).color(with_alpha(CYAN, 110)).fill(0.0));
                pu.line(Line::new("modified", cum(&|r| r.in_use + r.modified)).color(AMBER).fill(0.0));
            } else {
                pu.line(Line::new("available", cum(&|r| r.in_use + r.free)).color(LINE).fill(0.0));
            }
            pu.line(Line::new("in use", cum(&|r| r.in_use)).color(CYAN).fill(0.0));
        });

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Est. DRAM bandwidth (GB/s)").strong());
        ui.label(est_badge());
    });
    // Top 5 processes by mean bandwidth over the last 30 s.
    let mut ranked: Vec<(f64, &super::ProcSeries)> = hist
        .per_proc
        .values()
        .map(|s| {
            let (mut sum, mut n) = (0.0f64, 0u32);
            for &(t, v) in s.samples.iter().rev() {
                if now - t > 30.0 {
                    break;
                }
                sum += v as f64;
                n += 1;
            }
            (if n > 0 { sum / n as f64 } else { 0.0 }, s)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    ranked.truncate(5);
    let colors: [Color32; 5] = [AMBER, RED, VIOLET, GREEN, Color32::from_rgb(0xDB, 0x61, 0xA2)];

    Plot::new("hist_bw")
        .height(h)
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_boxed_zoom(false)
        .include_x(-HISTORY_SECS)
        .include_x(0.0)
        .include_y(0.0)
        .include_y(1.0)
        .legend(Legend::default().position(Corner::LeftTop))
        .x_axis_formatter(|m, _| time_fmt(m.value))
        .show(ui, |pu| {
            let total: Vec<[f64; 2]> = hist.points.iter().filter_map(|p| p.bw.map(|b| [p.t - now, b / 1e9])).collect();
            pu.line(Line::new("total", PlotPoints::from(total)).color(CYAN).width(2.0).fill(0.0));
            for (i, (_, s)) in ranked.iter().enumerate() {
                let v: Vec<[f64; 2]> = s.samples.iter().map(|&(t, b)| [t - now, b as f64 / 1e9]).collect();
                pu.line(Line::new(s.name.clone(), PlotPoints::from(v)).color(colors[i]).width(1.3));
            }
        });
}
