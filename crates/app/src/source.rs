//! Snapshot source plumbing: the UI only ever sees `crossbeam_channel::Receiver<model::Snapshot>`
//! plus a [`SourceControl`] to send commands back.
//!
//! The architect plugs the live aggregator in at [`spawn_source`] (see the `live` cfg branch).

use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender};
use model::Snapshot;

/// Callback the source calls after sending a snapshot so the UI wakes up and repaints
/// (typically `move || ctx.request_repaint()`).
pub type Repaint = Arc<dyn Fn() + Send + Sync>;

/// Commands from the UI to the data source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    /// User clicked "Restart as admin". Live source: call `collector::relaunch_as_admin()` and,
    /// on Ok, exit the process. Mock: logs only.
    RestartAsAdmin,
    /// Pause/resume sampling (the UI also stops consuming snapshots while paused).
    SetPaused(bool),
    /// Mock only (F9): advance PmcStatus Running -> NeedsAdmin -> PmuUnavailable -> SessionBusy -> Error.
    CyclePmcStatus,
    /// User confirmed "Measure ceiling". Live source: pause the latency probe, run
    /// `latency::run_calibration` on its own thread, publish `CalibrationState::Running(p)` in the
    /// snapshots meanwhile and `Done(..)`/`Failed(..)` afterwards. Mock: animates a fake run.
    RunCalibration,
    /// Mock only (F10): toggle a "congested" scenario (high DRAM bandwidth). Live: ignore.
    ToggleCongested,
    /// Game mode: choose what to analyse (Auto = foreground app presenting frames).
    SetTarget(model::TargetSel),
    /// Game mode: start a recording of the current target (button).
    StartRecording,
    /// Game mode: stop recording; the source builds a SessionReport, saves it, and publishes it in
    /// `Snapshot.game.last_report`.
    StopRecording,
    /// Global hotkey: start or stop, whichever applies. The source decides (it owns the recording
    /// state) and plays the sound that matches what really happened.
    ToggleRecording,
    /// The app is closing: finish and save a running recording, then end the source thread. The
    /// snapshot channel closes once everything is saved and stopped.
    Shutdown,
}

/// Handle used by the UI to talk to the source thread.
pub struct SourceControl {
    tx: Sender<UiCommand>,
    pub is_mock: bool,
}

impl SourceControl {
    pub fn new(tx: Sender<UiCommand>, is_mock: bool) -> Self {
        Self { tx, is_mock }
    }

    pub fn send(&self, cmd: UiCommand) {
        let _ = self.tx.send(cmd);
    }

    /// A clone of the command sender for threads that talk to the source directly (global hotkey).
    pub fn sender(&self) -> Sender<UiCommand> {
        self.tx.clone()
    }
}

/// Start the snapshot source on its own thread(s).
///
/// `mock == true` (or the `live` feature being off) selects the synthetic source.
/// `repaint` must be invoked after each snapshot is sent.
pub fn spawn_source(mock: bool, repaint: Repaint) -> (Receiver<Snapshot>, SourceControl) {
    #[cfg(feature = "live")]
    if !mock {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let rx = crate::aggregator::spawn(repaint, cmd_rx);
        return (rx, SourceControl::new(cmd_tx, false));
    }
    #[cfg(not(feature = "live"))]
    if !mock {
        log::warn!("built without the `live` feature; using mock data");
    }
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let rx = crate::mock::spawn(repaint, cmd_rx);
    (rx, SourceControl::new(cmd_tx, true))
}
