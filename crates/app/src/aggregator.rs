//! Live data source. Joins:
//! - `collector` (1 Hz, no admin): RAM totals, slots, processes
//! - `pmc` (4 Hz, admin): per-process hardware counters
//! - `latency` (every 2 s, no admin): pointer-chase latency probe, on-demand ceiling calibration
//! - `frames` (ETW present events), GPU/pressure/window samplers and `analysis` (game mode, see `game`)
//!
//! into `model::Snapshot`s for the UI, running the bottleneck classifier on the way.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{Receiver, Sender, after, bounded, never, select};
use model::{
    BandwidthCeiling, CalibrationState, ChannelEstimate, DimmInfo, LatencySample, PmcCounts, PmcSample, PmcStatus,
    ProcKey, ProcessRow, Saturation, Snapshot, CongestionLevel,
};

mod game;

use crate::persist;
use crate::source::{Repaint, UiCommand};
use crate::ui::hotkey::{self, Cue};

const TICK: Duration = Duration::from_millis(1000);

pub fn spawn(repaint: Repaint, cmd_rx: Receiver<UiCommand>) -> Receiver<Snapshot> {
    let (tx, rx) = bounded::<Snapshot>(4);
    std::thread::Builder::new()
        .name("aggregator".into())
        .spawn(move || {
            let mut a = Aggregator::new();
            a.run(&tx, repaint, cmd_rx);
            // Every way out of the loop ends here, so closing the app never loses a recording.
            a.stop_recording();
            drop(a);
            // Closing the snapshot channel last tells the UI that saving is done.
            drop(tx);
        })
        .expect("spawn aggregator thread");
    rx
}

struct Aggregator {
    sys: collector::SystemInfo,
    dimms: Vec<DimmInfo>,
    mem: collector::MemSampler,
    procs: collector::ProcessSampler,

    pmc_session: Option<pmc::PmcSession>,
    pmc_rx: Option<Receiver<PmcSample>>,
    pmc_status: PmcStatus,
    pending_pmc: Vec<PmcSample>,

    probe: latency::LatencyProbe,
    probe_rx: Receiver<LatencySample>,
    latency: Option<LatencySample>,

    classifier: latency::classify::Classifier,

    calibration: CalibrationState,
    fingerprint: persist::Fingerprint,
    /// Progress (0..1) written by the calibration thread.
    calib_progress: Arc<Mutex<f32>>,
    calib_rx: Option<Receiver<Result<BandwidthCeiling, String>>>,

    paused: bool,
    game: game::GameState,
}

impl Aggregator {
    fn new() -> Self {
        let sys = collector::system_info();
        let dimms = match collector::read_dimms() {
            Ok(d) => with_inferred_empty_slots(d, &sys.cpu_name),
            Err(e) => {
                log::warn!("read_dimms failed: {e}");
                Vec::new()
            }
        };
        let (pmc_session, pmc_rx, pmc_status) = if collector::is_elevated() {
            match pmc::PmcSession::start(pmc::PmcConfig::default()) {
                Ok((s, rx)) => (Some(s), Some(rx), PmcStatus::Running),
                Err(status) => {
                    log::warn!("pmc session failed: {status:?}");
                    (None, None, status)
                }
            }
        } else {
            (None, None, PmcStatus::NeedsAdmin)
        };
        let (probe, probe_rx) = latency::LatencyProbe::start(latency::ProbeConfig::default());
        let fingerprint = persist::Fingerprint::new(&sys.cpu_name, sys.logical_cpus, &dimms);
        let calibration = match persist::load(&fingerprint) {
            Some((c, _)) => CalibrationState::Done(c),
            None => CalibrationState::NotRun,
        };
        Self {
            fingerprint,
            sys,
            dimms,
            mem: collector::MemSampler::new(),
            procs: collector::ProcessSampler::new(),
            pmc_session,
            pmc_rx,
            pmc_status,
            pending_pmc: Vec::new(),
            probe,
            probe_rx,
            latency: None,
            classifier: latency::classify::Classifier::new(),
            calibration,
            calib_progress: Arc::new(Mutex::new(0.0)),
            calib_rx: None,
            paused: false,
            game: game::GameState::new(),
        }
    }

