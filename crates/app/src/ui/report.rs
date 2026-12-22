//! Report page: what limited the game over a whole recorded session.

use egui::{Align2, Color32, FontId, Frame, Margin, RichText, Sense, Stroke, Vec2, pos2};
use model::{GameVerdict, SessionReport};

use super::game_style as gs;
use super::theme::*;
use super::widgets::{fmt_mmss, badge};
use super::{App, game};

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    let viewing = app.viewed_report.is_some();
    let report = app.viewed_report.clone().or_else(|| app.snap.game.last_report.clone());
    let Some(r) = report else {
        Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(6.0).inner_margin(Margin::same(12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("No report yet").size(20.0).strong().color(DIM));
            ui.label(dim("Record a session on the Game page (button or Ctrl+Shift+F9). The report appears here when you stop."));
        });
        return;
    };
    let mut back = false;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(&r.exe).size(18.0).strong().color(CYAN));
            ui.label(dim(format!("\u{b7} {} \u{b7} avg {:.0} fps \u{b7} 1% low {:.0} fps", fmt_mmss(r.duration_secs), r.fps_avg, r.low1_fps)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Copy summary").on_hover_text("Copy this report as plain text to the clipboard").clicked() {
                    ui.ctx().copy_text(report_text(&r));
                }
                if viewing && ui.button("Back to latest").clicked() {
                    back = true;
                }
            });
        });
        ui.add_space(6.0);
        verdict_block(ui, &r);
        ui.add_space(8.0);
        card(ui, |ui| {
            ui.label(RichText::new("Average over the session").strong());
            game::limit_bars(ui, r.avg_gpu_util, r.avg_main_thread_busy, None, r.avg_ram_share_range, r.avg_main_thread_ram_share);
        });
        ui.add_space(8.0);
        card(ui, |ui| {
            ui.label(RichText::new("Timeline").strong());
            timeline(ui, &r);
            legend(ui, &r);
        });
        if !r.worst_stutters.is_empty() {
            ui.add_space(8.0);
            card(ui, |ui| {
                ui.label(RichText::new("Worst stutters").strong());
                for s in &r.worst_stutters {
                    ui.horizontal(|ui| {
                        ui.label(mono(format!("{}  {:>4.0} ms", fmt_mmss(s.at_secs), s.frame_ms)));
                        ui.label(match &s.cause {
                            Some(c) => RichText::new(c).color(TEXT),
                            None => dim("cause unknown"),
                        });
                    });
                }
            });
        }
        if !r.background.is_empty() {
            ui.add_space(8.0);
            card(ui, |ui| {
                ui.label(RichText::new("Other apps that were busy").strong());
                for (exe, what) in &r.background {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(exe).strong());
                        ui.label(dim(what));
                    });
                }
            });
        }
        if !r.warnings.is_empty() {
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                for w in &r.warnings {
                    badge(ui, w, AMBER);
                }
            });
        }
        if !r.advice.is_empty() {
            ui.add_space(8.0);
            game::advice(ui, &r.advice);
        }
    });
    if back {
        app.viewed_report = None;
    }
}

fn card(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui)) {
    Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(6.0).inner_margin(Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        f(ui);
    });
}

/// Share of the session spent in `v`.
pub fn share_of(r: &SessionReport, v: GameVerdict) -> f32 {
    r.verdict_shares.iter().find(|(x, _)| *x == v).map_or(0.0, |(_, s)| *s)
}

fn verdict_block(ui: &mut egui::Ui, r: &SessionReport) {
    let col = gs::color(r.main_verdict);
    Frame::new()
        .fill(with_alpha(col, 22))
        .stroke(Stroke::new(1.5, with_alpha(col, 170)))
        .corner_radius(8.0)
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(gs::title(r.main_verdict)).size(22.0).strong().color(col));
                if gs::show_confidence(r.main_verdict, r.confidence) {
                    badge(ui, gs::confidence_word(r.confidence), col);
                }
                ui.label(dim(format!("{:.0}% of your session", share_of(r, r.main_verdict) * 100.0)));
            });
            if !r.summary.is_empty() {
                ui.label(RichText::new(&r.summary).size(14.0));
            }
            if let Some(s) = &r.secondary {
                ui.label(RichText::new(s).size(13.0).color(CYAN));
            }
        });
}

