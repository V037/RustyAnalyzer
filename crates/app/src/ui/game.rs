//! Game page: pick what to analyse, record, and the live verdict.

use egui::{Color32, Frame, Margin, RichText, Stroke};
use egui_extras::{Size, StripBuilder};
use model::{Candidate, GameAnalysis, GameVerdict, PmcStatus, RecordingState, TargetSel};

use super::game_style as gs;
use super::theme::*;
use super::widgets::{badge, dot, fmt_mmss, frame_graph, meter, swatch, text_width};
use super::App;
use crate::source::UiCommand;

enum Act {
    SetTarget(TargetSel),
    Record(bool),
    RestartAdmin,
    OpenReport,
}

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    let mut acts: Vec<Act> = Vec::new();
    StripBuilder::new(ui).size(Size::exact(310.0)).size(Size::remainder()).horizontal(|mut strip| {
        strip.cell(|ui| {
            egui::ScrollArea::vertical().id_salt("game_left").auto_shrink([false, false]).show(ui, |ui| {
                picker(ui, app, &mut acts);
                ui.add_space(10.0);
                overlay_toggle(ui, app);
            });
        });
        strip.cell(|ui| {
            egui::ScrollArea::vertical().id_salt("game_right").auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(0.0);
                banners(ui, app, &mut acts);
                record_row(ui, app, &mut acts);
                ui.add_space(8.0);
                live(ui, app);
            });
        });
    });
    for a in acts {
        match a {
            Act::SetTarget(t) => app.set_target(t),
            Act::Record(s) => app.set_recording(s),
            Act::RestartAdmin => app.ctl.send(UiCommand::RestartAsAdmin),
            Act::OpenReport => app.open_report(None),
        }
    }
}

fn card() -> Frame {
    Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(6.0).inner_margin(Margin::same(10))
}

fn picker(ui: &mut egui::Ui, app: &App, acts: &mut Vec<Act>) {
    let g = &app.snap.game;
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("What to analyse").strong().size(14.0));
        ui.add_space(4.0);
        let auto = g.target == TargetSel::Auto;
        if ui.radio(auto, "Auto: the game in front of me").clicked() && !auto {
            acts.push(Act::SetTarget(TargetSel::Auto));
        }
        ui.separator();
        let mut cands: Vec<&Candidate> = g.candidates.iter().collect();
        cands.sort_by(|a, b| {
            b.fps.is_some().cmp(&a.fps.is_some()).then(b.fps.unwrap_or(0.0).total_cmp(&a.fps.unwrap_or(0.0))).then(a.exe.to_lowercase().cmp(&b.exe.to_lowercase()))
        });
        for c in &cands {
            let sel = matches!(&g.target, TargetSel::Exe(e) if e.eq_ignore_ascii_case(&c.exe));
            candidate_row(ui, c, sel, acts);
        }
        if let TargetSel::Exe(e) = &g.target
            && !cands.iter().any(|c| c.exe.eq_ignore_ascii_case(e))
        {
            let _ = ui.radio(true, RichText::new(format!("{e} (not running)")).color(DIM));
        }
        if cands.is_empty() {
            ui.label(dim("No windows found yet."));
        }
        ui.add_space(4.0);
        ui.label(dim("Only apps drawing frames show an FPS number; the others are greyed out."));
    });
}

fn candidate_row(ui: &mut egui::Ui, c: &Candidate, sel: bool, acts: &mut Vec<Act>) {
    let col = if c.fps.is_some() { TEXT } else { DIM };
    let mut tags = vec![match c.fps {
        Some(f) => mono(format!("{f:.0} fps")).color(GREEN),
        None => dim("no frames"),
    }];
    if c.is_foreground {
        tags.push(RichText::new("in front").size(11.0).color(CYAN));
    }
    ui.horizontal(|ui| {
        // A long name is cut short to leave room for the tags; a row wider than the panel would
        // push the right column out of the window.
        let gap = ui.spacing().item_spacing.x;
        let tags_w: f32 = tags.iter().map(|t| text_width(ui, t) + gap).sum();
        let name_w = (ui.available_width() - tags_w - 2.0).max(0.0);
        let resp = ui
            .scope(|ui| {
                ui.set_max_width(name_w);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                ui.radio(sel, RichText::new(&c.exe).color(col))
            })
            .inner
            .on_hover_text(&c.exe);
        if resp.clicked() && !sel {
            acts.push(Act::SetTarget(TargetSel::Exe(c.exe.clone())));
        }
        for t in tags {
            ui.label(t);
        }
    });
    if !c.title.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(22.0);
            ui.add(egui::Label::new(RichText::new(&c.title).size(11.5).color(DIM)).truncate());
        });
    }
}

