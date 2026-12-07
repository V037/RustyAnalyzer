//! "Memory board": sockets -> channels -> slots, painted from the SMBIOS data.

use std::collections::BTreeMap;

use egui::{Align2, FontId, Frame, Margin, Rect, RichText, Sense, Stroke, StrokeKind, Vec2, pos2};
use model::{DimmInfo, Snapshot};

use super::theme::*;
use super::{App, ram_parts};

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| show_inner(ui, app));
}

fn show_inner(ui: &mut egui::Ui, app: &mut App) {
    ui.label(RichText::new("Memory board").strong().size(14.0));
    ui.add_space(4.0);
    if !app.have_data {
        ui.label(dim("waiting for data..."));
        return;
    }
    let s = &app.snap;
    let mut tree: BTreeMap<u8, BTreeMap<char, Vec<usize>>> = BTreeMap::new();
    for (i, d) in s.dimms.iter().enumerate() {
        tree.entry(d.socket).or_default().entry(d.channel.unwrap_or('?')).or_default().push(i);
    }
    for (socket, chans) in &tree {
        ui.horizontal(|ui| {
            ui.label(dim_mono(format!("SOCKET {socket}")));
            ui.label(RichText::new("\u{24D8}").color(DIM)).on_hover_text(
                "Per-channel and per-stick numbers are estimates: total traffic is split evenly across populated channels (interleaving assumption), then by capacity within a channel. With one populated channel it is exactly 100% to that channel.",
            );
        });
        let mut empty: Vec<String> = Vec::new();
        for (ch, idxs) in chans {
            if idxs.iter().any(|&i| s.dimms[i].populated) {
                channel_row(ui, s, *socket, *ch, idxs);
                ui.add_space(4.0);
            } else {
                empty.push(ch.to_string());
            }
        }
        if !empty.is_empty() {
            ui.label(dim_mono(format!("CH {}  empty", empty.join(" \u{b7} "))));
            ui.add_space(4.0);
        }
        let populated = chans.values().filter(|v| v.iter().any(|&i| s.dimms[i].populated)).count();
        if populated == 1 && chans.len() > 1 {
            Frame::new()
                .fill(with_alpha(AMBER, 24))
                .stroke(Stroke::new(1.0, with_alpha(AMBER, 140)))
                .corner_radius(3.0)
                .inner_margin(Margin::symmetric(6, 2))
                .show(ui, |ui| {
                    ui.label(RichText::new(format!("Single-channel: ~1/{} bandwidth", chans.len())).color(AMBER).size(11.5));
                })
                .response
                .on_hover_text(format!(
                    "Only one of {n} memory channels has a DIMM, so at most ~1/{n} of the platform's possible bandwidth is available. Populate more channels (matching the board's recommended slots) to enable multi-channel interleaving.",
                    n = chans.len()
                ));
        }
    }

    ui.add_space(10.0);
    ui.separator();
    composition(ui, s);
}

fn channel_row(ui: &mut egui::Ui, s: &Snapshot, socket: u8, ch: char, idxs: &[usize]) {
    let w = ui.available_width();
    let h = 22.0 + 46.0 + 8.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let est = s.channels.iter().find(|c| c.socket == socket && c.channel == ch);
    let have_est = s.est_total_bytes_per_sec.is_some();
    let p = ui.painter();
    p.text(rect.left_top() + Vec2::new(2.0, 2.0), Align2::LEFT_TOP, format!("CH {ch}"), FontId::monospace(12.0), TEXT);
    let right = match (est, have_est) {
        (Some(e), true) => {
            let share = s.est_total_bytes_per_sec.filter(|t| *t > 0.0).map(|t| e.est_bytes_per_sec / t * 100.0).unwrap_or(0.0);
            format!("est. {}  ·  {:.0}% of traffic", fmt_rate(e.est_bytes_per_sec), share)
        }
        (Some(_), false) => "est. n/a (no PMC)".into(),
        (None, _) => "empty".into(),
    };
    p.text(rect.right_top() + Vec2::new(-2.0, 3.0), Align2::RIGHT_TOP, right, FontId::monospace(11.0), DIM);

    let n = idxs.len().max(1) as f32;
    let gap = 6.0;
    let sw = (w - gap * (n - 1.0)) / n;
    let top = rect.top() + 22.0;
    for (k, &i) in idxs.iter().enumerate() {
        let d = &s.dimms[i];
        let r = Rect::from_min_size(pos2(rect.left() + k as f32 * (sw + gap), top), Vec2::new(sw, 46.0));
        let util = est.filter(|_| have_est).map(|e| if e.peak_bytes_per_sec > 0.0 { (e.est_bytes_per_sec / e.peak_bytes_per_sec) as f32 } else { 0.0 });
        let id = ui.make_persistent_id(("slot", socket, ch, i));
        let resp = ui.interact(r, id, Sense::hover());
        slot(ui.painter(), r, d, util, resp.hovered());
        resp.on_hover_ui(|ui| tooltip(ui, s, i, est.map(|e| e.est_bytes_per_sec)));
    }
    // channel utilisation bar
    let bar = Rect::from_min_size(pos2(rect.left(), rect.bottom() - 4.0), Vec2::new(w, 4.0));
    p.rect_filled(bar, 2.0, LINE);
    if let (Some(e), true) = (est, have_est) {
        let u = (e.est_bytes_per_sec / e.peak_bytes_per_sec.max(1.0)).clamp(0.0, 1.0) as f32;
        p.rect_filled(Rect::from_min_size(bar.min, Vec2::new(w * u, 4.0)), 2.0, heat(u));
    }
}

