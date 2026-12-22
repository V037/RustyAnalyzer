//! Slim top bar: product name, the five pages, recording indicator and pause.

use egui::{Align, Layout, RichText};
use model::RecordingState;

use super::theme::*;
use super::widgets::fmt_mmss;
use super::{App, Tab};

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("RustyAnalyzer").color(CYAN).strong().size(17.0));
        ui.add_space(12.0);
        for (i, tab) in Tab::ALL.into_iter().enumerate() {
            let sel = app.tab == tab;
            let mut text = RichText::new(tab.label()).size(14.0);
            if sel {
                text = text.color(CYAN).strong();
            }
            let dot = tab == Tab::Report && app.report_ready;
            let resp = ui.selectable_label(sel, text).on_hover_text(format!("Key {}", i + 1));
            if dot {
                super::widgets::dot_label(ui, GREEN, RichText::new("new").color(GREEN).size(11.0));
            }
            if resp.clicked() {
                app.tab = tab;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if app.paused { "Resume" } else { "Pause" };
            if ui.button(label).on_hover_text("Freeze the display and stop sampling (Space)").clicked() {
                let p = !app.paused;
                app.set_paused(p);
            }
            if app.paused {
                ui.label(RichText::new("PAUSED").color(AMBER).strong());
            }
            if let RecordingState::Recording { elapsed_secs, .. } = &app.snap.game.recording {
                super::widgets::dot_label(ui, RED, RichText::new(format!("REC {}", fmt_mmss(*elapsed_secs))).color(RED).strong());
            }
        });
    });
}
