//! Animated data-flow diagram: DRAM sticks -> memory controller -> L3 -> L2/L1 -> cores.
//! Particle density follows a log scale of the rate on each link.

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2, pos2};
use model::{PmcStatus, ProcKey, Snapshot};

use super::pmc_reason;
use super::theme::*;

/// Fixed particle pool per link; density decides how many are visible.
const POOL: usize = 48;
/// Fallback DRAM latency for the stall estimate when the probe has no data.
const DRAM_NS_FALLBACK: f64 = 90.0;

pub struct State {
    pub reduced_motion: bool,
    phase: f32,
}

impl Default for State {
    fn default() -> Self {
        Self { reduced_motion: false, phase: 0.0 }
    }
}

fn density(rate: f64, per: f64) -> f32 {
    // log scale: 1 unit/s -> ~0, `per` * 1e4.5 -> 1
    ((1.0 + rate / per).log10() / 4.5).clamp(0.0, 1.0) as f32
}

fn hash(i: usize, k: f32, off: f32) -> f32 {
    (i as f32 * k + off).fract()
}

struct Link {
    a: Pos2,
    b: Pos2,
    density: f32,
    /// Fraction (0..1) of particles drawn in the highlight colour.
    share: f32,
    color: Color32,
}

fn draw_link(p: &egui::Painter, l: &Link, phase: f32, active: bool) {
    let w = 1.0 + 3.0 * l.density;
    p.line_segment([l.a, l.b], Stroke::new(w, with_alpha(if active { l.color } else { DIM }, if active { 40 } else { 30 })));
    if !active {
        return;
    }
    for i in 0..POOL {
        if hash(i, 0.618_034, 0.0) >= l.density {
            continue;
        }
        let t = (phase + i as f32 / POOL as f32).fract();
        let pos = l.a.lerp(l.b, t);
        let hl = hash(i, 0.381_966, 0.13) < l.share;
        if hl {
            p.circle_filled(pos, 3.4, VIOLET);
        } else {
            p.circle_filled(pos, 2.2, with_alpha(l.color, 220));
        }
    }
}

fn node(p: &egui::Painter, r: Rect, title: &str, lines: &[String], accent: Color32, active: bool) {
    let c = if active { accent } else { DIM };
    p.rect_filled(r, 6.0, with_alpha(c, 18));
    p.rect_stroke(r, 6.0, Stroke::new(1.2, with_alpha(c, 170)), StrokeKind::Inside);
    p.text(r.center_top() + Vec2::new(0.0, 8.0), Align2::CENTER_TOP, title, FontId::proportional(13.5), if active { TEXT } else { DIM });
    for (i, l) in lines.iter().enumerate() {
        p.text(r.center_top() + Vec2::new(0.0, 30.0 + i as f32 * 15.0), Align2::CENTER_TOP, l, FontId::monospace(11.0), DIM);
    }
}

fn label(p: &egui::Painter, at: Pos2, lines: &[String], color: Color32) {
    let font = FontId::monospace(11.0);
    let mut y = at.y;
    for (i, l) in lines.iter().enumerate() {
        let c = if i == 0 { color } else { DIM };
        let g = p.layout_no_wrap(l.clone(), font.clone(), c);
        let gs = g.size();
        let r = Rect::from_center_size(pos2(at.x, y + gs.y / 2.0), gs + Vec2::new(8.0, 2.0));
        p.rect_filled(r, 3.0, with_alpha(BG, 220));
        p.galley(r.center() - gs / 2.0, g, c);
        y += gs.y + 2.0;
    }
}