fn legend(ui: &mut egui::Ui, r: &SessionReport) {
    ui.horizontal_wrapped(|ui| {
        for (v, share) in &r.verdict_shares {
            if *share < 0.005 {
                continue;
            }
            super::widgets::swatch(ui, gs::color(*v));
            ui.label(dim(format!("{} {:.0}%", gs::short(*v), share * 100.0)));
            ui.add_space(6.0);
        }
    });
}

/// FPS line over a strip coloured per second by verdict, stutter markers, hover tooltip.
fn timeline(ui: &mut egui::Ui, r: &SessionReport) {
    let fps_h = 46.0;
    let strip_h = 18.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), fps_h + strip_h + 6.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, BG);
    let Some(last) = r.timeline.last() else {
        p.text(rect.center(), Align2::CENTER_CENTER, "no timeline data", FontId::proportional(12.0), DIM);
        return;
    };
    let dur = r.duration_secs.max(last.at_secs + 1.0).max(1.0);
    let w = rect.width();
    let x_of = |t: f64| rect.left() + w * (t / dur).clamp(0.0, 1.0) as f32;
    let strip = egui::Rect::from_min_size(pos2(rect.left(), rect.bottom() - strip_h), Vec2::new(w, strip_h));
    for (i, pt) in r.timeline.iter().enumerate() {
        let end = r.timeline.get(i + 1).map_or(pt.at_secs + 1.0, |n| n.at_secs);
        let (x0, x1) = (x_of(pt.at_secs), x_of(end).max(x_of(pt.at_secs) + 1.0));
        p.rect_filled(egui::Rect::from_min_max(pos2(x0, strip.top()), pos2(x1, strip.bottom())), 0.0, with_alpha(gs::color(pt.verdict), 200));
    }
    let fmax = r.timeline.iter().map(|t| t.fps).fold(1.0, f32::max) * 1.1;
    let line: Vec<egui::Pos2> = r
        .timeline
        .iter()
        .map(|t| pos2(x_of(t.at_secs), rect.top() + 4.0 + (fps_h - 8.0) * (1.0 - (t.fps / fmax).clamp(0.0, 1.0))))
        .collect();
    p.add(egui::Shape::line(line, Stroke::new(1.3, HI)));
    p.text(rect.left_top() + Vec2::new(4.0, 2.0), Align2::LEFT_TOP, format!("{fmax:.0} fps"), FontId::monospace(10.0), with_alpha(DIM, 200));
    for s in &r.worst_stutters {
        if s.at_secs < 0.0 || s.at_secs > dur + 1.0 {
            continue;
        }
        let x = x_of(s.at_secs);
        p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.5, with_alpha(RED, 220)));
        p.circle_filled(pos2(x, rect.top() + 3.0), 3.0, RED);
    }
    p.rect_stroke(rect, 4.0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);

    if let Some(pos) = resp.hover_pos() {
        let t = ((pos.x - rect.left()) / w) as f64 * dur;
        if let Some(pt) = r.timeline.iter().min_by(|a, b| (a.at_secs - t).abs().total_cmp(&(b.at_secs - t).abs())) {
            let x = x_of(pt.at_secs);
            p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.0, with_alpha(Color32::WHITE, 150)));
            let near = r.worst_stutters.iter().find(|s| (x_of(s.at_secs) - pos.x).abs() < 4.0);
            resp.on_hover_ui_at_pointer(|ui| {
                ui.label(RichText::new(fmt_mmss(pt.at_secs)).strong());
                ui.label(RichText::new(gs::title(pt.verdict)).color(gs::color(pt.verdict)));
                ui.label(mono(format!("{:.0} fps · graphics card {:.0}% · main thread {:.0}%", pt.fps, pt.gpu_util * 100.0, pt.main_thread_busy * 100.0)));
                if let Some(s) = near {
                    ui.label(RichText::new(format!("Stutter: {:.0} ms, {}", s.frame_ms, s.cause.as_deref().unwrap_or("cause unknown"))).color(RED));
                }
            });
        }
    }
}

const HI: Color32 = Color32::from_rgb(0xF0, 0xF3, 0xF6);

