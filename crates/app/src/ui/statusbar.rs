//! Status bar: self CPU, PMC / frame-capture status, render backend.

use egui::{Color32, FontId, RichText, Sense, Stroke, StrokeKind, Vec2};
use model::PmcStatus;

use super::theme::*;
use super::{App, pmc_reason};
use crate::source::UiCommand;

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    ui.horizontal(|ui| {
        let small = |t: String| RichText::new(t).size(11.5).color(DIM);
        let cpu = app.self_cpu_avg();
        ui.label(RichText::new(format!("self CPU {cpu:.1}%")).size(11.5).color(if cpu > 5.0 { AMBER } else { DIM }))
            .on_hover_text(format!(
                "RustyAnalyzer's own CPU, average of last 10 s (percent of one core); last sample {:.1}%",
                app.snap.self_cpu_percent
            ));
        ui.separator();
        pmc_chip(ui, app);
        ui.separator();
        frames_chip(ui, app);
        let lost = app.snap.events_lost;
        if lost > 0 {
            ui.separator();
            ui.label(RichText::new(format!("ETW events lost: {lost}")).size(11.5).color(AMBER))
                .on_hover_text("Non-zero means the hardware counter numbers are undercounted in that interval.");
        }
        ui.separator();
        ui.label(small(format!("sample {:.0} ms", app.interval_ms)));
        if app.ctl.is_mock {
            ui.separator();
            ui.label(RichText::new("MOCK DATA  ·  F9 counters state  ·  F10 busy RAM  ·  F11 scenario").size(11.5).color(AMBER));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let ok = app.backend.starts_with("Dx12");
            ui.label(RichText::new(format!("render: {}", app.backend)).size(11.5).color(if ok { GREEN } else { AMBER }));
            ui.separator();
            ui.label(RichText::new("1\u{2013}5 pages \u{b7} Space pause \u{b7} Esc back \u{b7} Ctrl +/- zoom \u{b7} Ctrl+Shift+F9 record").size(11.0).color(DIM));
        });
    });
}

fn chip(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(11.5), color);
    let size = galley.size() + Vec2::new(22.0, 4.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 9.0, with_alpha(color, 28));
    ui.painter().rect_stroke(rect, 9.0, Stroke::new(1.0, with_alpha(color, 160)), StrokeKind::Inside);
    ui.painter().circle_filled(rect.left_center() + Vec2::new(9.0, 0.0), 3.0, color);
    ui.painter().galley(rect.left_center() + Vec2::new(17.0, -galley.size().y / 2.0), galley, color);
    resp
}

fn pmc_chip(ui: &mut egui::Ui, app: &mut App) {
    let (text, color) = match &app.snap.pmc_status {
        PmcStatus::Running => ("Hardware counters on", GREEN),
        PmcStatus::Idle => ("Hardware counters idle", DIM),
        PmcStatus::NeedsAdmin => ("Hardware counters need admin", AMBER),
        PmcStatus::PmuUnavailable(_) => ("Hardware counters unavailable", RED),
        PmcStatus::SessionBusy(_) => ("Hardware counters busy", AMBER),
        PmcStatus::Error(_) => ("Hardware counters error", RED),
    };
    let tip = pmc_reason(&app.snap.pmc_status)
        .unwrap_or_else(|| "CPU hardware counters (PMC) are streaming; they tell how long the game's main thread waits on RAM speed.".into());
    chip(ui, text, color).on_hover_text(tip);
    if app.snap.pmc_status == PmcStatus::NeedsAdmin && ui.small_button(RichText::new("Restart as admin").color(AMBER)).clicked() {
        app.ctl.send(UiCommand::RestartAsAdmin);
    }
}

fn frames_chip(ui: &mut egui::Ui, app: &App) {
    match &app.snap.game.frames_error {
        None => {
            chip(ui, "Frame capture on", GREEN).on_hover_text("Frames per second come from Windows' own graphics events (no injection into the game).");
        }
        Some(e) => {
            chip(ui, "Frame capture off", RED).on_hover_text(e.clone());
        }
    }
}
