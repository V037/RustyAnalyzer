//! TSC / QPC helpers. The TSC is calibrated once against QueryPerformanceCounter.

use core::arch::x86_64::{_mm_lfence, _rdtsc};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

#[inline(always)]
pub fn rdtsc_start() -> u64 {
    unsafe {
        _mm_lfence();
        let t = _rdtsc();
        _mm_lfence();
        t
    }
}

#[inline(always)]
pub fn rdtsc_end() -> u64 {
    rdtsc_start()
}

pub fn qpc() -> i64 {
    let mut v = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut v);
    }
    v
}

pub fn qpc_freq() -> i64 {
    let mut v = 0i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut v);
    }
    v.max(1)
}

#[derive(Debug, Clone, Copy)]
pub struct Timer {
    pub tsc_ghz: f64,
}

impl Timer {
    /// Calibrates the TSC frequency: median of 3 spins of ~15 ms against QPC (~50 ms total).
    pub fn calibrate() -> Timer {
        let f = qpc_freq();
        let mut v = Vec::new();
        for _ in 0..3 {
            let q0 = qpc();
            let t0 = rdtsc_start();
            let target = q0 + f * 15 / 1000;
            let mut q1;
            loop {
                q1 = qpc();
                if q1 >= target {
                    break;
                }
                std::hint::spin_loop();
            }
            let t1 = rdtsc_end();
            let secs = (q1 - q0) as f64 / f as f64;
            v.push((t1 - t0) as f64 / secs / 1e9);
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        Timer { tsc_ghz: v[1] }
    }

    #[inline]
    pub fn cycles_to_ns(&self, cycles: u64) -> f64 {
        cycles as f64 / self.tsc_ghz
    }
}

/// Busy-spin for roughly `ms` milliseconds (wakes the core up, ramps frequency).
pub fn spin_ms(ms: f64) {
    let f = qpc_freq();
    let end = qpc() + (f as f64 * ms / 1000.0) as i64;
    while qpc() < end {
        std::hint::spin_loop();
    }
}
