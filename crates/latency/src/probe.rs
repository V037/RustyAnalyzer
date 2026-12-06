//! The long-running latency probe thread.

use crate::chase::{self, Buf, Rng};
use crate::pin;
use crate::timer::{self, Timer};
use crate::{ProbeConfig, percentile};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use model::{LatencySample, LevelLatency};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

const L1_BYTES: usize = 16 << 10;
const L2_BYTES: usize = 128 << 10;
const L3_BYTES: usize = 6 << 20;
const SUBRUNS: usize = 8;
/// Warm-up before each DRAM burst.
const WARM_MS: f64 = 3.0;

struct Shared {
    stop: AtomicBool,
    paused: AtomicBool,
}

/// Handle to the probe thread. Drop stops and joins it.
pub struct LatencyProbe {
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
}

impl LatencyProbe {
    /// Pause/resume probing (paused while calibration runs, which does its own chase).
    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Relaxed);
    }
}

impl Drop for LatencyProbe {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub(crate) fn start(cfg: ProbeConfig) -> (LatencyProbe, Receiver<LatencySample>) {
    let (tx, rx) = bounded(8);
    let shared = Arc::new(Shared { stop: AtomicBool::new(false), paused: AtomicBool::new(false) });
    let s2 = shared.clone();
    let handle = std::thread::Builder::new()
        .name("latency-probe".into())
        .spawn(move || {
            if let Err(e) = run(cfg, &s2, tx) {
                log::error!("latency probe stopped: {e}");
            }
        })
        .ok();
    (LatencyProbe { shared, handle }, rx)
}

/// One chase buffer plus the cursor where the last sub-run stopped.
struct Level {
    _buf: Buf, // owns the memory
    cursor: usize,
}

impl Level {
    fn new(bytes: usize, rng: &mut Rng) -> Result<Level, String> {
        let buf = Buf::new(bytes)?;
        let nodes = bytes / chase::NODE_STRIDE;
        let cursor = unsafe { chase::build(buf.ptr(), nodes, rng) };
        let _ = buf.try_lock();
        Ok(Level { _buf: buf, cursor })
    }

    /// `subruns` timed runs of `iters` hops each; returns ns per hop for every sub-run.
    fn measure(&mut self, timer: &Timer, iters: u64, subruns: usize) -> Vec<f64> {
        let mut out = Vec::with_capacity(subruns);
        for _ in 0..subruns {
            let (cyc, hops, end) = unsafe { chase::timed_chase(self.cursor, iters) };
            self.cursor = end;
            out.push(timer.cycles_to_ns(cyc) / hops as f64);
        }
        out
    }

    fn warm_for(&mut self, ms: f64) {
        let end = timer::qpc() + (timer::qpc_freq() as f64 * ms / 1000.0) as i64;
        while timer::qpc() < end {
            self.warm(500);
        }
    }

