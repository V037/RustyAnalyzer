use egui::RichText;

use super::App;
use super::theme::*;

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    ui.horizontal(|ui| {
        let small = |t: String| RichText::new(t).size(11.5).color(DIM);
        ui.label(small(format!("sample {:.0} ms", app.interval_ms)));
        ui.separator();
        let lost = app.snap.events_lost;
        let c = if lost > 0 { AMBER } else { DIM };
        ui.label(RichText::new(format!("ETW events lost: {lost}")).size(11.5).color(c))
            .on_hover_text("Non-zero means the hardware counter numbers are undercounted in that interval.");
        ui.separator();
        ui.label(small("est. = LLC fill traffic (reads + RFO + L2 prefetch), excludes writebacks".into()));
        if app.ctl.is_mock {
            ui.separator();
            ui.label(RichText::new("MOCK DATA  ·  F9 cycles PMC state  ·  F10 congestion").size(11.5).color(AMBER));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let ok = app.backend.starts_with("Dx12");
            ui.label(RichText::new(format!("render: {}", app.backend)).size(11.5).color(if ok { GREEN } else { AMBER }));
            ui.separator();
            ui.label(RichText::new("Ctrl+F search \u{b7} 1\u{2013}5 tabs \u{b7} Space pause \u{b7} Esc clear \u{b7} B board \u{b7} Ctrl +/\u{2212} zoom").size(11.0).color(DIM));
        });
    });
}
