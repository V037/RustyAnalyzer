//! Admin-only ETW hardware-counter session. See docs/ARCHITECTURE.md for the contract.
//!
//! Layout: `privilege` (elevation + SeSystemProfilePrivilege), `session` (StartTrace /
//! TraceSetInformation / ControlTrace), `consumer` (ProcessTrace callback + event parsing),
//! `attrib` (pure per-CPU delta and thread -> process crediting).

mod attrib;
mod consumer;
mod privilege;
mod session;

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use model::{PmcSample, PmcStatus};
use windows::core::GUID;

pub use privilege::is_elevated;

pub(crate) const GUID_THREAD: GUID = GUID::from_u128(0x3d6fa8d1_fe05_11d0_9dda_00c04fd7ba7c);
pub(crate) const GUID_PROCESS: GUID = GUID::from_u128(0x3d6fa8d0_fe05_11d0_9dda_00c04fd7ba7c);
pub(crate) const GUID_PERFINFO: GUID = GUID::from_u128(0xce1dbfb4_137e_4da6_87b0_3f59aa102cbc);

#[derive(Debug, Clone)]
pub struct PmcConfig {
    pub interval: Duration,
    pub session_name: String,
}

impl Default for PmcConfig {
    fn default() -> Self {
        Self { interval: Duration::from_millis(250), session_name: "RustyAnalyzer-PMC".into() }
    }
}

/// A running PMC session. Dropping it stops the trace and joins the worker threads.
pub struct PmcSession {
    session: session::Session,
    consumer: consumer::Consumer,
    flusher: Option<JoinHandle<()>>,
    stop_tx: Option<Sender<()>>,
}

impl PmcSession {
    /// Errors map to `model::PmcStatus`: NeedsAdmin, SessionBusy, PmuUnavailable, Error.
    pub fn start(cfg: PmcConfig) -> Result<(PmcSession, Receiver<PmcSample>), PmcStatus> {
        privilege::enable_system_profile_privilege()?;

        let mut sess = session::Session::start(&cfg.session_name)?;
        // From here on `sess` stops the trace on drop, so early returns never leave a session.
        sess.configure_pmc()?;
        let shared = consumer::Shared::new();
        let mut consumer = consumer::Consumer::open(&cfg.session_name, Arc::clone(&shared))?;
        if let Err(e) = sess.enable_kernel_groups() {
            sess.stop();
            consumer.close();
            return Err(e);
        }

        // Self-test: spin so there is guaranteed work, then wait for real counts to arrive.
        if let Err(e) = self_test(&shared) {
            sess.stop();
            consumer.close();
            return Err(e);
        }

        let (tx, rx) = bounded::<PmcSample>(64);
        let (stop_tx, stop_rx) = bounded::<()>(0);
        // Discard whatever the self-test accumulated.
        shared.state.lock().unwrap_or_else(|e| e.into_inner()).attr.flush(Duration::ZERO, 0);
        let handle = sess.handle;
        let name = cfg.session_name.clone();
        let interval = cfg.interval;
        let flusher = std::thread::Builder::new()
            .name("pmc-flush".into())
            .spawn(move || flush_loop(shared, tx, stop_rx, interval, handle, &name))
            .map_err(|e| {
                sess.stop();
                consumer.close();
                PmcStatus::Error(format!("cannot spawn flush thread: {e}"))
            })?;

        Ok((PmcSession { session: sess, consumer, flusher: Some(flusher), stop_tx: Some(stop_tx) }, rx))
    }

    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for PmcSession {
    fn drop(&mut self) {
        drop(self.stop_tx.take()); // wakes the flusher
        if let Some(f) = self.flusher.take() {
            let _ = f.join();
        }
        self.session.stop(); // ControlTrace STOP: ProcessTrace returns
        self.consumer.close(); // join + CloseTrace
    }
}

fn self_test(shared: &Arc<consumer::Shared>) -> Result<(), PmcStatus> {
    let t0 = Instant::now();
    let mut x = 1u64;
    while t0.elapsed() < Duration::from_millis(200) {
        for _ in 0..10_000 {
            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407));
        }
    }
    // Real-time delivery is buffered (FlushTimer = 1 s): allow a few seconds.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        {
            let st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let t = st.attr.lifetime();
            if t.instructions > 0 && t.llc_references > 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(PmcStatus::PmuUnavailable(format!(
                    "hypervisor/VBS likely hides the PMU: counters stayed zero after a busy loop \
                     (instructions={}, llc_references={}, scheduler events={}, with PMC data={}, unresolved-thread instructions={})",
                    t.instructions, t.llc_references, st.sched_events, st.pmc_events, st.attr.unattributed().instructions
                )));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn flush_loop(
    shared: Arc<consumer::Shared>,
    tx: Sender<PmcSample>,
    stop_rx: Receiver<()>,
    interval: Duration,
    handle: windows::Win32::System::Diagnostics::Etw::CONTROLTRACE_HANDLE,
    name: &str,
) {
    // A lightweight query handle; stop is owned by `Session`.
    let q = session::QueryHandle { handle, name: name.to_string() };
    let mut last_lost = q.events_lost();
    let mut last = Instant::now();
    let mut last_glitches = 0u64;
    loop {
        match stop_rx.recv_timeout(interval) {
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            _ => return,
        }
        let now = Instant::now();
        let lost_now = q.events_lost();
        let lost = lost_now.saturating_sub(last_lost);
        last_lost = lost_now;
        let sample = {
            let mut st = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let g = st.attr.glitches();
            if g > last_glitches {
                log::debug!("pmc: dropped {} glitched counter readings this interval", g - last_glitches);
                last_glitches = g;
            }
            st.attr.flush(now - last, lost)
        };
        last = now;
        match tx.try_send(sample) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
}
