//! Bottleneck verdict presentation shared by the process table and the detail pane:
//! kind styling / ranking, the coloured chip and the tooltip / detail body.

use egui::{Color32, FontId, Frame, Margin, Response, RichText, Sense, Stroke, Ui, Vec2, pos2};
use model::{BottleneckInfo, BottleneckKind, Confidence};

use super::theme::*;

/// Neutral dusty mauve, distinct from VIOLET (streaming) and DIM (no verdict).
const MIXED: Color32 = Color32::from_rgb(0xC4, 0x8B, 0xB7);

/// Severity rank: DramBandwidth highest, then DramStreaming, DramLatency, L3Latency, Mixed,
/// Compute, InsufficientData. "No verdict" ranks below all of these (callers use -1).
pub(crate) fn kind_rank(k: BottleneckKind) -> u8 {
    match k {
        BottleneckKind::InsufficientData => 0,
        BottleneckKind::Compute => 1,
        BottleneckKind::Mixed => 2,
        BottleneckKind::L3Latency => 3,
        BottleneckKind::DramLatency => 4,
        BottleneckKind::DramStreaming => 5,
        BottleneckKind::DramBandwidth => 6,
    }
}

/// (short label, long label, colour).
pub(crate) fn kind_style(k: BottleneckKind) -> (&'static str, &'static str, Color32) {
    match k {
        BottleneckKind::InsufficientData => ("no verdict", "Insufficient data", DIM),
        BottleneckKind::Compute => ("compute", "Compute-bound (memory is not the limit)", GREEN),
        BottleneckKind::L3Latency => ("L3 latency", "L3 latency", CYAN),
        BottleneckKind::DramLatency => ("DRAM latency", "DRAM latency (few overlapping misses)", AMBER),
        BottleneckKind::DramStreaming => ("DRAM streaming", "DRAM streaming (overlapping misses, system not saturated)", VIOLET),
        BottleneckKind::DramBandwidth => ("DRAM bandwidth", "DRAM bandwidth (system near its ceiling)", RED),
        BottleneckKind::Mixed => ("Mixed", "Mixed / moderate memory (neither clearly core- nor memory-bound)", MIXED),
    }
}

/// Candidate verdict text ("DRAM latency 1/3") when hysteresis is holding the shown verdict.
pub(crate) fn held_candidate(b: &BottleneckInfo) -> Option<&str> {
    let i = b.reason.find("[candidate: ")?;
    let rest = &b.reason[i + "[candidate: ".len()..];
    Some(rest.split(']').next().unwrap_or(rest))
}

fn chip_color(b: &BottleneckInfo) -> Color32 {
    let base = kind_style(b.kind).2;
    // Slightly faded while hysteresis holds this verdict against a different candidate.
    if held_candidate(b).is_some() { with_alpha(base, 150) } else { base }
}

fn dots(painter: &egui::Painter, right: f32, cy: f32, conf: Confidence, color: Color32) {
    let n = match conf {
        Confidence::Low => 1,
        Confidence::Medium => 2,
        Confidence::High => 3,
    };
    for i in 0..3 {
        let c = if i < n { color } else { with_alpha(color, 50) };
        painter.circle_filled(pos2(right - 20.0 + i as f32 * 6.5, cy), 2.2, c);
    }
}

/// Painter-drawn chip with a 3-dot confidence meter for table cells (no frame/layout pass).
pub(crate) fn chip_cell(ui: &mut Ui, b: &BottleneckInfo) -> Response {
    let (short, _, _) = kind_style(b.kind);
    let color = chip_color(b);
    let galley = ui.painter().layout_no_wrap(short.to_string(), FontId::proportional(12.0), color);
    let size = Vec2::new(galley.size().x + 12.0 + 24.0, 16.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 8.0, with_alpha(color, 28));
    p.rect_stroke(rect, 8.0, Stroke::new(1.0, with_alpha(color, 150)), egui::StrokeKind::Inside);
    p.galley(rect.left_center() + Vec2::new(7.0, -galley.size().y / 2.0), galley, color);
    dots(p, rect.right(), rect.center().y, b.confidence, color);
    resp
}

/// Widget version of the chip (a framed label plus confidence dots) for use outside the table.
/// The returned response senses hover, so `on_hover_ui(|ui| details(ui, b))` works.
pub(crate) fn chip(ui: &mut Ui, b: &BottleneckInfo) -> Response {
    let (short, _, _) = kind_style(b.kind);
    let color = chip_color(b);
    Frame::new()
        .fill(with_alpha(color, 28))
        .stroke(Stroke::new(1.0, with_alpha(color, 150)))
        .corner_radius(8.0)
        .inner_margin(Margin::symmetric(7, 1))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new(short).size(12.0).color(color));
                let (rect, _) = ui.allocate_exact_size(Vec2::new(24.0, 12.0), Sense::hover());
                dots(ui.painter(), rect.right() + 4.0, rect.center().y, b.confidence, color);
            });
        })
        .response
}

/// Tooltip / detail body: verdict, confidence, hysteresis note, exposures, stall bound,
/// DRAM latency used and the full (wrapped) rule text.
pub(crate) fn details(ui: &mut Ui, b: &BottleneckInfo) {
    let (_, long, color) = kind_style(b.kind);
    ui.label(RichText::new(format!("Likely: {long}")).color(color).strong());
    ui.label(dim(format!("confidence {:?} (heuristic estimate, not a measurement)", b.confidence)));
    if let Some(c) = held_candidate(b) {
        ui.label(RichText::new(format!("Held by hysteresis; candidate: {c} (a near-threshold change needs 3 consecutive updates)")).color(AMBER).size(12.0));
    }
    ui.add_space(2.0);
    ui.label(mono(format!("DRAM exposure {:.2} (est., counts prefetches, upper bound on traffic overlap)", b.dram_exposure)));
    ui.label(mono(format!("<= {:.0}% of cycles stalled on DRAM (bounded by IPC)", b.dram_stall_bound * 100.0)));
    ui.label(mono(format!("DRAM latency used: {:.0} ns (idle baseline / curve-expected; loaded median only when congested)", b.dram_ns_used)));
    ui.label(mono(format!("L3 exposure {:.2} (upper bound)", b.l3_exposure)));
    ui.add_space(2.0);
    ui.label(dim("rule that fired:"));
    ui.add(egui::Label::new(&b.reason).wrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rank_is_by_severity() {
        use BottleneckKind::*;
        let order = [InsufficientData, Compute, Mixed, L3Latency, DramLatency, DramStreaming, DramBandwidth];
        for w in order.windows(2) {
            assert!(kind_rank(w[0]) < kind_rank(w[1]));
        }
    }
}