fn overlay_toggle(ui: &mut egui::Ui, app: &mut App) {
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.checkbox(&mut app.overlay, "Compact overlay");
        ui.label(dim("A small always-on-top box with REC time, FPS, the limit and stutters. It shows over windowed and borderless games, but not over exclusive fullscreen."));
    });
}

/// Error / hardware counter banners. Pushes the Restart-as-admin action.
fn banners(ui: &mut egui::Ui, app: &App, acts: &mut Vec<Act>) {
    let s = &app.snap;
    if let Some(e) = &s.game.frames_error {
        let admin = {
            let l = e.to_lowercase();
            l.contains("admin") || l.contains("access") || l.contains("denied") || l.contains("privilege")
        };
        banner(ui, RED, "Frame capture is not available", e, admin, acts);
    }
    match &s.pmc_status {
        PmcStatus::Running | PmcStatus::Idle => {}
        PmcStatus::NeedsAdmin => banner(
            ui,
            AMBER,
            "Hardware counters need administrator rights",
            "You still get FPS and graphics card load, but not how much the game's main thread waits on RAM speed.",
            true,
            acts,
        ),
        other => {
            let why = super::pmc_reason(other).unwrap_or_default();
            banner(ui, AMBER, "Hardware counters are not available", &format!("{why}. The \"waiting for RAM speed\" split is hidden."), false, acts);
        }
    }
}

fn banner(ui: &mut egui::Ui, color: Color32, title: &str, text: &str, admin_button: bool, acts: &mut Vec<Act>) {
    Frame::new()
        .fill(with_alpha(color, 24))
        .stroke(Stroke::new(1.0, with_alpha(color, 150)))
        .corner_radius(6.0)
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).color(color).strong());
                if admin_button && ui.button("Restart as admin").clicked() {
                    acts.push(Act::RestartAdmin);
                }
            });
            ui.label(RichText::new(text).size(12.0).color(TEXT));
        });
    ui.add_space(6.0);
}

fn record_row(ui: &mut egui::Ui, app: &App, acts: &mut Vec<Act>) {
    let g = &app.snap.game;
    ui.horizontal(|ui| {
        let (text, fill, recording) = match &g.recording {
            RecordingState::Idle => ("Record".to_string(), Color32::from_rgb(0xB0, 0x2E, 0x2A), false),
            RecordingState::Recording { elapsed_secs, .. } => (format!("Stop   REC {}", fmt_mmss(*elapsed_secs)), Color32::from_rgb(0x5A, 0x20, 0x20), true),
        };
        let can = recording || g.analysis.is_some();
        // Painter-drawn button: the bundled fonts have no record/stop symbols.
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(250.0, 46.0), egui::Sense::click());
        let fill = if can && resp.hovered() { fill.gamma_multiply(1.25) } else { fill };
        let alpha = if can { 1.0 } else { 0.4 };
        let p = ui.painter();
        p.rect_filled(rect, 6.0, fill.gamma_multiply(alpha));
        let galley = p.layout_no_wrap(text, egui::FontId::proportional(18.0), Color32::WHITE.gamma_multiply(alpha));
        let total = 28.0 + galley.size().x;
        let x0 = rect.center().x - total / 2.0;
        let c = egui::pos2(x0 + 8.0, rect.center().y);
        if recording {
            p.rect_filled(egui::Rect::from_center_size(c, egui::Vec2::splat(14.0)), 2.0, Color32::WHITE);
        } else {
            p.circle_filled(c, 8.0, Color32::WHITE.gamma_multiply(alpha));
        }
        p.galley(egui::pos2(x0 + 28.0, rect.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
        let resp = if can { resp } else { resp.on_hover_text("Start a game first: nothing is drawing frames yet.") };
        if can && resp.clicked() {
            acts.push(Act::Record(!recording));
        }
        ui.vertical(|ui| {
            ui.label(dim("Hotkey: Ctrl+Shift+F9 (works while the game has focus; you hear a short sound, or an error sound if there is nothing to record)"));
            if recording {
                ui.label(RichText::new("Recording. Play normally; stop when you are done.").size(12.0).color(RED));
            } else if app.report_ready {
                if ui.button(RichText::new("Report ready: open it").color(GREEN)).clicked() {
                    acts.push(Act::OpenReport);
                }
            } else {
                ui.label(dim("Record a few minutes of normal play to get a report."));
            }
        });
    });
}

fn live(ui: &mut egui::Ui, app: &App) {
    let Some(a) = &app.snap.game.analysis else {
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Waiting for a game").size(20.0).strong().color(DIM));
            ui.label(dim("Start the game and play for a few seconds. With \"Auto\" selected RustyAnalyzer follows the game in front of you; or pick one in the list."));
            if app.snap.game.frames_error.is_none() {
                ui.label(dim("Nothing is drawing frames right now."));
            }
        });
        return;
    };
    verdict_card(ui, a);
    ui.add_space(8.0);
    stats_row(ui, a);
    ui.add_space(8.0);
    limit_meter(ui, a);
    if !a.chain.is_empty() {
        ui.add_space(8.0);
        chain_card(ui, a);
    }
    ui.add_space(8.0);
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Frame times").strong());
        frame_graph(ui, &a.frames.recent_ms, 90.0);
        ui.label(dim("Red ticks at the top are stutters (a frame more than 2.5 times the usual)."));
    });
    if !a.warnings.is_empty() {
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            for w in &a.warnings {
                badge(ui, w, AMBER);
            }
        });
    }
    if !a.advice.is_empty() {
        ui.add_space(8.0);
        advice(ui, &a.advice);
    }
}

