//! History page: saved session reports, pick two to compare side by side.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use egui::{Frame, Margin, RichText, Stroke};
use egui_extras::{Size, StripBuilder};
use model::SessionReport;

use super::game_style as gs;
use super::report::share_of;
use super::theme::*;
use super::widgets::fmt_mmss;
use super::App;

#[derive(Default)]
pub struct State {
    /// (file, exe, started unix) newest first, from `analysis::store::list`.
    items: Vec<(PathBuf, String, u64)>,
    /// Indices into `items`, at most two, oldest pick first.
    sel: Vec<usize>,
    loaded: HashMap<PathBuf, Result<SessionReport, String>>,
}

impl State {
    /// Rescan the sessions folder (called when the page is entered or on "Refresh").
    pub fn refresh(&mut self) {
        self.items = analysis::store::list();
        self.sel.clear();
        self.loaded.clear();
    }

    fn report(&mut self, idx: usize) -> Option<&SessionReport> {
        let path = self.items.get(idx)?.0.clone();
        let e = self.loaded.entry(path.clone()).or_insert_with(|| analysis::store::load(&path).map_err(|e| e.to_string()));
        e.as_ref().ok()
    }

    fn toggle(&mut self, idx: usize) {
        if let Some(p) = self.sel.iter().position(|&i| i == idx) {
            self.sel.remove(p);
        } else {
            if self.sel.len() == 2 {
                self.sel.remove(0);
            }
            self.sel.push(idx);
        }
    }
}

/// "2026-12-07 14:03 UTC" from unix seconds.
pub fn fmt_utc(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let rem = unix % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, (rem / 60) % 60)
}

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    let mut open: Option<SessionReport> = None;
    let st = &mut app.sessions;
    StripBuilder::new(ui).size(Size::exact(380.0)).size(Size::remainder()).horizontal(|mut strip| {
        strip.cell(|ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Saved sessions").strong().size(14.0));
                if ui.button("Refresh").clicked() {
                    st.refresh();
                }
            });
            ui.label(dim("Click up to two to compare them."));
            ui.add_space(4.0);
            if st.items.is_empty() {
                ui.label(dim("No saved sessions yet. Record one on the Game page."));
            }
            let mut clicked = None;
            egui::ScrollArea::vertical().id_salt("sessions_list").auto_shrink([false, false]).show(ui, |ui| {
                for (i, (_, exe, unix)) in st.items.iter().enumerate() {
                    let age = UNIX_EPOCH + Duration::from_secs(*unix);
                    let text = format!("{exe}   {}   ({})", fmt_utc(*unix), crate::persist::describe_age(age));
                    if ui.selectable_label(st.sel.contains(&i), text).clicked() {
                        clicked = Some(i);
                    }
                }
            });
            if let Some(i) = clicked {
                st.toggle(i);
            }
        });
        strip.cell(|ui| {
            egui::ScrollArea::vertical().id_salt("sessions_detail").auto_shrink([false, false]).show(ui, |ui| detail(ui, st, &mut open));
        });
    });
    if let Some(r) = open {
        app.open_report(Some(r));
    }
}

fn detail(ui: &mut egui::Ui, st: &mut State, open: &mut Option<SessionReport>) {
    // Oldest first so "before" is on the left.
    let mut idx = st.sel.clone();
    idx.sort_by_key(|&i| st.items[i].2);
    let mut reports: Vec<(usize, SessionReport)> = Vec::new();
    for &i in &idx {
        match st.report(i) {
            Some(r) => reports.push((i, r.clone())),
            None => {
                let err = st.loaded.get(&st.items[i].0).and_then(|e| e.as_ref().err()).cloned().unwrap_or_default();
                ui.label(RichText::new(format!("Could not read {}: {err}", st.items[i].1)).color(RED));
            }
        }
    }
    match reports.len() {
        0 => {
            ui.label(dim("Select a session to see it here. Select two to see what changed between them."));
        }
        1 => {
            mini(ui, &reports[0].1, st.items[reports[0].0].2, open);
        }
        _ => {
            ui.columns(2, |cols| {
                for (c, (i, r)) in cols.iter_mut().zip(&reports) {
                    mini(c, r, st.items[*i].2, open);
                }
            });
            ui.add_space(8.0);
            Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(6.0).inner_margin(Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("What changed (older to newer)").strong());
                for line in analysis::compare(&reports[0].1, &reports[1].1) {
                    ui.label(line);
                }
            });
        }
    }
}

fn mini(ui: &mut egui::Ui, r: &SessionReport, unix: u64, open: &mut Option<SessionReport>) {
    let col = gs::color(r.main_verdict);
    Frame::new().fill(PANEL).stroke(Stroke::new(1.0, with_alpha(col, 140))).corner_radius(6.0).inner_margin(Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(&r.exe).strong().size(15.0).color(CYAN));
        ui.label(dim(fmt_utc(unix)));
        ui.add_space(4.0);
        ui.label(RichText::new(gs::title(r.main_verdict)).strong().color(col));
        ui.label(dim(format!("{} \u{b7} {:.0}% of the session", gs::confidence_word(r.confidence), share_of(r, r.main_verdict) * 100.0)));
        ui.add_space(4.0);
        ui.label(mono(format!("duration       {}", fmt_mmss(r.duration_secs))));
        ui.label(mono(format!("average fps    {:.0}", r.fps_avg)));
        ui.label(mono(format!("1% low fps     {:.0}", r.low1_fps)));
        ui.label(mono(format!("graphics card  {:.0}% busy", r.avg_gpu_util * 100.0)));
        ui.label(mono(format!("main thread    {:.0}% busy", r.avg_main_thread_busy * 100.0)));
        if ui.button("Open in Report").clicked() {
            *open = Some(r.clone());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_format() {
        assert_eq!(fmt_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(fmt_utc(1_700_000_000), "2023-11-14 22:13 UTC");
        assert_eq!(fmt_utc(1_709_251_199), "2024-02-29 23:59 UTC");
    }

    #[test]
    fn toggle_keeps_two() {
        let mut s = State::default();
        s.toggle(1);
        s.toggle(2);
        s.toggle(3);
        assert_eq!(s.sel, vec![2, 3]);
        s.toggle(2);
        assert_eq!(s.sel, vec![3]);
    }
}
