//! Compact overlay: a small always-on-top borderless window (an immediate egui viewport) with REC
//! time, FPS, the current limit and a stutter count. It is drawn as part of the main window's
//! frame, so it never repaints faster than snapshots arrive. It cannot appear over exclusive
//! fullscreen games (Windows composes those without the desktop).

use egui::{Align2, Color32, FontId, Frame, Margin, Sense, Stroke, StrokeKind, ViewportBuilder, ViewportCommand, ViewportId, pos2, vec2};
use model::RecordingState;

use super::game_style as gs;
use super::theme::*;
use super::widgets::{fmt_mmss, sparkline};
use super::App;

pub const SIZE: [f32; 2] = [260.0, 90.0];

pub fn show(ctx: &egui::Context, app: &mut App) {
    let mut builder = ViewportBuilder::default()
        .with_title("RustyAnalyzer overlay")
        .with_inner_size(SIZE)
        .with_resizable(false)
        .with_decorations(false)
        .with_transparent(true)
        .with_taskbar(false)
        .with_always_on_top();
    if let Some(p) = app.overlay_pos {
        builder = builder.with_position(p);
    }
    let mut close = false;
    let mut moved: Option<egui::Pos2> = None;
    let snap = &app.snap;
    let rec_stutters = app.rec_stutters;
    ctx.show_viewport_immediate(ViewportId::from_hash_of("rusty_overlay"), builder, |ui, _class| {
        if ui.ctx().input(|i| i.viewport().close_requested()) {
            close = true;
        }
        if let Some(r) = ui.ctx().input(|i| i.viewport().outer_rect) {
            moved = Some(r.min);
        }
        egui::CentralPanel::default().frame(Frame::new().fill(Color32::TRANSPARENT).inner_margin(Margin::ZERO)).show(ui, |ui| {
            let rect = ui.max_rect();
            let resp = ui.interact(rect, egui::Id::NULL.with("overlay_drag"), Sense::click_and_drag());
            if resp.drag_started() {
                ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
            }
            let p = ui.painter();
            p.rect_filled(rect.shrink(1.0), 8.0, Color32::from_rgba_unmultiplied(0x0B, 0x0E, 0x13, 225));
            p.rect_stroke(rect.shrink(1.0), 8.0, Stroke::new(1.0, with_alpha(CYAN, 120)), StrokeKind::Inside);

            let x_btn = egui::Rect::from_center_size(pos2(rect.right() - 14.0, rect.top() + 14.0), vec2(18.0, 18.0));
            let xr = ui.interact(x_btn, egui::Id::NULL.with("overlay_close"), Sense::click());
            p.text(x_btn.center(), Align2::CENTER_CENTER, "\u{d7}", FontId::proportional(16.0), if xr.hovered() { RED } else { DIM });
            if xr.clicked() {
                close = true;
            }

            let a = snap.game.analysis.as_ref();
            // Row 1: REC / idle on the left, FPS on the right.
            match &snap.game.recording {
                RecordingState::Recording { elapsed_secs, .. } => {
                    p.circle_filled(rect.left_top() + vec2(15.0, 16.0), 4.5, RED);
                    p.text(rect.left_top() + vec2(26.0, 8.0), Align2::LEFT_TOP, format!("REC {}", fmt_mmss(*elapsed_secs)), FontId::monospace(13.0), RED);
                }
                RecordingState::Idle => {
                    p.text(rect.left_top() + vec2(10.0, 8.0), Align2::LEFT_TOP, "not recording", FontId::proportional(12.0), DIM);
                }
            }
            if let Some(a) = a {
                p.text(rect.right_top() + vec2(-30.0, 5.0), Align2::RIGHT_TOP, format!("{:.0} fps", a.frames.fps_avg), FontId::monospace(18.0), Color32::from_rgb(0xF0, 0xF3, 0xF6));
            }
            // Row 2: the limit.
            let (text, color) = match a {
                Some(a) => (format!("Limit: {} ({})", gs::short(a.verdict), gs::confidence_word(a.confidence)), gs::color(a.verdict)),
                None => ("Waiting for a game".to_string(), DIM),
            };
            p.text(rect.left_top() + vec2(10.0, 32.0), Align2::LEFT_TOP, text, FontId::proportional(13.0), color);
            // Row 3: sparkline + stutters.
            if let Some(a) = a {
                let ms = &a.frames.recent_ms;
                let tail = &ms[ms.len().saturating_sub(150)..];
                let spark = egui::Rect::from_min_max(pos2(rect.left() + 10.0, rect.top() + 54.0), pos2(rect.right() - 92.0, rect.bottom() - 8.0));
                sparkline(&p.with_clip_rect(spark.expand(2.0)), spark, tail, CYAN);
                let n = if matches!(snap.game.recording, RecordingState::Recording { .. }) { rec_stutters as usize } else { a.frames.stutters.len() };
                let sc = if n == 0 { DIM } else { AMBER };
                p.text(rect.right_bottom() + vec2(-10.0, -10.0), Align2::RIGHT_BOTTOM, format!("{n} stutter{}", if n == 1 { "" } else { "s" }), FontId::proportional(12.0), sc);
            }
        });
    });
    if close {
        app.overlay = false;
    }
    if let Some(p) = moved
        && app.overlay_pos.is_none_or(|o| (o - p).length() > 0.5)
    {
        app.overlay_pos = Some(p);
    }
}