pub(super) fn advice(ui: &mut egui::Ui, advice: &[model::Advice]) {
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("What would help").strong());
        for ad in advice {
            ui.horizontal_wrapped(|ui| {
                dot(ui, CYAN);
                let mut t = ad.text.clone();
                if let Some((lo, hi)) = ad.fps_range {
                    t.push_str(&format!(" (could reach about {lo:.0} to {hi:.0} fps)"));
                }
                ui.label(t);
            });
        }
    });
}

fn verdict_card(ui: &mut egui::Ui, a: &GameAnalysis) {
    let col = gs::color(a.verdict);
    Frame::new()
        .fill(with_alpha(col, 22))
        .stroke(Stroke::new(1.5, with_alpha(col, 170)))
        .corner_radius(8.0)
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(gs::title(a.verdict)).size(22.0).strong().color(col));
                if gs::show_confidence(a.verdict, a.confidence) {
                    badge(ui, gs::confidence_word(a.confidence), col);
                }
            });
            ui.add_space(2.0);
            if !a.reason.is_empty() {
                ui.label(RichText::new(&a.reason).size(14.0).color(TEXT));
            }
            if let Some(sec) = &a.secondary {
                ui.label(RichText::new(sec).size(13.0).color(CYAN));
            }
            if let Some(cap) = a.gpu_fps_capacity
                && !matches!(a.verdict, GameVerdict::Gpu | GameVerdict::Capped)
            {
                ui.label(RichText::new(format!("Your graphics card could draw about {cap:.0} FPS here.")).size(13.0).color(VIOLET));
            }
            ui.label(dim(format!("Following {}", a.exe)));
        });
}

fn stats_row(ui: &mut egui::Ui, a: &GameAnalysis) {
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{:.0}", a.frames.fps_avg)).monospace().size(34.0).strong().color(HI));
            ui.label(RichText::new("fps").size(16.0).color(DIM));
            ui.add_space(14.0);
            ui.vertical(|ui| {
                if a.frames.frame_ms_p99 > 0.0 {
                    ui.label(format!("1 in 100 frames took longer than {:.0} ms", a.frames.frame_ms_p99));
                    ui.label(dim(format!("slowest 1% run at {:.0} fps or less", a.frames.low1_fps)));
                } else {
                    ui.label(dim("collecting frame times..."));
                }
            });
        });
    });
}

const HI: Color32 = Color32::from_rgb(0xF0, 0xF3, 0xF6);

/// The two independent bars (they run in parallel, so never stacked into one).
pub(super) fn limit_meter(ui: &mut egui::Ui, a: &GameAnalysis) {
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Limit meter").strong());
        ui.label(dim("Two separate limits. Whichever is close to full is holding the game back."));
        ui.add_space(4.0);
        limit_bars(ui, a.gpu.util, a.main_thread_busy, a.main_thread_name.as_deref(), a.ram_share_range, a.main_thread_ram_share);
    });
}

/// Shared by the live card and the report averages. `ram_range` is the honest (low, high) share of
/// the main thread's time waiting on RAM; `ram_upper` is the old upper bound used as a fallback.
pub(super) fn limit_bars(ui: &mut egui::Ui, gpu: f32, main_busy: f32, main_name: Option<&str>, ram_range: Option<(f32, f32)>, ram_upper: Option<f32>) {
    let main_label = match main_name {
        Some(n) if !n.is_empty() => format!("Game's main thread busy ({n})"),
        _ => "Game's main thread busy".to_string(),
    };
    // The split inside the bar uses the midpoint of the range.
    let split = ram_range.map(|(lo, hi)| (lo + hi) / 2.0).or(ram_upper);
    meter(ui, "Graphics card busy", gpu, VIOLET, None).on_hover_text("How busy the busiest part of the graphics card is with this game.");
    meter(ui, &main_label, main_busy, ORANGE, split.map(|s| (s, CYAN)))
        .on_hover_text("How much of the time the game's main CPU thread is working (or waiting) instead of idle.");
    match split {
        Some(_) => {
            let text = match (ram_range, ram_upper) {
                (Some((lo, hi)), _) => format!("waiting for RAM speed: about {:.0}\u{2013}{:.0}% of that time", lo * 100.0, hi * 100.0),
                (None, Some(u)) => format!("waiting for RAM speed: up to {:.0}% of that time", u * 100.0),
                (None, None) => String::new(),
            };
            ui.horizontal_wrapped(|ui| {
                ui.add_space(190.0);
                swatch(ui, ORANGE);
                ui.label(dim("thinking"));
                swatch(ui, CYAN);
                ui.label(dim(text));
            });
        }
        None => {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(190.0);
                ui.label(dim("The split into thinking and waiting for RAM speed needs hardware counters."));
            });
        }
    }
}

