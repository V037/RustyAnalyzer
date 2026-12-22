//! Advanced page: raw per-thread counters of the target, plus the technical Latency, Data flow
//! and 5-minute History charts.

use egui::RichText;
use egui_extras::{Column, TableBuilder};
use model::ThreadStat;

use super::theme::*;
use super::{App, charts, flow, latency};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Sub {
    #[default]
    Threads,
    Latency,
    Flow,
    Charts,
}

impl Sub {
    const ALL: [(Sub, &'static str, &'static str); 4] =
        [(Sub::Threads, "Threads", "threads"), (Sub::Latency, "Latency", "latency"), (Sub::Flow, "Data flow", "flow"), (Sub::Charts, "History charts", "charts")];
}

#[derive(Default)]
pub struct State {
    sub: Sub,
}

impl State {
    pub fn from_pref(s: Option<&str>) -> Self {
        Self { sub: Sub::ALL.iter().find(|(_, _, k)| Some(*k) == s).map_or(Sub::Threads, |(v, _, _)| *v) }
    }

    pub fn to_pref(&self) -> &'static str {
        Sub::ALL.iter().find(|(v, _, _)| *v == self.sub).map_or("threads", |(_, _, k)| *k)
    }

    /// The data-flow diagram animates and needs timed repaints.
    pub fn animating(&self) -> bool {
        self.sub == Sub::Flow
    }
}

pub fn show(ui: &mut egui::Ui, app: &mut App) {
    ui.horizontal(|ui| {
        for (v, label, _) in Sub::ALL {
            let sel = app.adv.sub == v;
            let text = if sel { RichText::new(label).color(CYAN).strong() } else { RichText::new(label) };
            if ui.selectable_label(sel, text).clicked() {
                app.adv.sub = v;
            }
        }
    });
    ui.add_space(4.0);
    match app.adv.sub {
        Sub::Threads => threads(ui, app),
        Sub::Latency => latency::show(ui, &mut app.lat, &app.snap, &app.hist, app.now, &app.ctl),
        Sub::Flow => flow::show(ui, &mut app.flow, &app.snap),
        Sub::Charts => charts::show(ui, &app.hist, app.now),
    }
}

/// IPC / MPKI cell text, "-" without counter data.
fn ratio(v: Option<f64>, prec: usize) -> String {
    v.map_or("-".into(), |x| format!("{x:.prec$}"))
}

/// Rough role of a thread from engine naming conventions (Unreal, Unity).
fn role_of(name: Option<&str>, is_main: bool) -> &'static str {
    let n = name.unwrap_or("").to_lowercase();
    if is_main || n == "gamethread" || n == "unitymain" {
        "main"
    } else if n.starts_with("renderthread") || n.contains("render thread") {
        "render"
    } else if n.starts_with("rhithread") {
        "RHI"
    } else if n.contains("worker") {
        "worker"
    } else {
        "-"
    }
}

fn threads(ui: &mut egui::Ui, app: &App) {
    let Some(a) = &app.snap.game.analysis else {
        ui.label(dim("No game is being analysed yet."));
        return;
    };
    ui.label(dim(format!("{} (pid {}): busiest threads. busy = share of one CPU core; IPC = instructions per cycle; MPKI = last-level cache misses per 1000 instructions.", a.exe, a.pid)));
    ui.add_space(4.0);
    let rows: &[ThreadStat] = &a.threads;
    let main_name = a.main_thread_name.as_deref();
    TableBuilder::new(ui)
        .striped(true)
        .column(Column::exact(70.0))
        .column(Column::initial(240.0).at_least(100.0))
        .column(Column::exact(80.0))
        .column(Column::exact(70.0))
        .column(Column::exact(60.0))
        .column(Column::exact(60.0))
        .column(Column::exact(70.0))
        .column(Column::remainder())
        .header(22.0, |mut h| {
            for t in ["Thread", "Name", "Role", "Busy", "Sleep %", "IPC", "MPKI", ""] {
                h.col(|ui| {
                    ui.label(dim(t));
                });
            }
        })
        .body(|body| {
            body.rows(20.0, rows.len(), |mut row| {
                let t = &rows[row.index()];
                row.col(|ui| {
                    ui.label(mono(t.tid.to_string()));
                });
                row.col(|ui| {
                    ui.label(t.name.as_deref().unwrap_or("(unnamed)"));
                });
                let is_main = main_name.is_some_and(|m| t.name.as_deref() == Some(m));
                row.col(|ui| {
                    let role = role_of(t.name.as_deref(), is_main);
                    ui.label(if is_main { RichText::new(role).color(ORANGE) } else { dim(role) });
                });
                row.col(|ui| {
                    ui.label(mono(format!("{:.0}%", t.busy * 100.0)));
                });
                row.col(|ui| {
                    ui.label(mono(format!("{:.0}%", t.sleep_share * 100.0)));
                });
                row.col(|ui| {
                    ui.label(mono(ratio(t.counts.ipc(), 2)));
                });
                row.col(|ui| {
                    ui.label(mono(ratio(t.counts.mpki(), 1)));
                });
                row.col(|ui| {
                    if is_main {
                        ui.label(RichText::new("main thread").color(ORANGE).size(11.5));
                    }
                    if t.is_presenter {
                        ui.label(RichText::new("presents frames").color(CYAN).size(11.5));
                    }
                });
            });
        });
}

#[cfg(test)]
mod tests {
    use super::role_of;

    #[test]
    fn roles() {
        assert_eq!(role_of(Some("GameThread"), false), "main");
        assert_eq!(role_of(Some("RenderThread 0"), false), "render");
        assert_eq!(role_of(Some("RHIThread"), false), "RHI");
        assert_eq!(role_of(Some("Foreground Worker #1"), false), "worker");
        assert_eq!(role_of(Some("Job.Worker 3"), false), "worker");
        assert_eq!(role_of(Some("UnityGfxDeviceWorker"), false), "worker");
        assert_eq!(role_of(None, false), "-");
        assert_eq!(role_of(Some("x"), true), "main");
    }
}
