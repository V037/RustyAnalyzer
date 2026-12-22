//! Small painter-based widgets shared by the Game page, Report page and overlay.

use egui::{Align2, Color32, FontId, Frame, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2, pos2};

use super::theme::*;

/// "03:07" (or "1:02:03" past one hour).
pub fn fmt_mmss(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) }
}

/// Median of a slice (0 when empty).
pub fn median(v: &[f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    s[s.len() / 2]
}

/// A frame counts as a stutter tick when it is this many times the median frame time.
pub const STUTTER_FACTOR: f32 = 2.5;

/// Coloured pill with a dot, used for warnings and status.
pub fn badge(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    Frame::new()
        .fill(with_alpha(color, 28))
        .stroke(Stroke::new(1.0, with_alpha(color, 160)))
        .corner_radius(9.0)
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.0).color(color));
        })
        .response
}

/// Small filled square legend swatch (painter-drawn: symbol glyphs are missing from the bundled fonts).
pub fn swatch(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 14.0), Sense::hover());
    ui.painter().rect_filled(Rect::from_center_size(rect.center(), Vec2::splat(9.0)), 2.0, color);
}

/// Small filled round dot (REC / "new" markers, bullets).
pub fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 14.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// Dot followed by text on one line.
pub fn dot_label(ui: &mut egui::Ui, color: Color32, text: RichText) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        dot(ui, color);
        ui.label(text);
    });
}

/// One horizontal meter: label, bar, percentage. `inner` paints the first `frac * inner.0` part of
/// the bar in a second colour (used for "waiting for RAM speed" inside the main-thread bar).
pub fn meter(ui: &mut egui::Ui, label: &str, frac: f32, color: Color32, inner: Option<(f32, Color32)>) -> egui::Response {
    ui.horizontal(|ui| {
        ui.add_sized([190.0, 18.0], egui::Label::new(RichText::new(label).color(TEXT)));
        let w = (ui.available_width() - 56.0).max(60.0);
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 16.0), Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, 3.0, BG);
        let f = frac.clamp(0.0, 1.0);
        let fill = Rect::from_min_size(rect.min, Vec2::new(rect.width() * f, rect.height()));
        p.rect_filled(fill, 3.0, color);
        if let Some((share, c2)) = inner {
            let part = Rect::from_min_size(rect.min, Vec2::new(fill.width() * share.clamp(0.0, 1.0), rect.height()));
            // The waiting part sits at the right end of the filled bar.
            let part = part.translate(Vec2::new(fill.width() - part.width(), 0.0));
            p.rect_filled(part, 3.0, c2);
        }
        p.rect_stroke(rect, 3.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
        ui.label(mono(format!("{:>3.0}%", f * 100.0)));
        resp
    })
    .inner
}

/// Frame-time graph from `recent_ms` (oldest first) with stutter ticks. Returns the painted rect.
pub fn frame_graph(ui: &mut egui::Ui, recent_ms: &[f32], height: f32) -> Rect {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, BG);
    p.rect_stroke(rect, 4.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
    if recent_ms.len() < 2 {
        p.text(rect.center(), Align2::CENTER_CENTER, "waiting for frames...", FontId::proportional(12.0), DIM);
        return rect;
    }
    let med = median(recent_ms);
    let ymax = (med * 4.0).max(33.4).min(recent_ms.iter().copied().fold(0.0, f32::max).max(33.4));
    let inner = rect.shrink2(Vec2::new(4.0, 6.0));
    let y_of = |ms: f32| inner.bottom() - (ms / ymax).clamp(0.0, 1.0) * inner.height();
    for (ms, name) in [(16.7f32, "16.7 ms"), (33.3, "33.3 ms")] {
        if ms < ymax {
            let y = y_of(ms);
            p.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.0, with_alpha(DIM, 60)));
            p.text(pos2(rect.right() - 4.0, y - 1.0), Align2::RIGHT_BOTTOM, name, FontId::monospace(10.0), with_alpha(DIM, 160));
        }
    }
    let n = recent_ms.len();
    let x_of = |i: usize| inner.left() + inner.width() * i as f32 / (n - 1) as f32;
    let pts: Vec<Pos2> = recent_ms.iter().enumerate().map(|(i, &ms)| pos2(x_of(i), y_of(ms))).collect();
    p.add(egui::Shape::line(pts, Stroke::new(1.3, CYAN)));
    let limit = med * STUTTER_FACTOR;
    for (i, &ms) in recent_ms.iter().enumerate() {
        if ms > limit && ms > 25.0 {
            let x = x_of(i);
            p.line_segment([pos2(x, rect.top() + 2.0), pos2(x, rect.top() + 9.0)], Stroke::new(2.0, RED));
        }
    }
    rect
}

/// Tiny line chart of `data` scaled to its own max (overlay sparkline).
pub fn sparkline(p: &egui::Painter, rect: Rect, data: &[f32], color: Color32) {
    if data.len() < 2 {
        return;
    }
    let med = median(data);
    let ymax = (med * 3.0).max(1.0);
    let n = data.len();
    let pts: Vec<Pos2> = data
        .iter()
        .enumerate()
        .map(|(i, &v)| pos2(rect.left() + rect.width() * i as f32 / (n - 1) as f32, rect.bottom() - (v / ymax).clamp(0.0, 1.0) * rect.height()))
        .collect();
    p.add(egui::Shape::line(pts, Stroke::new(1.2, color)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mmss() {
        assert_eq!(fmt_mmss(0.0), "00:00");
        assert_eq!(fmt_mmss(187.4), "03:07");
        assert_eq!(fmt_mmss(3723.0), "1:02:03");
    }

    #[test]
    fn median_works() {
        assert_eq!(median(&[]), 0.0);
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
    }
}

/// Width `text` takes on one line.
pub fn text_width(ui: &egui::Ui, text: &egui::RichText) -> f32 {
    egui::WidgetText::from(text.clone())
        .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::FontSelection::Default)
        .size()
        .x
}