const CHAIN_COLORS: [Color32; 4] = [ORANGE, AMBER, CYAN, GREEN];

/// Colour of chain part `i` (the graphics card part is always violet).
fn chain_color(label: &str, i: usize) -> Color32 {
    if label.to_lowercase().contains("graphics") { VIOLET } else { CHAIN_COLORS[i % CHAIN_COLORS.len()] }
}

/// "Where each frame's time goes": one frame as a timeline of consecutive steps; a step that runs
/// in parallel with the previous one is drawn thinner, beneath it.
fn chain_card(ui: &mut egui::Ui, a: &GameAnalysis) {
    card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Where each frame's time goes").strong());
        ui.add_space(4.0);
        chain_bar(ui, a.frames.frame_ms_avg, &a.chain);
    });
}

pub(super) fn chain_bar(ui: &mut egui::Ui, frame_ms: f32, chain: &[model::ChainPart]) {
    use egui::{Align2, FontId, Rect, Sense, StrokeKind, pos2, vec2};
    // Lay out: (start_ms, ms, parallel) per part.
    let mut cursor = 0.0f32;
    let mut prev_start = 0.0f32;
    let mut laid: Vec<(f32, f32, bool)> = Vec::new();
    for c in chain {
        let ms = c.ms.max(0.0);
        if c.parallel && !laid.is_empty() {
            laid.push((prev_start, ms, true));
        } else {
            prev_start = cursor;
            laid.push((cursor, ms, false));
            cursor += ms;
        }
    }
    let span = laid.iter().map(|(s, m, _)| s + m).fold(frame_ms, f32::max).max(1.0);
    let has_par = laid.iter().any(|l| l.2);
    let (bar_h, par_h) = (22.0, 11.0);
    let h = 16.0 + bar_h + if has_par { par_h + 3.0 } else { 0.0 } + 4.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let p = ui.painter_at(rect.expand(2.0));
    let x_of = |ms: f32| rect.left() + rect.width() * (ms / span);
    let top = rect.top() + 16.0;
    p.rect_filled(Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), top + bar_h)), 3.0, BG);
    for (i, ((start, ms, par), part)) in laid.iter().zip(chain).enumerate() {
        let col = chain_color(&part.label, i);
        let (y0, hh) = if *par { (top + bar_h + 3.0, par_h) } else { (top, bar_h) };
        let r = Rect::from_min_max(pos2(x_of(*start), y0), pos2(x_of(start + ms).max(x_of(*start) + 1.0), y0 + hh));
        p.rect_filled(r, 2.0, with_alpha(col, if *par { 170 } else { 210 }));
        if r.width() > 38.0 {
            p.text(r.center(), Align2::CENTER_CENTER, format!("{ms:.0} ms"), FontId::monospace(if *par { 9.5 } else { 11.0 }), Color32::BLACK);
        }
    }
    p.rect_stroke(Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), top + bar_h)), 3.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
    // Dashed marker at the frame length.
    let fx = x_of(frame_ms);
    p.add(egui::Shape::dashed_line(&[pos2(fx, top - 3.0), pos2(fx, rect.bottom())], Stroke::new(1.5, HI), 4.0, 3.0));
    let (anchor, fx_text) = if fx > rect.right() - 90.0 { (Align2::RIGHT_TOP, fx - 4.0) } else { (Align2::LEFT_TOP, fx + 4.0) };
    p.text(pos2(fx_text, rect.top()), anchor, format!("frame {frame_ms:.0} ms"), FontId::monospace(10.5), HI);
    resp.on_hover_text("Steps that run one after another add up to the frame time.");
    ui.horizontal_wrapped(|ui| {
        for (i, part) in chain.iter().enumerate() {
            swatch(ui, chain_color(&part.label, i));
            let note = if part.parallel { " (in parallel)" } else { "" };
            ui.label(dim(format!("{} {:.0} ms{note}", part.label, part.ms)));
            ui.add_space(6.0);
        }
    });
}
