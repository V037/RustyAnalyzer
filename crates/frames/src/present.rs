//! Pure per-process frame tracker (no ETW, no OS calls except the optional clock in `new`).
//!
//! Frame time = interval between consecutive Present *start* events of one pid. Two series are
//! kept per pid: runtime events (DXGI / D3D9) and DxgKrnl fallback events. The runtime series wins
//! whenever the pid produced a runtime event inside the window, so a DXGI game (which also emits
//! one DxgKrnl present per frame) is never double-counted; Vulkan/OpenGL pids only have the
//! DxgKrnl series and use that.

use std::collections::{HashMap, VecDeque};

use model::{FrameStats, PresentMode, Stutter};

use crate::{PresentEvent, Runtime};

/// How long events are kept per pid (also the largest useful `window_secs`).
const KEEP_SECS: f64 = 60.0;
/// Hard cap per series (240 fps * 60 s = 14400).
const MAX_EVENTS: usize = 20_000;
const RECENT_MAX: usize = 600;
const STUTTER_MAX: usize = 1000;
const PRUNE_SECS: f64 = 30.0;

#[derive(Clone, Copy)]
struct Sample {
    qpc: i64,
    tid: u32,
    sync: Option<u32>,
}

#[derive(Default)]
struct PidState {
    /// DXGI / D3D9 present starts.
    rt: VecDeque<Sample>,
    /// DxgKrnl present events (Vulkan / OpenGL / anything without a runtime provider).
    krnl: VecDeque<Sample>,
    last_mode: PresentMode,
    last_seen: i64,
}

pub struct FrameTracker {
    freq: i64,
    base_qpc: i64,
    pids: HashMap<u32, PidState>,
}

fn insert_sorted(q: &mut VecDeque<Sample>, s: Sample) {
    // ETW buffers are per CPU, so slightly out-of-order timestamps are normal.
    let mut i = q.len();
    while i > 0 && q[i - 1].qpc > s.qpc {
        i -= 1;
    }
    q.insert(i, s);
}

impl FrameTracker {
    /// `at_secs` of stutters is relative to the moment of creation.
    pub fn new(qpc_freq: i64) -> Self {
        Self::with_base(qpc_freq, crate::now_qpc())
    }

    /// Like `new` with an explicit time origin (tests).
    pub fn with_base(qpc_freq: i64, base_qpc: i64) -> Self {
        Self {
            freq: qpc_freq.max(1),
            base_qpc,
            pids: HashMap::new(),
        }
    }

    fn secs(&self, ticks: i64) -> f64 {
        ticks as f64 / self.freq as f64
    }

    pub fn push(&mut self, ev: &PresentEvent) {
        let keep = (KEEP_SECS * self.freq as f64) as i64;
        let st = self.pids.entry(ev.pid).or_default();
        st.last_seen = st.last_seen.max(ev.qpc);
        if ev.mode != PresentMode::Unknown {
            st.last_mode = ev.mode;
        }
        let s = Sample {
            qpc: ev.qpc,
            tid: ev.tid,
            sync: ev.sync_interval,
        };
        let q = match ev.runtime {
            Runtime::Dxgi | Runtime::D3d9 => &mut st.rt,
            Runtime::Other => &mut st.krnl,
        };
        insert_sorted(q, s);
        let newest = q.back().map_or(ev.qpc, |b| b.qpc);
        while q.front().is_some_and(|f| newest - f.qpc > keep) || q.len() > MAX_EVENTS {
            q.pop_front();
        }
    }

    /// The series to measure for a pid at `now`: runtime events if any fall in the window,
    /// otherwise the kernel fallback series.
    fn series(st: &PidState, from: i64) -> &VecDeque<Sample> {
        if st.rt.back().is_some_and(|s| s.qpc >= from) {
            &st.rt
        } else if st.krnl.back().is_some_and(|s| s.qpc >= from) {
            &st.krnl
        } else {
            &st.rt
        }
    }

    fn window(&self, st: &PidState, now: i64, window_secs: f64) -> Vec<Sample> {
        let from = now - (window_secs * self.freq as f64) as i64;
        Self::series(st, from)
            .iter()
            .filter(|s| s.qpc >= from && s.qpc <= now)
            .copied()
            .collect()
    }

    fn fps_of(&self, w: &[Sample]) -> f32 {
        if w.len() < 2 {
            return 0.0;
        }
        let span = self.secs(w[w.len() - 1].qpc - w[0].qpc);
        if span <= 0.0 {
            0.0
        } else {
            ((w.len() - 1) as f64 / span) as f32
        }
    }

    /// pids that presented in the last `window_secs`, with fps, highest fps first.
    pub fn presenting(&self, now_qpc: i64, window_secs: f64) -> Vec<(u32, f32)> {
        let mut v: Vec<(u32, f32)> = self
            .pids
            .iter()
            .filter_map(|(&pid, st)| {
                let w = self.window(st, now_qpc, window_secs);
                (!w.is_empty()).then(|| (pid, self.fps_of(&w)))
            })
            .collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    }