pub fn show(ui: &mut egui::Ui, st: &mut State, snap: &Snapshot, selected: Option<ProcKey>) {
    let running = snap.pmc_status == PmcStatus::Running;
    let dt = ui.ctx().input(|i| i.stable_dt).min(0.1);
    if !st.reduced_motion {
        st.phase = (st.phase + dt * 0.22).fract();
    }

    ui.horizontal(|ui| {
        ui.checkbox(&mut st.reduced_motion, "Reduced motion");
        ui.label(theme_dim("particle density: log scale of rate (1 MB/s ... 30 GB/s)"));
        if let Some(r) = pmc_reason(&snap.pmc_status) {
            ui.label(RichText::new(format!("flow unavailable: {r}")).color(AMBER).size(12.0));
        }
    });

    // Measured loaded DRAM / L3 latency from the probe (fallback: assumed ~90 ns).
    let dram_ns = snap.latency.as_ref().map_or(DRAM_NS_FALLBACK, |l| l.dram_ns);
    let l3_ns = snap.latency.as_ref().and_then(|l| l.l3).map(|l| l.ns);
    let ns_tag = if snap.latency.is_some() { "measured" } else { "assumed" };
    let total_bw = snap.est_total_bytes_per_sec.filter(|_| running).unwrap_or(0.0);
    let pt = snap.pmc_total_per_sec.filter(|_| running);
    let (misses, refs, instr, cycles) = pt.map(|c| (c.llc_misses as f64, c.llc_references as f64, c.instructions as f64, c.cycles as f64)).unwrap_or_default();
    let sel_row = selected.and_then(|k| snap.processes.iter().find(|r| r.mem.key == k));
    let sel_bw = sel_row.and_then(|r| r.est_bytes_per_sec).filter(|_| running).unwrap_or(0.0);
    let sel_instr = sel_row.and_then(|r| r.pmc).filter(|_| running).map(|c| c.instructions as f64).unwrap_or(0.0);
    let share_bw = if total_bw > 0.0 { (sel_bw / total_bw) as f32 } else { 0.0 };
    let share_instr = if instr > 0.0 { (sel_instr / instr) as f32 } else { 0.0 };

    let size = ui.available_size();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(size.x, (size.y - 28.0).max(200.0)), Sense::hover());
    let p = ui.painter_at(rect);
    let fx = |f: f32| rect.left() + rect.width() * f;
    let cy = rect.center().y;
    let bh = (rect.height() * 0.5).clamp(150.0, 360.0);

    // Nodes.
    let col_w = rect.width() * 0.13;
    let mk = |f: f32| Rect::from_center_size(pos2(fx(f), cy), Vec2::new(col_w, bh));
    let mc = mk(0.31);
    let l3 = mk(0.52);
    let l2 = mk(0.72);
    let cores = mk(0.91);

    // DRAM sticks column.
    let pop: Vec<usize> = (0..snap.dimms.len()).filter(|&i| snap.dimms[i].populated).collect();
    let n = pop.len().max(1);
    let sh = (bh / n as f32 - 6.0).clamp(30.0, 56.0);
    let total_h = n as f32 * (sh + 6.0) - 6.0;
    let dram_x = fx(0.09);
    let stick_w = col_w;
    let dram_label_y = cy - total_h / 2.0 - 22.0;
    p.text(pos2(dram_x, dram_label_y), Align2::CENTER_CENTER, "DRAM sticks", FontId::proportional(13.5), TEXT);

    let mut links: Vec<Link> = Vec::new();
    let mut labels: Vec<(Pos2, Vec<String>, Color32)> = Vec::new();
    for (k, &i) in pop.iter().enumerate() {
        let d = &snap.dimms[i];
        let y = cy - total_h / 2.0 + k as f32 * (sh + 6.0);
        let r = Rect::from_min_size(pos2(dram_x - stick_w / 2.0, y), Vec2::new(stick_w, sh));
        let ch = snap.channels.iter().find(|c| c.dimm_indices.contains(&i));
        let stick_bw = ch
            .map(|c| {
                let tot: u64 = c.dimm_indices.iter().map(|&j| snap.dimms[j].capacity_bytes).sum();
                c.est_bytes_per_sec * if tot > 0 { d.capacity_bytes as f64 / tot as f64 } else { 1.0 }
            })
            .filter(|_| running)
            .unwrap_or(0.0);
        let name = format!("{} {}", d.device_locator, fmt_bytes(d.capacity_bytes).replace(".00", ""));
        let sub = if running { format!("{} est.", fmt_rate(stick_bw)) } else { "n/a".into() };
        node(&p, r, &name, &[sub], heat(density(stick_bw, 1e6)), running);
        let a = pos2(r.right(), r.center().y);
        let frac = if n > 1 { k as f32 / (n - 1) as f32 } else { 0.5 };
        let b = pos2(mc.left(), mc.top() + 24.0 + frac * (mc.height() - 48.0));
        links.push(Link { a, b, density: density(stick_bw, 1e6), share: share_bw, color: heat(density(stick_bw, 1e6)) });
    }
    if pop.is_empty() {
        p.text(pos2(dram_x, cy), Align2::CENTER_CENTER, "no populated slots", FontId::proportional(12.0), DIM);
    }

    // Main chain links.
    let chain = [
        (&mc, &l3, total_bw, share_bw, 1e6),
        (&l3, &l2, refs * 64.0, share_bw, 1e6),
        (&l2, &cores, instr, share_instr, 1e6),
    ];
    for (a, b, rate, share, per) in chain {
        let d = density(rate, per);
        links.push(Link { a: pos2(a.right(), cy), b: pos2(b.left(), cy), density: d, share, color: heat(d) });
    }
    // Instruction link is not DRAM traffic: keep it cyan.
    if let Some(l) = links.last_mut() {
        l.color = CYAN;
    }
    for l in &links {
        draw_link(&p, l, st.phase, running);
    }

    // Nodes (drawn after links so boxes sit on top).
    let miss_pct = if refs > 0.0 { misses / refs * 100.0 } else { 0.0 };
    node(&p, mc, "Mem. controller", &[format!("{} ch populated", snap.channels.len()), if running { format!("{} est.", fmt_rate(total_bw)) } else { "n/a".into() }, format!("DRAM {dram_ns:.0} ns")], AMBER, running);
    node(&p, l3, "L3 (LLC)", &[if running { format!("{}/s refs", fmt_count(refs)) } else { "n/a".into() }, if running { format!("{miss_pct:.1}% miss") } else { String::new() }, l3_ns.map_or(String::new(), |n| format!("hit {n:.0} ns"))], CYAN, running);
    node(&p, l2, "L2 / L1", &[if running { format!("IPC {:.2}", if cycles > 0.0 { instr / cycles } else { 0.0 }) } else { "n/a".into() }], CYAN, running);
    node(&p, cores, "Cores", &[format!("{} logical CPUs", snap.logical_cpus)], GREEN, true);

    // Core grid: lit squares = overall CPU load (sum of per-process CPU%).
    let ncpu = snap.logical_cpus.max(1) as usize;
    let load: f32 = snap.processes.iter().filter(|r| r.mem.key.pid != 0).map(|r| r.mem.cpu_percent).sum::<f32>() / (100.0 * ncpu as f32);
    let lit = (load.clamp(0.0, 1.0) * ncpu as f32).round() as usize;
    let cols = 7usize;
    let cell = (col_w - 24.0) / cols as f32;
    let gx = cores.left() + 12.0;
    let gy = cores.top() + 66.0;
    for i in 0..ncpu {
        let r = Rect::from_min_size(pos2(gx + (i % cols) as f32 * cell, gy + (i / cols) as f32 * cell), Vec2::splat(cell - 3.0));
        p.rect_filled(r, 2.0, if i < lit { with_alpha(GREEN, 200) } else { LINE });
    }
    p.text(pos2(cores.center().x, cores.bottom() - 12.0), Align2::CENTER_CENTER, format!("load {:.0}%", load * 100.0), FontId::monospace(11.0), DIM);

    // Link labels (above each chain link).
    let stall = misses * dram_ns * 1e-9;
    let yl = cy - bh / 2.0 - 58.0;
    let lab = |a: &Rect, b: &Rect| pos2((a.right() + b.left()) / 2.0, yl);
    if running {
        labels.push((lab(&mc, &l3), vec![format!("{} est.", fmt_rate(total_bw)), format!("{}/s misses", fmt_count(misses)), format!("stall ~{stall:.2} cores est."), format!("DRAM {dram_ns:.0} ns {ns_tag}")], heat(density(total_bw, 1e6))));
        labels.push((lab(&l3, &l2), {
            let mut v = vec![format!("{} est.", fmt_rate(refs * 64.0)), format!("{}/s LLC refs", fmt_count(refs))];
            if let Some(n) = l3_ns {
                v.push(format!("L3 hit {n:.0} ns {ns_tag}"));
            }
            v
        }, CYAN));
        labels.push((lab(&l2, &cores), vec![format!("{}/s instr", fmt_count(instr)), format!("{}/s cycles", fmt_count(cycles))], CYAN));
    } else {
        for (a, b) in [(&mc, &l3), (&l3, &l2), (&l2, &cores)] {
            labels.push((lab(a, b), vec!["n/a".into()], DIM));
        }
    }
    for (at, lines, c) in &labels {
        label(&p, *at, lines, *c);
    }

    // Footer.
    let foot = rect.left_bottom() + Vec2::new(0.0, -2.0);
    p.text(foot, Align2::LEFT_BOTTOM, format!("stall estimate = LLC misses/s x {dram_ns:.0} ns ({ns_tag} loaded DRAM latency; core-seconds per second, overlapping misses not modelled)"), FontId::proportional(11.0), DIM);
    match (sel_row, running) {
        (Some(r), true) => {
            let t = format!("selected: {}  {} est. = {:.1}% of DRAM traffic", r.mem.name, fmt_rate(sel_bw), share_bw * 100.0);
            p.text(rect.right_bottom() + Vec2::new(0.0, -2.0), Align2::RIGHT_BOTTOM, t, FontId::proportional(12.0), VIOLET);
        }
        _ => {
            p.text(rect.right_bottom() + Vec2::new(0.0, -2.0), Align2::RIGHT_BOTTOM, "select a process in the table to highlight its share (violet)", FontId::proportional(11.0), DIM);
        }
    }
}

fn theme_dim(s: &str) -> RichText {
    dim(s).size(11.5)
}
