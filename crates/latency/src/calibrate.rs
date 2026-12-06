//! On-demand DRAM bandwidth ceiling benchmark (read + copy) with a concurrent loaded-latency chase.

use crate::chase::{self, Buf, Rng};
use crate::pin::{self, Core};
use crate::percentile;
use crate::timer::{self, Timer};
use model::{BandwidthCeiling, CurvePoint};
use std::hint::black_box;
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const TOTAL_BYTES: usize = 1 << 30;
const CHASE_REGION_BYTES: usize = 128 << 20;
const CHUNK_BYTES: usize = 4 << 20;
const STEP_MS: u64 = 350;
/// Samples this early in a step are ignored for the loaded-latency median (ramp-up).
const CHASE_SKIP_SECS: f64 = 0.06;

#[inline(always)]
unsafe fn read_body(p: *const u64, words: usize) -> u64 {
    let (mut a0, mut a1, mut a2, mut a3) = (0u64, 0u64, 0u64, 0u64);
    let mut i = 0;
    while i + 4 <= words {
        unsafe {
            a0 = a0.wrapping_add(p.add(i).read());
            a1 = a1.wrapping_add(p.add(i + 1).read());
            a2 = a2.wrapping_add(p.add(i + 2).read());
            a3 = a3.wrapping_add(p.add(i + 3).read());
        }
        i += 4;
    }
    a0.wrapping_add(a1).wrapping_add(a2).wrapping_add(a3)
}

#[target_feature(enable = "avx2")]
unsafe fn read_avx2(p: *const u64, words: usize) -> u64 {
    unsafe { read_body(p, words) }
}

unsafe fn read_plain(p: *const u64, words: usize) -> u64 {
    unsafe { read_body(p, words) }
}

type ReadFn = unsafe fn(*const u64, usize) -> u64;

fn pick_read() -> ReadFn {
    if is_x86_feature_detected!("avx2") { read_avx2 } else { read_plain }
}

#[derive(Clone, Copy)]
enum Kernel {
    Read,
    Copy,
}

/// Runs `threads` workers for `STEP_MS`; returns bytes/s (copy counts read + write bytes).
fn bandwidth_step(
    base: usize,
    kernel: Kernel,
    cores: &[Core],
    threads: usize,
    chase_cfg: Option<(usize, usize, usize, Timer)>, // (chase start, chase core mask, _, timer)
) -> (f64, Option<f64>) {
    let stop = AtomicBool::new(false);
    let barrier = Barrier::new(threads + 1 + usize::from(chase_cfg.is_some()));
    let read_fn = pick_read();
    // Read: split the whole buffer. Copy: first half is source, second half is destination.
    let region = match kernel {
        Kernel::Read => TOTAL_BYTES,
        Kernel::Copy => TOTAL_BYTES / 2,
    };
    let per = (region / threads) & !(CHUNK_BYTES - 1);

    std::thread::scope(|s| {
        let mut workers = Vec::new();
        for (t, core) in cores.iter().enumerate().take(threads) {
            let (stop, barrier) = (&stop, &barrier);
            let mask = core.first_mask();
            workers.push(s.spawn(move || {
                pin::pin_current(mask);
                pin::disable_power_throttling();
                let lo = base + t * per;
                let mut bytes = 0u64;
                barrier.wait();
                let q0 = timer::qpc();
                'outer: loop {
                    let mut off = 0;
                    while off < per {
                        if stop.load(Ordering::Relaxed) {
                            break 'outer;
                        }
                        unsafe {
                            match kernel {
                                Kernel::Read => {
                                    black_box(read_fn((lo + off) as *const u64, CHUNK_BYTES / 8));
                                    bytes += CHUNK_BYTES as u64;
                                }
                                Kernel::Copy => {
                                    let src = (lo + off) as *const u8;
                                    let dst = (lo + off + TOTAL_BYTES / 2) as *mut u8;
                                    std::ptr::copy_nonoverlapping(src, dst, CHUNK_BYTES);
                                    black_box(dst);
                                    bytes += 2 * CHUNK_BYTES as u64;
                                }
                            }
                        }
                        off += CHUNK_BYTES;
                    }
                }
                let secs = (timer::qpc() - q0) as f64 / timer::qpc_freq() as f64;
                bytes as f64 / secs
            }));
        }
        let chase_handle = chase_cfg.map(|(start, mask, _, tmr)| {
            let (stop, barrier) = (&stop, &barrier);
            s.spawn(move || {
                pin::pin_current(mask);
                pin::disable_power_throttling();
                let mut cursor = start;
                let mut samples = Vec::new();
                barrier.wait();
                let q0 = timer::qpc();
                let f = timer::qpc_freq() as f64;
                while !stop.load(Ordering::Relaxed) {
                    let (cyc, hops, end) = unsafe { chase::timed_chase(cursor, 2000) };
                    cursor = end;
                    let t = (timer::qpc() - q0) as f64 / f;
                    if t >= CHASE_SKIP_SECS {
                        samples.push(tmr.cycles_to_ns(cyc) / hops as f64);
                    }
                }
                if samples.is_empty() { None } else { Some(percentile(&samples, 0.5)) }
            })
        });
        barrier.wait();
        std::thread::sleep(Duration::from_millis(STEP_MS));
        stop.store(true, Ordering::Relaxed);
        let bps: f64 = workers.into_iter().map(|w| w.join().unwrap_or(0.0)).sum();
        let ns = chase_handle.and_then(|h| h.join().ok().flatten());
        (bps, ns)
    })
}