fn slot(p: &egui::Painter, r: Rect, d: &DimmInfo, util: Option<f32>, hovered: bool) {
    let name = match (d.channel, d.slot) {
        (Some(c), Some(sl)) => format!("{c}{sl}"),
        _ => d.device_locator.clone(),
    };
    if !d.populated {
        // ghosted outline
        p.rect_stroke(r, 4.0, Stroke::new(1.0, with_alpha(DIM, 90)), StrokeKind::Inside);
        p.text(r.center() - Vec2::new(0.0, 6.0), Align2::CENTER_CENTER, name, FontId::monospace(12.0), with_alpha(DIM, 140));
        p.text(r.center() + Vec2::new(0.0, 9.0), Align2::CENTER_CENTER, "empty", FontId::proportional(10.5), with_alpha(DIM, 110));
        return;
    }
    let base = match util {
        Some(u) => heat(u.max(0.02)),
        None => DIM,
    };
    p.rect_filled(r, 4.0, with_alpha(base, if util.is_some() { 70 } else { 40 }));
    // utilisation fill from the bottom
    if let Some(u) = util {
        let fh = r.height() * u.clamp(0.0, 1.0);
        p.rect_filled(Rect::from_min_max(pos2(r.left(), r.bottom() - fh), r.right_bottom()), 4.0, with_alpha(heat(u), 120));
    }
    p.rect_stroke(r, 4.0, Stroke::new(if hovered { 2.0 } else { 1.0 }, base), StrokeKind::Inside);
    p.text(r.left_top() + Vec2::new(6.0, 4.0), Align2::LEFT_TOP, name, FontId::monospace(12.5), HI);
    let cap = fmt_bytes(d.capacity_bytes).replace(".00", "");
    p.text(r.right_top() + Vec2::new(-6.0, 4.0), Align2::RIGHT_TOP, cap, FontId::monospace(12.5), HI);
    let speed = if d.configured_speed_mts > 0 { d.configured_speed_mts } else { d.speed_mts };
    let kind = if d.memory_type.is_empty() { "RAM" } else { &d.memory_type };
    p.text(r.left_bottom() + Vec2::new(6.0, -4.0), Align2::LEFT_BOTTOM, format!("{kind}-{speed}"), FontId::monospace(11.0), TEXT);
    if d.registered {
        p.text(r.right_bottom() + Vec2::new(-6.0, -4.0), Align2::RIGHT_BOTTOM, "RDIMM", FontId::monospace(10.5), DIM);
    }
}

const HI: egui::Color32 = egui::Color32::from_rgb(0xF0, 0xF3, 0xF6);

fn tooltip(ui: &mut egui::Ui, s: &Snapshot, idx: usize, ch_est: Option<f64>) {
    let d = &s.dimms[idx];
    ui.label(RichText::new(&d.device_locator).strong());
    if !d.populated {
        ui.label(dim("empty slot"));
        return;
    }
    let row = |ui: &mut egui::Ui, k: &str, v: String| {
        ui.horizontal(|ui| {
            ui.label(dim_mono(format!("{k:<11}")));
            ui.label(mono(v));
        });
    };
    row(ui, "Capacity", fmt_bytes(d.capacity_bytes));
    row(ui, "Type", format!("{}{}", d.memory_type, if d.registered { " registered (RDIMM)" } else { "" }));
    row(ui, "Speed", format!("{} MT/s configured, {} rated", d.configured_speed_mts, d.speed_mts));
    row(ui, "Peak", fmt_rate(d.peak_bytes_per_sec() as f64));
    row(ui, "Ranks", d.ranks.to_string());
    row(ui, "Width", format!("{} bit", d.data_width_bits));
    row(ui, "Vendor", d.manufacturer.clone());
    row(ui, "Part", d.part_number.clone());
    row(ui, "Serial", d.serial_number.clone());
    row(ui, "Bank", d.bank_label.clone());
    if let Some(e) = ch_est.filter(|_| s.est_total_bytes_per_sec.is_some()) {
        // stick share within channel by capacity
        let ch = s.channels.iter().find(|c| c.dimm_indices.contains(&idx));
        let share = ch
            .map(|c| {
                let tot: u64 = c.dimm_indices.iter().map(|&i| s.dimms[i].capacity_bytes).sum();
                if tot > 0 { d.capacity_bytes as f64 / tot as f64 } else { 0.0 }
            })
            .unwrap_or(1.0);
        ui.horizontal(|ui| {
            ui.label(dim_mono(format!("{:<11}", "Traffic")));
            ui.label(mono(fmt_rate(e * share)));
            ui.label(est_badge());
        });
    }
}

fn composition(ui: &mut egui::Ui, s: &Snapshot) {
    ui.label(RichText::new("Memory composition").strong());
    ui.add_space(2.0);
    let m = &s.mem;
    let r = ram_parts(m);
    let mut line = |color: egui::Color32, k: &str, v: u64| {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), Sense::hover());
            ui.painter().rect_filled(rect, 1.0, color);
            ui.label(RichText::new(k).color(DIM));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(mono(fmt_bytes(v)));
            });
        });
    };
    line(CYAN, "In use", r.in_use as u64);
    if r.detailed {
        line(AMBER, "Modified", r.modified as u64);
        line(with_alpha(CYAN, 90), "Standby", r.standby as u64);
        line(LINE, "Free", r.free as u64);
    } else {
        line(LINE, "Available", m.avail_phys);
    }
    line(DIM, "File cache", m.system_cache);
    line(DIM, "Kernel paged", m.kernel_paged);
    line(DIM, "Kernel nonpaged", m.kernel_nonpaged);
    line(DIM, "Commit", m.commit_total);
    line(DIM, "Commit limit", m.commit_limit);
}