    fn run(&mut self, tx: &Sender<Snapshot>, repaint: Repaint, cmd_rx: Receiver<UiCommand>) {
        let never_pmc = never();
        let never_cal = never();
        let never_frames = never();
        let mut deadline = Instant::now();
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            let pmc_sel = self.pmc_rx.clone();
            let cal_sel = self.calib_rx.clone();
            let frames_sel = self.game.frame_rx.clone();
            select! {
                recv(pmc_sel.as_ref().unwrap_or(&never_pmc)) -> msg => match msg {
                    Ok(s) => self.pending_pmc.push(s),
                    Err(_) => {
                        // Session died: keep running without counters.
                        if self.pmc_status == PmcStatus::Running {
                            self.pmc_status = PmcStatus::Error("counter session stopped unexpectedly".into());
                        }
                        self.pmc_rx = None;
                        self.pmc_session = None;
                    }
                },
                recv(frames_sel.as_ref().unwrap_or(&never_frames)) -> msg => match msg {
                    Ok(batch) => self.game.on_frames(&batch),
                    Err(_) => self.game.on_frames_closed(),
                },
                recv(self.probe_rx) -> msg => if let Ok(s) = msg { self.latency = Some(s) },
                recv(cal_sel.as_ref().unwrap_or(&never_cal)) -> msg => {
                    self.calib_rx = None;
                    self.probe.set_paused(self.game.is_recording());
                    self.calibration = match msg {
                        Ok(Ok(c)) => {
                            log::info!("calibration: read {:.2} GB/s, copy {:.2} GB/s", c.read_bps / 1e9, c.copy_bps / 1e9);
                            persist::save(&self.fingerprint, &c);
                            CalibrationState::Done(c)
                        }
                        Ok(Err(e)) => CalibrationState::Failed(e),
                        Err(_) => CalibrationState::Failed("calibration thread panicked".into()),
                    };
                },
                recv(cmd_rx) -> cmd => match cmd {
                    Ok(UiCommand::Shutdown) | Err(_) => return, // UI gone; Drop stops pmc + probe.
                    Ok(c) => self.command(c),
                },
                recv(after(wait)) -> _ => {}
            }
            if Instant::now() < deadline {
                continue;
            }
            deadline = Instant::now() + TICK;
            let samples = std::mem::take(&mut self.pending_pmc);
            if self.paused {
                continue;
            }
            let t0 = Instant::now();
            let snap = self.build_snapshot(&samples);
            log::debug!("aggregator: build_snapshot {:.2} ms ({} processes)", t0.elapsed().as_secs_f64() * 1e3, snap.processes.len());
            if tx.send(snap).is_err() {
                return;
            }
            repaint();
        }
    }

    fn command(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::RestartAsAdmin => match collector::relaunch_as_admin() {
                Ok(()) => {
                    self.stop_recording();
                    // Stop the ETW sessions cleanly before exiting.
                    drop(self.pmc_session.take());
                    self.game.shutdown();
                    std::process::exit(0);
                }
                Err(e) => log::warn!("relaunch as admin failed: {e}"),
            },
            UiCommand::SetPaused(p) => self.paused = p,
            UiCommand::RunCalibration => {
                if self.game.is_recording() {
                    log::info!("calibration ignored: a game session is being recorded");
                } else {
                    self.start_calibration();
                }
            }
            UiCommand::CyclePmcStatus | UiCommand::ToggleCongested => {} // mock only
            UiCommand::Shutdown => {} // handled in `run`
            UiCommand::SetTarget(sel) => self.game.set_target(sel),
            UiCommand::StartRecording => {
                self.start_recording();
            }
            UiCommand::StopRecording => self.stop_recording(),
            UiCommand::ToggleRecording => {
                let cue = if self.game.is_recording() {
                    self.stop_recording();
                    Cue::Stopped
                } else if self.start_recording() {
                    Cue::Started
                } else {
                    Cue::Failed
                };
                hotkey::play(cue);
            }
        }
    }

    /// True if a recording was started.
    fn start_recording(&mut self) -> bool {
        if self.paused {
            // Nothing is sampled while paused, so the recording would stay empty.
            log::info!("recording ignored: the app is paused");
            return false;
        }
        if self.calib_rx.is_some() {
            log::info!("recording ignored: calibration is running");
            return false;
        }
        let started = self.game.start_recording();
        if started {
            // The latency probe pins a core and would disturb the game.
            self.probe.set_paused(true);
        }
        started
    }

    /// Finish and save a running recording (no-op otherwise).
    fn stop_recording(&mut self) {
        if self.game.stop_recording() && self.calib_rx.is_none() {
            self.probe.set_paused(false);
        }
    }

    fn start_calibration(&mut self) {
        if self.calib_rx.is_some() {
            return; // already running
        }
        // The probe would disturb (and be disturbed by) the benchmark; calibration runs its own chase.
        self.probe.set_paused(true);
        *self.calib_progress.lock().unwrap_or_else(|e| e.into_inner()) = 0.0;
        self.calibration = CalibrationState::Running(0.0);
        let (done_tx, done_rx) = bounded(1);
        let progress = self.calib_progress.clone();
        std::thread::Builder::new()
            .name("calibration".into())
            .spawn(move || {
                let r = latency::run_calibration(&|p| {
                    *progress.lock().unwrap_or_else(|e| e.into_inner()) = p;
                });
                let _ = done_tx.send(r);
            })
            .expect("spawn calibration thread");
        self.calib_rx = Some(done_rx);
    }

    fn build_snapshot(&mut self, samples: &[PmcSample]) -> Snapshot {
        let t_mem = Instant::now();
        let mem_totals = self.mem.sample();
        let t_proc = Instant::now();
        let proc_mem = self.procs.sample();
        log::debug!(
            "aggregator: mem sample {:.2} ms, process sample {:.2} ms",
            (t_proc - t_mem).as_secs_f64() * 1e3,
            t_proc.elapsed().as_secs_f64() * 1e3
        );
        let running = self.pmc_status == PmcStatus::Running;

        if let CalibrationState::Running(_) = self.calibration {
            let p = *self.calib_progress.lock().unwrap_or_else(|e| e.into_inner());
            self.calibration = CalibrationState::Running(p);
        }

        // Sum PMC samples received since the last tick, then normalise to per-second.
        let mut secs = 0.0f64;
        let mut per_key: HashMap<ProcKey, PmcCounts> = HashMap::new();
        let mut total = PmcCounts::default();
        let mut events_lost = 0;
        for s in samples {
            secs += s.interval.as_secs_f64();
            total.add(&s.total);
            events_lost += s.events_lost;
            for (k, c) in &s.per_process {
                per_key.entry(*k).or_default().add(c);
            }
        }
        let have_pmc = running && secs > 0.0;
        let per_sec = |c: &PmcCounts| PmcCounts {
            llc_misses: (c.llc_misses as f64 / secs) as u64,
            llc_references: (c.llc_references as f64 / secs) as u64,
            instructions: (c.instructions as f64 / secs) as u64,
            cycles: (c.cycles as f64 / secs) as u64,
        };
        // Fallback index by pid for entries whose create_time could not be resolved.
        let mut by_pid: HashMap<u32, PmcCounts> = HashMap::new();
        for (k, c) in &per_key {
            if k.create_time == 0 {
                by_pid.entry(k.pid).or_default().add(c);
            }
        }

        let mut processes: Vec<ProcessRow> = proc_mem
            .into_iter()
            .map(|m| {
                let pmc = have_pmc.then(|| {
                    let mut c = per_key.get(&m.key).copied().unwrap_or_default();
                    if let Some(extra) = by_pid.get(&m.key.pid) {
                        c.add(extra);
                    }
                    per_sec(&c)
                });
                let est = pmc.map(|c| c.est_dram_bytes() as f64);
                ProcessRow { mem: m, pmc, est_bytes_per_sec: est, bottleneck: None }
            })
            .collect();

        let total_ps = have_pmc.then(|| per_sec(&total));
        let est_total = total_ps.map(|c| c.est_dram_bytes() as f64);
        let channels = channel_estimates(&self.dimms, est_total.unwrap_or(0.0));

        // Saturation is measured against the calibrated read ceiling when available,
        // otherwise against the theoretical peak of the populated channels.
        let (ceiling_bps, ceiling_measured) = match &self.calibration {
            CalibrationState::Done(c) if c.read_bps > 0.0 => (c.read_bps, true),
            _ => (channels.iter().map(|c| c.peak_bytes_per_sec).sum::<f64>(), false),
        };

        let saturation = match (&self.latency, est_total) {
            (Some(lat), Some(total_bps)) => Some(self.classifier.update(latency::classify::ClassifyInput {
                rows: &mut processes,
                latency: lat,
                total_bps,
                ceiling_bps,
                ceiling_measured,
                events_lost,
                logical_cpus: self.sys.logical_cpus,
                curve: match &self.calibration {
                    CalibrationState::Done(c) if !c.curve.is_empty() => Some(c.curve.as_slice()),
                    _ => None,
                },
            })),
            // Without counters we still know the latency ratio, just not utilisation.
            (Some(lat), None) => Some(Saturation {
                bw_utilisation: 0.0,
                bw_vs_measured: ceiling_measured,
                latency_ratio: lat.dram_idle_ns.map(|idle| (lat.dram_ns / idle).max(1.0)),
                congested: false,
                expected_dram_ns: None,
                level: CongestionLevel::Unknown,
            }),
            _ => None,
        };

        let game = self.game.tick(&game::TickCtx {
            processes: &processes,
            procs: &self.procs,
            pmc: self.pmc_session.as_ref(),
            pmc_running: running,
            events_lost,
            logical_cpus: self.sys.logical_cpus,
            saturation: saturation.as_ref(),
            latency_idle_ns: self.latency.as_ref().and_then(|l| l.dram_idle_ns),
            calibration: &self.calibration,
            ceiling_bps,
            total_bps: est_total,
            dimms: &self.dimms,
        });

        Snapshot {
            taken_at: SystemTime::now(),
            mem: mem_totals,
            dimms: self.dimms.clone(),
            channels,
            processes,
            pmc_status: self.pmc_status.clone(),
            pmc_total_per_sec: total_ps,
            est_total_bytes_per_sec: est_total,
            events_lost,
            cpu_name: self.sys.cpu_name.clone(),
            logical_cpus: self.sys.logical_cpus,
            numa_nodes: self.sys.numa_nodes,
            self_cpu_percent: self.procs.self_cpu_percent(),
            latency: self.latency.clone(),
            calibration: self.calibration.clone(),
            saturation,
            game,
        }
    }
}

