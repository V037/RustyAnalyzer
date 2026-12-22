//! Dark "instrument panel" palette, egui style and formatting helpers.

use egui::{Color32, CornerRadius, FontId, RichText, Stroke, TextStyle};

pub const BG: Color32 = Color32::from_rgb(0x0B, 0x0E, 0x13);
pub const PANEL: Color32 = Color32::from_rgb(0x13, 0x18, 0x20);
pub const LINE: Color32 = Color32::from_rgb(0x23, 0x2B, 0x36);
pub const TEXT: Color32 = Color32::from_rgb(0xC9, 0xD1, 0xD9);
pub const DIM: Color32 = Color32::from_rgb(0x6E, 0x76, 0x81);
pub const CYAN: Color32 = Color32::from_rgb(0x36, 0xC5, 0xD6);
pub const AMBER: Color32 = Color32::from_rgb(0xF0, 0xA5, 0x00);
pub const RED: Color32 = Color32::from_rgb(0xF8, 0x51, 0x49);
pub const GREEN: Color32 = Color32::from_rgb(0x3F, 0xB9, 0x50);
/// Highlight for the selected process share.
pub const VIOLET: Color32 = Color32::from_rgb(0xA3, 0x71, 0xF7);

pub const ORANGE: Color32 = Color32::from_rgb(0xFF, 0x7A, 0x2F);
pub const YELLOW: Color32 = Color32::from_rgb(0xE8, 0xD4, 0x4D);

pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = PANEL;
    v.extreme_bg_color = BG;
    v.faint_bg_color = Color32::from_rgb(0x16, 0x1C, 0x25);
    v.window_stroke = Stroke::new(1.0, LINE);
    v.hyperlink_color = CYAN;
    v.selection.bg_fill = Color32::from_rgba_unmultiplied(0x36, 0xC5, 0xD6, 60);
    v.selection.stroke = Stroke::new(1.0, CYAN);
    let r = CornerRadius::same(3);
    v.widgets.noninteractive.bg_fill = PANEL;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.bg_fill = Color32::from_rgb(0x1B, 0x22, 0x2D);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x1B, 0x22, 0x2D);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, LINE);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.bg_fill = Color32::from_rgb(0x22, 0x2B, 0x38);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x22, 0x2B, 0x38);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, CYAN);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.bg_fill = Color32::from_rgb(0x2A, 0x35, 0x45);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(0x2A, 0x35, 0x45);
    v.widgets.active.bg_stroke = Stroke::new(1.0, CYAN);
    v.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    v.widgets.active.corner_radius = r;
    v.widgets.open = v.widgets.hovered;
    ctx.set_visuals(v);

    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 4.0);
        s.spacing.button_padding = egui::vec2(8.0, 3.0);
        s.text_styles.insert(TextStyle::Body, FontId::proportional(13.0));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(13.0));
        s.text_styles.insert(TextStyle::Small, FontId::proportional(11.0));
        s.text_styles.insert(TextStyle::Monospace, FontId::monospace(12.5));
    });
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Heat ramp: cyan (0) -> amber (0.5) -> red (1).
pub fn heat(t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        lerp_color(CYAN, AMBER, t * 2.0)
    } else {
        lerp_color(AMBER, RED, (t - 0.5) * 2.0)
    }
}

pub fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

pub fn mono(s: impl Into<String>) -> RichText {
    RichText::new(s).monospace()
}

pub fn dim(s: impl Into<String>) -> RichText {
    RichText::new(s).color(DIM)
}

pub fn dim_mono(s: impl Into<String>) -> RichText {
    RichText::new(s).color(DIM).monospace()
}

/// The italic "est." badge.
pub fn est_badge() -> RichText {
    RichText::new("est.").italics().color(DIM).size(11.0)
}

/// Bytes with binary prefixes, as Windows shows them (labelled GB/MB).
pub fn fmt_bytes(b: u64) -> String {
    let b = b as f64;
    const K: f64 = 1024.0;
    if b >= K * K * K * K {
        format!("{:.2} TB", b / (K * K * K * K))
    } else if b >= K * K * K {
        format!("{:.2} GB", b / (K * K * K))
    } else if b >= K * K {
        format!("{:.1} MB", b / (K * K))
    } else if b >= K {
        format!("{:.0} KB", b / K)
    } else {
        format!("{b:.0} B")
    }
}

/// Bandwidth with decimal prefixes (memory vendors use 1 GB/s = 1e9 B/s).
pub fn fmt_rate(bps: f64) -> String {
    if bps >= 1e9 {
        format!("{:.2} GB/s", bps / 1e9)
    } else if bps >= 1e6 {
        format!("{:.1} MB/s", bps / 1e6)
    } else if bps >= 1e3 {
        format!("{:.0} KB/s", bps / 1e3)
    } else {
        format!("{bps:.0} B/s")
    }
}

/// Plain event/instruction rates: 12.3 M, 4.5 G.
pub fn fmt_count(n: f64) -> String {
    if n >= 1e9 {
        format!("{:.2} G", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.1} M", n / 1e6)
    } else if n >= 1e3 {
        format!("{:.1} k", n / 1e3)
    } else {
        format!("{n:.0}")
    }
}