    fn warm(&mut self, iters: u64) {
        self.cursor = unsafe { chase::chase(self.cursor, iters) };
    }
}

struct Ladder {
    l1: Option<LevelLatency>,
    l2: Option<LevelLatency>,
    l3: Option<LevelLatency>,
}

/// Cache latencies are fixed in core cycles; a higher reading only means the core was slow or
/// disturbed. Keep the minimum cycles seen since start and derive ns from it.
fn fold_min_cycles(prev: Option<f64>, sub_cycles: &[f64]) -> Option<f64> {
    sub_cycles.iter().copied().filter(|c| c.is_finite() && *c > 0.0).fold(prev, |m, c| Some(m.map_or(c, |m| m.min(c))))
}

fn min_level(min_cycles: Option<f64>, tsc_ghz: f64) -> Option<LevelLatency> {
    min_cycles.map(|cycles| LevelLatency { ns: cycles / tsc_ghz, cycles })
}

/// Warm-up chase, then `SUBRUNS` (>= 3) sub-runs; folds their minimum into `min_cycles`.
fn measure_cache(timer: &Timer, lv: &mut Level, iters: u64, min_cycles: &mut Option<f64>) -> Option<LevelLatency> {
    lv.warm(iters);
    let cyc: Vec<f64> = lv.measure(timer, iters, SUBRUNS).into_iter().map(|ns| ns * timer.tsc_ghz).collect();
    *min_cycles = fold_min_cycles(*min_cycles, &cyc);
    min_level(*min_cycles, timer.tsc_ghz)
}

/// Running per-level minimum cycles since start.
#[derive(Default)]
struct CacheMins {
    l1: Option<f64>,
    l2: Option<f64>,
    l3: Option<f64>,
}

fn measure_ladder(timer: &Timer, l1: &mut Level, l2: &mut Level, l3: &mut Level, mins: &mut CacheMins) -> Ladder {
    timer::spin_ms(2.0);
    Ladder {
        l1: measure_cache(timer, l1, 400_000, &mut mins.l1),
        l2: measure_cache(timer, l2, 200_000, &mut mins.l2),
        l3: measure_cache(timer, l3, 100_000, &mut mins.l3),
    }
}

/// One DRAM burst: ~1 ms warm spin + `SUBRUNS` sub-runs. Returns (median, p10) ns.
fn dram_burst(timer: &Timer, dram: &mut Level, iters: u64) -> (f64, f64) {
    let _boost = pin::PriorityBoost::new();
    // Chase warm-up: wakes the core, the memory controller and the uncore clock.
    dram.warm_for(WARM_MS);
    let v = dram.measure(timer, iters, SUBRUNS);
    (percentile(&v, 0.5), percentile(&v, 0.1))
}

fn run(cfg: ProbeConfig, shared: &Shared, tx: Sender<LatencySample>) -> Result<(), String> {
    // Placement: last physical core, off EcoQoS.
    let cores = pin::physical_cores();
    let core = *cores.last().ok_or("no cores")?;
    let probe_cpu = core.first_cpu();
    if !pin::pin_current(core.first_mask()) {
        log::warn!("latency probe: could not pin to cpu {probe_cpu}");
    }
    pin::disable_power_throttling();
    let numa_node = pin::numa_node_of(probe_cpu);

    let timer = Timer::calibrate();
    let mut rng = Rng::new(timer::rdtsc_start() ^ 0x9E37_79B9_7F4A_7C15);
    let mut l1 = Level::new(L1_BYTES, &mut rng)?;
    let mut l2 = Level::new(L2_BYTES, &mut rng)?;
    let mut l3 = Level::new(L3_BYTES, &mut rng)?;
    let mut dram = Level::new(cfg.dram_buffer_bytes, &mut rng)?;

    // Startup measurements.
    let mut mins = CacheMins::default();
    let mut ladder = measure_ladder(&timer, &mut l1, &mut l2, &mut l3, &mut mins);
    let rough = {
        let v = dram.measure(&timer, 2000, 2);
        percentile(&v, 0.5)
    };
    // ~250 us per sub-run.
    let iters = ((250_000.0 / rough.max(20.0)) as u64).clamp(800, 20_000);
    let mut idle = f64::INFINITY;
    for _ in 0..6 {
        let (med, _) = dram_burst(&timer, &mut dram, iters);
        idle = idle.min(med);
    }

    let t_start = Instant::now();
    let mut busy = Duration::ZERO;
    let mut next_dram = Instant::now();
    let mut next_cache = Instant::now() + cfg.cache_interval;

    while !shared.stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if shared.paused.load(Ordering::Relaxed) {
            next_dram = now + Duration::from_millis(200);
            std::thread::sleep(Duration::from_millis(25));
            continue;
        }
        if now >= next_dram {
            let t0 = Instant::now();
            if now >= next_cache {
                ladder = measure_ladder(&timer, &mut l1, &mut l2, &mut l3, &mut mins);
                next_cache = now + cfg.cache_interval;
            }
            let (med, p10) = dram_burst(&timer, &mut dram, iters);
            idle = idle.min(med);
            busy += t0.elapsed();
            let sample = LatencySample {
                taken_at: SystemTime::now(),
                l1: ladder.l1,
                l2: ladder.l2,
                l3: ladder.l3,
                dram_ns: med,
                dram_best_ns: p10,
                dram_idle_ns: Some(idle),
                page_size: 4096,
                probe_cpu,
                numa_node,
                tsc_ghz: timer.tsc_ghz,
                duty_cycle: (busy.as_secs_f64() / t_start.elapsed().as_secs_f64().max(cfg.dram_interval.as_secs_f64())).min(1.0),
            };
            if let Err(TrySendError::Disconnected(_)) = tx.try_send(sample) {
                break;
            }
            next_dram = Instant::now() + cfg.dram_interval;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_min_only_decreases() {
        let m = fold_min_cycles(None, &[19.0, 12.5, 30.0]);
        assert_eq!(m, Some(12.5));
        // A slow refresh never raises it.
        assert_eq!(fold_min_cycles(m, &[19.0, 20.0, 25.0]), Some(12.5));
        // A faster one lowers it.
        assert_eq!(fold_min_cycles(m, &[12.0, 20.0]), Some(12.0));
    }

    #[test]
    fn running_min_ignores_garbage_and_empty() {
        assert_eq!(fold_min_cycles(None, &[]), None);
        assert_eq!(fold_min_cycles(None, &[f64::NAN, 0.0, -1.0]), None);
        assert_eq!(fold_min_cycles(Some(4.0), &[f64::NAN]), Some(4.0));
    }

    #[test]
    fn ns_derived_from_cycles() {
        let l = min_level(Some(12.0), 2.4).unwrap();
        assert!((l.ns - 5.0).abs() < 1e-12 && l.cycles == 12.0);
        assert!(min_level(None, 2.4).is_none());
    }
}