/// Split total traffic evenly over populated channels (memory is interleaved across them),
/// and record each channel's theoretical peak.
fn channel_estimates(dimms: &[DimmInfo], total_bps: f64) -> Vec<ChannelEstimate> {
    let mut chans: Vec<ChannelEstimate> = Vec::new();
    for (i, d) in dimms.iter().enumerate() {
        if !d.populated {
            continue;
        }
        let Some(ch) = d.channel else { continue };
        match chans.iter_mut().find(|c| c.socket == d.socket && c.channel == ch) {
            Some(c) => {
                c.dimm_indices.push(i);
                c.peak_bytes_per_sec = c.peak_bytes_per_sec.max(d.peak_bytes_per_sec() as f64);
            }
            None => chans.push(ChannelEstimate {
                socket: d.socket,
                channel: ch,
                dimm_indices: vec![i],
                est_bytes_per_sec: 0.0,
                peak_bytes_per_sec: d.peak_bytes_per_sec() as f64,
            }),
        }
    }
    let n = chans.len().max(1) as f64;
    for c in &mut chans {
        c.est_bytes_per_sec = total_bps / n;
    }
    chans.sort_by_key(|c| (c.socket, c.channel));
    chans
}

/// Some firmware (including the dev machine's) omits empty slots from SMBIOS. Add ghost
/// slots for channels the CPU has but SMBIOS did not report, so the board shows them.
/// Assumes 4 channels per socket on Xeon/EPYC/Threadripper, otherwise 2. Ghosts are
/// labelled "(inferred)".
fn with_inferred_empty_slots(mut dimms: Vec<DimmInfo>, cpu_name: &str) -> Vec<DimmInfo> {
    let lower = cpu_name.to_ascii_lowercase();
    let channels_per_socket: u8 = if ["xeon", "epyc", "threadripper"].iter().any(|s| lower.contains(s)) { 4 } else { 2 };
    let mut sockets: Vec<u8> = dimms.iter().map(|d| d.socket).collect();
    sockets.sort_unstable();
    sockets.dedup();
    if sockets.is_empty() {
        sockets.push(0);
    }
    for s in sockets {
        for i in 0..channels_per_socket {
            let ch = (b'A' + i) as char;
            if !dimms.iter().any(|d| d.socket == s && d.channel == Some(ch)) {
                dimms.push(DimmInfo {
                    populated: false,
                    device_locator: format!("DIMM_{ch}1 (inferred)"),
                    channel: Some(ch),
                    slot: Some(1),
                    socket: s,
                    ..Default::default()
                });
            }
        }
    }
    dimms.sort_by_key(|d| (d.socket, d.channel, d.slot));
    dimms
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(rx: &Receiver<Snapshot>) -> Snapshot {
        rx.recv_timeout(Duration::from_secs(20)).expect("snapshot")
    }

    /// Runs the real samplers and saves into %LOCALAPPDATA%, so point that at a scratch folder:
    /// `LOCALAPPDATA=<dir> cargo test -p app -- --ignored shutdown_saves`.
    #[test]
    #[ignore]
    fn shutdown_saves_a_running_recording() {
        let recording = |s: &Snapshot| matches!(s.game.recording, model::RecordingState::Recording { .. });
        let own = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        let before = analysis::store::list().len();
        let (cmd, cmd_rx) = bounded(16);
        let rx = spawn(Arc::new(|| {}), cmd_rx);

        // No such program: the hotkey must not start anything.
        cmd.send(UiCommand::SetTarget(model::TargetSel::Exe("no-such-game.exe".into()))).unwrap();
        next(&rx);
        cmd.send(UiCommand::ToggleRecording).unwrap();
        for _ in 0..2 {
            assert!(!recording(&next(&rx)));
        }

        cmd.send(UiCommand::SetTarget(model::TargetSel::Exe(own.clone()))).unwrap();
        while next(&rx).game.analysis.is_none() {}
        cmd.send(UiCommand::ToggleRecording).unwrap();
        while !recording(&next(&rx)) {}
        next(&rx);

        // `cmd` stays open, like the sender held by the hotkey thread.
        cmd.send(UiCommand::Shutdown).unwrap();
        while rx.recv_timeout(Duration::from_secs(20)).map_err(|e| assert!(e.is_disconnected())).is_ok() {}
        let saved = analysis::store::list();
        assert_eq!(saved.len(), before + 1);
        assert_eq!(analysis::store::load(&saved[0].0).unwrap().exe, own);
    }
}