/// Plain-text version of the report (clipboard).
pub fn report_text(r: &SessionReport) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    let _ = writeln!(s, "RustyAnalyzer session report");
    let _ = writeln!(s, "Game: {}", r.exe);
    let _ = writeln!(s, "Duration: {}   Average FPS: {:.0}   1% low: {:.0} fps", fmt_mmss(r.duration_secs), r.fps_avg, r.low1_fps);
    let _ = writeln!(s, "Result: {} ({}), {:.0}% of the session", gs::title(r.main_verdict), gs::confidence_word(r.confidence), share_of(r, r.main_verdict) * 100.0);
    if !r.summary.is_empty() {
        let _ = writeln!(s, "{}", r.summary);
    }
    if let Some(x) = &r.secondary {
        let _ = writeln!(s, "{x}");
    }
    let _ = writeln!(s, "Graphics card busy (average): {:.0}%", r.avg_gpu_util * 100.0);
    let _ = write!(s, "Game's main thread busy (average): {:.0}%", r.avg_main_thread_busy * 100.0);
    match (r.avg_ram_share_range, r.avg_main_thread_ram_share) {
        (Some((lo, hi)), _) => {
            let _ = writeln!(s, ", waiting for RAM speed about {:.0}\u{2013}{:.0}% of that time", lo * 100.0, hi * 100.0);
        }
        (None, Some(x)) => {
            let _ = writeln!(s, ", waiting for RAM speed up to {:.0}% of that", x * 100.0);
        }
        (None, None) => s.push('\n'),
    }
    let shares: Vec<String> = r.verdict_shares.iter().filter(|(_, x)| *x >= 0.005).map(|(v, x)| format!("{} {:.0}%", gs::short(*v), x * 100.0)).collect();
    if !shares.is_empty() {
        let _ = writeln!(s, "Time split: {}", shares.join(", "));
    }
    if !r.worst_stutters.is_empty() {
        let _ = writeln!(s, "Worst stutters:");
        for st in &r.worst_stutters {
            let _ = writeln!(s, "  {}  {:.0} ms  {}", fmt_mmss(st.at_secs), st.frame_ms, st.cause.as_deref().unwrap_or("cause unknown"));
        }
    }
    if !r.background.is_empty() {
        let _ = writeln!(s, "Other apps that were busy:");
        for (e, w) in &r.background {
            let _ = writeln!(s, "  {e}: {w}");
        }
    }
    for w in &r.warnings {
        let _ = writeln!(s, "Warning: {w}");
    }
    if !r.advice.is_empty() {
        let _ = writeln!(s, "What would help:");
        for a in &r.advice {
            match a.fps_range {
                Some((lo, hi)) => {
                    let _ = writeln!(s, "  - {} (could reach about {lo:.0} to {hi:.0} fps)", a.text);
                }
                None => {
                    let _ = writeln!(s, "  - {}", a.text);
                }
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::{Advice, Confidence, Stutter};

    fn sample() -> SessionReport {
        SessionReport {
            exe: "Game.exe".into(),
            duration_secs: 187.0,
            fps_avg: 58.2,
            low1_fps: 31.0,
            verdict_shares: vec![(GameVerdict::Gpu, 0.7), (GameVerdict::Capped, 0.3)],
            main_verdict: GameVerdict::Gpu,
            confidence: Some(Confidence::High),
            summary: "Your graphics card limited the game.".into(),
            avg_gpu_util: 0.93,
            avg_main_thread_busy: 0.5,
            avg_main_thread_ram_share: Some(0.2),
            worst_stutters: vec![Stutter { at_secs: 61.0, frame_ms: 120.0, cause: Some("disk loading".into()) }],
            background: vec![("chrome.exe".into(), "8% CPU".into())],
            advice: vec![Advice { text: "Lower the resolution.".into(), fps_range: Some((50.0, 60.0)) }],
            ..Default::default()
        }
    }

    #[test]
    fn text_has_key_lines() {
        let t = report_text(&sample());
        assert!(t.contains("Game: Game.exe"));
        assert!(t.contains("03:07"));
        assert!(t.contains("Your graphics card is the limit (Clearly), 70% of the session"));
        assert!(t.contains("waiting for RAM speed up to 20%"));
        let mut r = sample();
        r.avg_ram_share_range = Some((0.15, 0.4));
        assert!(report_text(&r).contains("waiting for RAM speed about 15\u{2013}40% of that time"));
        assert!(t.contains("01:01  120 ms  disk loading"));
        assert!(t.contains("could reach about 50 to 60 fps"));
    }

    #[test]
    fn share_lookup() {
        let r = sample();
        assert!((share_of(&r, GameVerdict::Gpu) - 0.7).abs() < 1e-6);
        assert_eq!(share_of(&r, GameVerdict::Vram), 0.0);
    }
}
