//! My system page: memory board, RAM space / RAM speed gauges, channel advisor, and the RAM speed test.

use std::collections::BTreeSet;
use std::time::SystemTime;

use egui::{Frame, Margin, RichText, Stroke};
use egui_extras::{Size, StripBuilder};
use model::{CalibrationState, DimmInfo};

use super::theme::*;
use super::{App, board, gauges};
use crate::source::UiCommand;

#[derive(Default)]
pub struct State {
    /// "saturates RAM" confirmation dialog is open.
    confirm: bool,
    /// When the saved ceiling was measured: `Some(None)` = looked, nothing found.
    measured: Option<Option<SystemTime>>,
}

/// Theoretical speed with every memory channel populated like the fastest installed stick (bytes/s).
pub fn possible_bps(dimms: &[DimmInfo]) -> Option<f64> {
    let channels: BTreeSet<(u8, char)> = dimms.iter().filter_map(|d| d.channel.map(|c| (d.socket, c))).collect();
    let per = dimms.iter().filter(|d| d.populated).map(|d| d.peak_bytes_per_sec()).max()?;
    (!channels.is_empty() && per > 0).then_some(per as f64 * channels.len() as f64)
}

fn card(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui)) {
    Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(6.0).inner_margin(Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        f(ui);
    });
}

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    if matches!(app.snap.calibration, CalibrationState::Done(_)) {
        if app.sys.measured.is_none() {
            app.sys.measured = Some(if app.ctl.is_mock { None } else { crate::persist::saved_at() });
        }
    } else {
        app.sys.measured = None;
    }
    StripBuilder::new(ui).size(Size::exact(330.0)).size(Size::remainder()).horizontal(|mut strip| {
        strip.cell(|ui| {
            Frame::new().fill(PANEL).corner_radius(6.0).inner_margin(Margin::same(10)).show(ui, |ui| {
                ui.set_height(ui.available_height());
                board::show(ui, app);
            });
        });
        strip.cell(|ui| {
            egui::ScrollArea::vertical().id_salt("system_right").auto_shrink([false, false]).show(ui, |ui| right(ui, app));
        });
    });
    confirm_modal(ui, app);
}

fn right(ui: &mut egui::Ui, app: &mut App) {
    let measured = match &app.snap.calibration {
        CalibrationState::Done(c) if c.read_bps > 0.0 => Some(c.read_bps),
        _ => None,
    };
    let possible = possible_bps(&app.snap.dimms);
    card(ui, |ui| {
        ui.label(RichText::new("Your RAM speed").strong().size(14.0));
        match (measured, possible) {
            (Some(m), Some(p)) => {
                ui.label(RichText::new(format!("Your RAM speed: {:.0} GB/s measured of ~{:.0} GB/s possible with all channels", m / 1e9, p / 1e9)).size(14.0));
            }
            (Some(m), None) => {
                ui.label(RichText::new(format!("Your RAM speed: {:.0} GB/s measured", m / 1e9)).size(14.0));
            }
            (None, Some(p)) => {
                ui.label(format!("Not measured yet. About {:.0} GB/s is possible with all channels.", p / 1e9));
            }
            (None, None) => {
                ui.label(dim("Not measured yet."));
            }
        }
        ui.add_space(6.0);
        let gw = (ui.available_width() * 0.4).clamp(120.0, 300.0);
        gauges::ram_gauge(ui, app, gw);
        gauges::bw_gauge(ui, app, gw);
        ui.horizontal_wrapped(|ui| gauges::latency_strip(ui, app));
    });
    ui.add_space(8.0);
    if let Some(adv) = analysis::channel_advice(&app.snap.dimms, measured) {
        card(ui, |ui| {
            ui.label(RichText::new("Memory channels").strong().size(14.0));
            ui.label(RichText::new(&adv.text).color(AMBER));
        });
        ui.add_space(8.0);
    }
    calibration(ui, app, measured);
}

fn calibration(ui: &mut egui::Ui, app: &mut App, measured: Option<f64>) {
    let recording = app.is_recording();
    card(ui, |ui| {
        ui.label(RichText::new("Test my RAM speed").strong().size(14.0));
        let mut can_start = !recording;
        match &app.snap.calibration {
            CalibrationState::NotRun => {
                ui.label(dim("Measures how fast your RAM can really move data. It takes about 5 seconds and briefly slows everything else down."));
            }
            CalibrationState::Running(p) => {
                can_start = false;
                ui.add(egui::ProgressBar::new(*p).show_percentage().desired_width(260.0).fill(AMBER));
                ui.label(RichText::new("testing, please do not start a game...").color(AMBER).size(12.0));
            }
            CalibrationState::Done(c) => {
                ui.label(mono(format!("reading   {}", fmt_rate(c.read_bps))));
                ui.label(mono(format!("copying   {} (reads + writes)", fmt_rate(c.copy_bps))));
                if let Some(Some(t)) = app.sys.measured {
                    ui.label(dim(format!("measured {}", crate::persist::describe_age(t))));
                }
                if measured.is_some() {
                    ui.label(dim("The RAM speed gauge now uses this measured value as 100%."));
                }
            }
            CalibrationState::Failed(e) => {
                ui.label(RichText::new(format!("The test failed: {e}")).color(RED));
            }
        }
        let label = if matches!(app.snap.calibration, CalibrationState::Done(_)) { "Test again..." } else { "Test my RAM speed..." };
        let resp = ui.add_enabled(can_start, egui::Button::new(label));
        let resp = if recording { resp.on_disabled_hover_text("Not while recording: the test would disturb the game.") } else { resp };
        if resp.clicked() {
            app.sys.confirm = true;
        }
        if recording {
            ui.label(dim("Not available while recording."));
        }
    });
}

fn confirm_modal(ui: &mut egui::Ui, app: &mut App) {
    if !app.sys.confirm {
        return;
    }
    let mut start = false;
    let mut cancel = false;
    let resp = egui::Modal::new(egui::Id::NULL.with("sys_cal_confirm")).show(ui.ctx(), |ui| {
        ui.set_width(380.0);
        ui.heading("Test my RAM speed");
        ui.add_space(6.0);
        ui.label("This uses all your RAM bandwidth for about 5 seconds; other apps will stutter.");
        ui.label(dim("It runs read and copy loops on several CPU cores. The result becomes the 100% mark of the RAM speed gauge and is used for advice."));
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button(RichText::new("Start the test").color(AMBER)).clicked() {
                start = true;
            }
            if ui.button("Cancel").clicked() {
                cancel = true;
            }
        });
    });
    if start && !app.is_recording() {
        app.ctl.send(UiCommand::RunCalibration);
    }
    if start || cancel || resp.should_close() {
        app.sys.confirm = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(ch: char, slot: u8, populated: bool) -> DimmInfo {
        DimmInfo { populated, channel: Some(ch), slot: Some(slot), configured_speed_mts: if populated { 2400 } else { 0 }, ..Default::default() }
    }

    #[test]
    fn possible_counts_all_channels() {
        let dimms = vec![d('A', 1, false), d('B', 1, true), d('C', 1, false), d('D', 1, false)];
        let p = possible_bps(&dimms).unwrap();
        assert!((p - 4.0 * 19.2e9).abs() < 1.0);
        assert!(possible_bps(&[]).is_none());
    }
}
