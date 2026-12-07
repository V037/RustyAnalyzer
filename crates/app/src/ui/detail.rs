//! Right-hand detail pane for the selected process (visible on every tab).

use std::time::SystemTime;

use egui::{Align, Layout, Pos2, RichText, Sense, Shape, Stroke, Vec2, pos2};
use model::{ProcKey, ProcessRow, Snapshot};

use super::theme::*;
use super::{HISTORY_SECS, History, verdict};

/// Last known row of the selected process, refreshed once per snapshot.
#[derive(Default)]
pub struct State {
    key: Option<ProcKey>,
    row: Option<ProcessRow>,
    /// The process is gone from the latest snapshot; `row` holds its last values.
    exited: bool,
    at: Option<SystemTime>,
}

impl State {
    fn refresh(&mut self, key: ProcKey, snap: &Snapshot) {
        if self.key == Some(key) && self.at == Some(snap.taken_at) {
            return;
        }
        if self.key != Some(key) {
            self.row = None;
        }
        self.key = Some(key);
        self.at = Some(snap.taken_at);
        match snap.processes.iter().find(|r| r.mem.key == key) {
            Some(r) => {
                self.row = Some(r.clone());
                self.exited = false;
            }
            None => self.exited = self.row.is_some() || !snap.processes.is_empty(),
        }
    }
}

fn field(ui: &mut egui::Ui, label: &str, value: RichText) {
    ui.horizontal(|ui| {
        ui.label(dim(label));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(value);
        });
    });
}

/// Draws the pane contents. Returns true when the user pressed the close button.
pub fn show(ui: &mut egui::Ui, st: &mut State, key: ProcKey, snap: &Snapshot, hist: &History, now: f64) -> bool {
    st.refresh(key, snap);
    let mut close = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Process detail").color(CYAN).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.small_button("×").on_hover_text("Close (Esc)").clicked() {
                close = true;
            }
        });
    });
    ui.separator();

    let Some(r) = st.row.as_ref() else {
        ui.label(dim(if snap.processes.is_empty() { "Waiting for data..." } else { "process exited" }));
        return close;
    };
    let m = &r.mem;
    ui.label(RichText::new(&m.name).strong().size(15.0));
    if st.exited {
        ui.label(RichText::new("process exited (last known values)").color(AMBER).size(12.0));
    }
    field(ui, "PID", mono(m.key.pid.to_string()));
    ui.label(dim("Image path"));
    match &m.exe_path {
        Some(p) => {
            ui.add(egui::Label::new(mono(p).size(11.5)).selectable(true).wrap());
        }
        None => {
            ui.label(dim("unavailable (needs elevation or protected process)"));
        }
    }
    ui.add_space(6.0);

    let ncpu = snap.logical_cpus.max(1) as f32;
    field(ui, "CPU", if m.key.pid == 0 { dim_mono("—") } else { mono(format!("{:.1} %", m.cpu_percent / ncpu)) });
    field(ui, "Working set", mono(fmt_bytes(m.working_set)));
    field(ui, "Private", mono(fmt_bytes(m.private_bytes)));
    field(ui, "Peak working set", mono(fmt_bytes(m.peak_working_set)));
    field(ui, "Page faults", mono(format!("{:.0}/s", m.page_faults_per_sec)));
    ui.add_space(6.0);

    ui.horizontal(|ui| {
        ui.label(RichText::new("DRAM read traffic").strong());
        ui.label(est_badge());
    });
    match r.est_bytes_per_sec {
        Some(bw) => {
            let share = snap.est_total_bytes_per_sec.filter(|t| *t > 0.0).map(|t| bw / t * 100.0);
            field(ui, "Rate", mono(fmt_rate(bw)));
            field(ui, "Share of system DRAM", share.map_or_else(|| dim_mono("—"), |s| mono(format!("{s:.1} %"))));
        }
        None => {
            ui.label(dim("no hardware counter data"));
        }
    }
    history_plot(ui, hist, key, now, st.exited);
    ui.add_space(6.0);

    ui.label(RichText::new("Bottleneck").strong());
    match &r.bottleneck {
        Some(b) => {
            verdict::chip(ui, b);
            ui.add_space(2.0);
            verdict::details(ui, b);
        }
        None => {
            ui.label(dim("no verdict (needs hardware counters and latency data)"));
        }
    }
    close
}

/// ~5 minute DRAM MB/s line, painter only.
fn history_plot(ui: &mut egui::Ui, hist: &History, key: ProcKey, now: f64, frozen: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 84.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, BG);
    let Some(series) = hist.per_proc.get(&key).filter(|s| s.samples.len() >= 2) else {
        p.text(rect.center(), egui::Align2::CENTER_CENTER, "no history yet", egui::FontId::proportional(11.5), DIM);
        return;
    };
    let t1 = if frozen { series.last_t } else { now };
    let t0 = t1 - HISTORY_SECS;
    let max = series.samples.iter().filter(|s| s.0 >= t0).fold(1e6f32, |a, s| a.max(s.1));
    let plot = rect.shrink2(Vec2::new(4.0, 14.0));
    let pts: Vec<Pos2> = series
        .samples
        .iter()
        .filter(|s| s.0 >= t0)
        .map(|&(t, v)| pos2(plot.left() + ((t - t0) / HISTORY_SECS) as f32 * plot.width(), plot.bottom() - v / max * plot.height()))
        .collect();
    p.hline(plot.x_range(), plot.bottom(), Stroke::new(1.0, LINE));
    p.add(Shape::line(pts, Stroke::new(1.3, heat((series.samples.back().map_or(0.0, |s| s.1) / 4.0e9).sqrt().min(1.0)))));
    let f = egui::FontId::proportional(10.5);
    p.text(rect.left_top() + Vec2::new(4.0, 1.0), egui::Align2::LEFT_TOP, format!("peak {:.0} MB/s", max / 1e6), f.clone(), DIM);
    p.text(rect.left_bottom() + Vec2::new(4.0, -1.0), egui::Align2::LEFT_BOTTOM, "-5 min", f.clone(), DIM);
    p.text(rect.right_bottom() + Vec2::new(-4.0, -1.0), egui::Align2::RIGHT_BOTTOM, "now", f, DIM);
}