pub(crate) fn run(progress: &dyn Fn(f32)) -> Result<BandwidthCeiling, String> {
    progress(0.0);
    let cores = pin::physical_cores();
    let n = cores.len();
    let mut sweep: Vec<usize> = [1usize, 2, 4, 8, n].into_iter().filter(|&t| t >= 1 && t <= n).collect();
    sweep.sort_unstable();
    sweep.dedup();
    let total_steps = (sweep.len() * 2 + 1) as f32;
    let mut done = 0f32;

    let timer = Timer::calibrate();
    // The 1 GiB buffer is freed when `buf` drops at the end of this function.
    let buf = Buf::new(TOTAL_BYTES)?;
    let base = buf.ptr() as usize;
    unsafe {
        // Touch (write) every 4 KiB page so the pages are really backed by DRAM.
        let mut off = 0;
        while off < TOTAL_BYTES {
            (buf.ptr().add(off) as *mut u64).write(off as u64 | 1);
            off += 4096;
        }
    }
    // Chase cycle lives in the last 128 MiB of the same buffer (no extra memory).
    let chase_base = unsafe { buf.ptr().add(TOTAL_BYTES - CHASE_REGION_BYTES) };
    let mut rng = Rng::new(timer::rdtsc_start() ^ 0xD1B5_4A32_D192_ED03);
    let chase_start = unsafe { chase::build(chase_base, CHASE_REGION_BYTES / chase::NODE_STRIDE, &mut rng) };
    done += 1.0;
    progress(done / total_steps);

    let mut curve = Vec::new();
    let mut read_bps = 0f64;
    for &t in &sweep {
        // Chase on the last core, or on its SMT sibling when every core runs a worker.
        let last = cores[n - 1];
        let chase_mask = if t < n || last.sibling_mask() == 0 { last.first_mask() } else { last.sibling_mask() };
        let chase_mask = if t < n { chase_mask } else { chase_mask & chase_mask.wrapping_neg() };
        let (bps, ns) = bandwidth_step(base, Kernel::Read, &cores, t, Some((chase_start, chase_mask, 0, timer)));
        read_bps = read_bps.max(bps);
        curve.push(CurvePoint { threads: t as u32, bytes_per_sec: bps, dram_ns: ns });
        done += 1.0;
        progress(done / total_steps);
    }
    let mut copy_bps = 0f64;
    for &t in &sweep {
        let (bps, _) = bandwidth_step(base, Kernel::Copy, &cores, t, None);
        copy_bps = copy_bps.max(bps);
        done += 1.0;
        progress(done / total_steps);
    }
    drop(buf);
    progress(1.0);
    Ok(BandwidthCeiling { read_bps, copy_bps, curve, read_pmc_ratio: None })
}