    pub fn stats(&self, pid: u32, now_qpc: i64, window_secs: f64) -> Option<FrameStats> {
        let st = self.pids.get(&pid)?;
        let w = self.window(st, now_qpc, window_secs);
        if w.is_empty() {
            return None;
        }
        // Presenter thread: most frequent tid (ties: lowest tid, deterministic).
        let mut by_tid: HashMap<u32, u32> = HashMap::new();
        for s in &w {
            *by_tid.entry(s.tid).or_default() += 1;
        }
        let presenter_tid = by_tid
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
            .map(|(&t, _)| t);
        let mut out = FrameStats {
            pid,
            sync_interval: w.last().and_then(|s| s.sync),
            present_mode: st.last_mode,
            presenter_tid,
            ..Default::default()
        };
        if w.len() < 2 {
            return Some(out);
        }
        // (frame end qpc, ms)
        let frames: Vec<(i64, f32)> = w
            .windows(2)
            .map(|p| (p[1].qpc, (self.secs(p[1].qpc - p[0].qpc) * 1000.0) as f32))
            .collect();
        let n = frames.len();
        let mut sorted: Vec<f32> = frames.iter().map(|f| f.1).collect();
        sorted.sort_by(f32::total_cmp);
        let avg = sorted.iter().sum::<f32>() / n as f32;
        let p99 = sorted[((n as f64 * 0.99).ceil() as usize).clamp(1, n) - 1];
        let median = if n % 2 == 1 {
            sorted[n / 2]
        } else {
            (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
        };
        out.fps_avg = self.fps_of(&w);
        out.frame_ms_avg = avg;
        out.frame_ms_p99 = p99;
        out.low1_fps = if p99 > 0.0 { 1000.0 / p99 } else { 0.0 };
        let limit = (2.5 * median).max(median + 25.0);
        let skip = n.saturating_sub(RECENT_MAX);
        out.recent_ms = frames[skip..].iter().map(|f| f.1).collect();
        let mut stutters: Vec<Stutter> = frames
            .iter()
            .filter(|f| f.1 > limit)
            .map(|f| Stutter {
                at_secs: self.secs(f.0 - self.base_qpc),
                frame_ms: f.1,
                cause: None,
            })
            .collect();
        if stutters.len() > STUTTER_MAX {
            stutters.drain(..stutters.len() - STUTTER_MAX);
        }
        out.stutters = stutters;
        Some(out)
    }

    /// Drop pids not seen for > 30 s.
    pub fn prune(&mut self, now_qpc: i64) {
        let limit = (PRUNE_SECS * self.freq as f64) as i64;
        self.pids.retain(|_, st| now_qpc - st.last_seen <= limit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: i64 = 1000; // 1 tick = 1 ms

    fn ev(pid: u32, tid: u32, ms: i64, rt: Runtime) -> PresentEvent {
        PresentEvent {
            pid,
            tid,
            qpc: ms,
            sync_interval: None,
            mode: PresentMode::Unknown,
            runtime: rt,
        }
    }

    fn feed(t: &mut FrameTracker, pid: u32, times: &[i64], rt: Runtime) {
        for &m in times {
            t.push(&ev(pid, 1, m, rt));
        }
    }

    #[test]
    fn steady_60fps() {
        let mut t = FrameTracker::with_base(F, 0);
        let times: Vec<i64> = (0..=300).map(|i| i * 1000 / 60).collect();
        feed(&mut t, 10, &times, Runtime::Dxgi);
        let s = t.stats(10, 5000, 5.0).unwrap();
        assert!((s.fps_avg - 60.0).abs() < 1.0, "{}", s.fps_avg);
        assert!((s.frame_ms_avg - 16.67).abs() < 0.2);
        assert!((s.frame_ms_p99 - 17.0).abs() < 1.1);
        assert!((s.low1_fps - 58.8).abs() < 3.0);
        assert!(s.stutters.is_empty());
        assert!(s.recent_ms.len() <= 600);
    }

    #[test]
    fn p99_and_stutters() {
        let mut t = FrameTracker::with_base(F, 0);
        // 99 frames of 10 ms, then one 100 ms frame.
        let mut times = vec![0i64];
        for i in 1..=99 {
            times.push(i * 10);
        }
        times.push(990 + 100);
        feed(&mut t, 1, &times, Runtime::Dxgi);
        let s = t.stats(1, 1100, 5.0).unwrap();
        assert_eq!(s.recent_ms.len(), 100);
        // 100 samples: nearest-rank p99 is the 99th value (10 ms), the 100 ms spike is above it.
        assert!((s.frame_ms_p99 - 10.0).abs() < 0.01);
        assert_eq!(s.stutters.len(), 1);
        assert!((s.stutters[0].frame_ms - 100.0).abs() < 0.01);
        assert!((s.stutters[0].at_secs - 1.09).abs() < 0.001);
        assert!(s.stutters[0].cause.is_none());
        // 20 ms frames are not a stutter at 10 ms median: limit = max(25, 35) = 35.
        let mut t = FrameTracker::with_base(F, 0);
        feed(&mut t, 1, &[0, 10, 20, 40, 50, 60, 70], Runtime::Dxgi);
        assert!(t.stats(1, 100, 5.0).unwrap().stutters.is_empty());
    }

    #[test]
    fn stutter_floor_for_slow_games() {
        // 30 fps game: median 33 ms -> limit max(83, 58) = 83 ms. A 60 ms frame is no stutter.
        let mut t = FrameTracker::with_base(F, 0);
        feed(&mut t, 1, &[0, 33, 66, 126, 159, 192, 225], Runtime::Dxgi);
        assert!(t.stats(1, 300, 5.0).unwrap().stutters.is_empty());
        // At 144 fps (7 ms) the +25 ms term dominates: limit = max(17.5, 32) = 32 ms.
        let mut t = FrameTracker::with_base(F, 0);
        feed(
            &mut t,
            1,
            &[0, 7, 14, 21, 49, 56, 63, 100, 107],
            Runtime::Dxgi,
        );
        let s = t.stats(1, 200, 5.0).unwrap();
        assert_eq!(s.stutters.len(), 1); // 37 ms (63 -> 100); 28 ms is below 32
    }

    #[test]
    fn presenter_tid_is_most_frequent() {
        let mut t = FrameTracker::with_base(F, 0);
        for i in 0..30 {
            t.push(&ev(
                5,
                if i % 5 == 0 { 99 } else { 7 },
                i * 16,
                Runtime::Dxgi,
            ));
        }
        assert_eq!(t.stats(5, 500, 5.0).unwrap().presenter_tid, Some(7));
    }

    #[test]
    fn dxgi_not_double_counted_with_krnl() {
        let mut t = FrameTracker::with_base(F, 0);
        for i in 0..60 {
            t.push(&ev(3, 1, i * 16, Runtime::Dxgi));
            t.push(&ev(3, 2, i * 16 + 1, Runtime::Other));
        }
        let s = t.stats(3, 1000, 5.0).unwrap();
        assert!((s.fps_avg - 62.5).abs() < 1.0, "{}", s.fps_avg);
        assert_eq!(s.presenter_tid, Some(1));
        let p = t.presenting(1000, 5.0);
        assert_eq!(p.len(), 1);
        assert!((p[0].1 - 62.5).abs() < 1.0);
    }

    #[test]
    fn vulkan_falls_back_to_krnl_and_mode_is_kept() {
        let mut t = FrameTracker::with_base(F, 0);
        for i in 0..60 {
            let mut e = ev(4, 8, i * 10, Runtime::Other);
            if i == 10 {
                e.mode = PresentMode::IndependentFlip;
            }
            e.sync_interval = Some(1);
            t.push(&e);
        }
        let s = t.stats(4, 600, 5.0).unwrap();
        assert!((s.fps_avg - 100.0).abs() < 0.5);
        assert_eq!(s.present_mode, PresentMode::IndependentFlip);
        assert_eq!(s.sync_interval, Some(1));
    }

    #[test]
    fn window_none_and_out_of_order() {
        let mut t = FrameTracker::with_base(F, 0);
        assert!(t.stats(1, 0, 5.0).is_none());
        feed(&mut t, 1, &[0, 10, 30, 20, 40], Runtime::Dxgi); // 30/20 swapped
        let s = t.stats(1, 100, 5.0).unwrap();
        assert!((s.frame_ms_avg - 10.0).abs() < 0.01);
        assert!(t.stats(1, 100_000, 5.0).is_none()); // stale
        // Single present: Some with zeros.
        let mut t = FrameTracker::with_base(F, 0);
        feed(&mut t, 2, &[50], Runtime::Dxgi);
        let s = t.stats(2, 100, 5.0).unwrap();
        assert_eq!(s.fps_avg, 0.0);
        assert_eq!(s.presenter_tid, Some(1));
    }

    #[test]
    fn prune_drops_old_pids() {
        let mut t = FrameTracker::with_base(F, 0);
        feed(&mut t, 1, &[0, 16], Runtime::Dxgi);
        feed(&mut t, 2, &[29_000, 29_016], Runtime::Dxgi);
        t.prune(31_000);
        assert!(t.pids.contains_key(&2));
        assert!(!t.pids.contains_key(&1));
        t.prune(70_000);
        assert!(t.pids.is_empty());
    }
}
