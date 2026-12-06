//! Memory latency probe, bandwidth ceiling calibration and bottleneck classifier. See docs/ARCHITECTURE.md.

pub mod calibrate;
pub mod chase;
pub mod classify;
pub mod pin;
pub mod probe;
pub mod timer;

use std::time::Duration;

pub use probe::LatencyProbe;

#[derive(Debug, Clone)]
pub struct ProbeConfig {
    /// DRAM burst period.
    pub dram_interval: Duration,
    /// L1/L2/L3 refresh period (cache latency is fixed in cycles).
    pub cache_interval: Duration,
    /// Size of the persistent DRAM chase buffer.
    pub dram_buffer_bytes: usize,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        ProbeConfig {
            dram_interval: Duration::from_secs(2),
            cache_interval: Duration::from_secs(30),
            dram_buffer_bytes: 256 << 20,
        }
    }
}

impl LatencyProbe {
    /// Starts the probe thread. Samples arrive on the returned channel (bounded; newest dropped if unread).
    pub fn start(cfg: ProbeConfig) -> (LatencyProbe, crossbeam_channel::Receiver<model::LatencySample>) {
        probe::start(cfg)
    }
}

/// Blocking ~3-5 s. Saturates DRAM. Caller runs it on its own thread.
/// `progress` receives 0..1. Returns read/copy ceilings and the latency-vs-load curve.
pub fn run_calibration(progress: &dyn Fn(f32)) -> Result<model::BandwidthCeiling, String> {
    calibrate::run(progress)
}

/// Linear-interpolated percentile (p in 0..=1) of an unsorted slice.
pub(crate) fn percentile(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pos = p.clamp(0.0, 1.0) * (s.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    s[lo] + (s[hi] - s[lo]) * (pos - lo as f64)
}

#[cfg(test)]
mod tests {
    use super::percentile;
    #[test]
    fn percentiles() {
        let v = [5.0, 1.0, 3.0, 2.0, 4.0];
        assert_eq!(percentile(&v, 0.5), 3.0);
        assert_eq!(percentile(&v, 0.0), 1.0);
        assert_eq!(percentile(&v, 1.0), 5.0);
        assert!((percentile(&v, 0.1) - 1.4).abs() < 1e-9);
    }
}
