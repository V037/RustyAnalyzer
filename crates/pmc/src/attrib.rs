//! Pure attribution logic: per-CPU counter deltas and thread -> process crediting.
//!
//! No OS calls live here; unknown threads / processes are resolved through the
//! [`Resolver`] trait so the logic can be unit tested.
//!
//! Counter order everywhere is `[llc_misses, llc_references, instructions, cycles]`,
//! which is the order the counters are configured in the ETW session.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::time::{Duration, Instant};

use model::{PmcCounts, PmcSample, ProcKey, ThreadStat};

/// Multiply-rotate hasher (FxHash). The keys are small integers / (pid, create_time) pairs from the
/// kernel, so DoS resistance is irrelevant and SipHash is pure overhead on the per-event hot path.
#[derive(Default, Clone, Copy)]
pub struct FastHasher(u64);

impl Hasher for FastHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.write_u64(*b as u64);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

/// Per-thread view of the target process over one event-time window (see `PmcSession::set_target`).
#[derive(Debug, Clone, PartialEq)]
pub struct TargetThreads {
    pub pid: u32,
    /// Length of the window in *event time* (timestamps of the ETW stream, not wall clock), so
    /// that the 1 s buffer-delivery jitter of ETW cancels out of `busy = run time / interval`.
    pub interval: Duration,
    /// Busiest first. `busy` = run time / interval (0..=1), `counts` = PMC deltas of that thread in
    /// the window, `is_presenter` is always false (the app fills it from the frame stats).
    pub threads: Vec<ThreadStat>,
}

/// Everything one flush produces.
pub struct Flushed {
    pub sample: PmcSample,
    /// None when no target is set or the event-time window is still too short (<100 ms): the
    /// accumulators then keep growing and the next flush covers the longer window.
    pub target: Option<TargetThreads>,
    /// Non-idle run time of all CPUs / (window x logical CPUs), 0..=1. Same window as `target`.
    pub total_busy: Option<f32>,
}

#[derive(Default)]
struct ThreadAcc {
    counts: PmcCounts,
    run_ticks: u64,
    /// Off-CPU ticks spent in a DelayExecution wait (Sleep / timed waits).
    sleep_ticks: u64,
}

/// `KWAIT_REASON::DelayExecution` (Sleep, SleepEx, timed waits), as in CSwitch `OldThreadWaitReason`.
pub const WAIT_DELAY_EXECUTION: i8 = 4;
/// How long a thread id that could not be resolved is remembered before the OS is asked again.
const UNRESOLVED_TTL: Duration = Duration::from_secs(5);

/// Most threads reported for the target per window.
const MAX_TARGET_THREADS: usize = 64;
/// Safety cap for the tid -> name map.
const MAX_NAMES: usize = 50_000;

pub const COUNTER_COUNT: usize = 4;
pub type RawCounters = [u64; COUNTER_COUNT];

const MASK48: u64 = (1u64 << 48) - 1;

/// Largest believable delta between two events on one CPU, for any counter.
/// 2^36 = ~6.9e10, i.e. ~14 s of cycles at 5 GHz; events arrive at least every ~10 ms (profile interval).
pub const MAX_PLAUSIBLE_DELTA: u64 = 1 << 36;

/// Delta between two readings of a free-running counter, or None if the pair is not
/// believable.
///
/// Intel PMCs are 48 bits wide, so a reading that goes backwards *may* be a wrap. But
/// under Hyper-V (and with events merged out of order across buffers) readings can also
/// step slightly backwards or jump; treating those as wraps credits ~2^48 bogus counts.
/// A wrap is only accepted when the resulting delta is plausible.
pub fn delta48(prev: u64, cur: u64) -> Option<u64> {
    let d = if cur >= prev { cur - prev } else { cur.wrapping_sub(prev) & MASK48 };
    (d <= MAX_PLAUSIBLE_DELTA).then_some(d)
}

/// OS lookups needed for unknown threads and for process create times.
pub trait Resolver {
    /// Owning pid of a thread that the trace has not told us about.
    fn pid_of_tid(&mut self, tid: u32) -> Option<u32>;
    /// Full identity of a process (create time may be 0 when unknown).
    fn proc_key(&mut self, pid: u32) -> ProcKey;
}

#[derive(Default)]
pub struct Attributor {
    /// Last raw counters per CPU (None until the first sample on that CPU).
    last: Vec<Option<RawCounters>>,
    tid_pid: FastMap<u32, u32>,
    /// Tids / pids that ended; removal is deferred to the next flush because the final
    /// context switch of a thread arrives *after* its End event.
    dead_tids: Vec<u32>,
    dead_pids: Vec<u32>,
    keys: FastMap<u32, ProcKey>,
    /// Tids we could not resolve, with the time of the failed lookup (negative cache, `UNRESOLVED_TTL`).
    unresolved: FastMap<u32, Instant>,
    /// Target threads currently in a DelayExecution wait: tid -> timestamp they switched out.
    sleeping: FastMap<u32, u64>,
    acc: FastMap<ProcKey, PmcCounts>,
    lifetime: PmcCounts,
    unattributed: PmcCounts,
    /// Events dropped because a counter went backwards or jumped implausibly.
    glitches: u64,
    // ---- target-process thread accounting (only active while `target` is Some) ----
    target: Option<u32>,
    /// Timestamp ticks per second (QPC frequency, or 10 MHz for FILETIME stamps).
    tick_freq: u64,
    /// Per CPU: (thread running, timestamp it was switched in).
    cpu_in: Vec<Option<(u32, u64)>>,
    tthreads: FastMap<u32, ThreadAcc>,
    names: FastMap<u32, String>,
    /// Non-idle run ticks of all CPUs in the current window.
    busy_ticks: u64,
    /// Event-time start of the window (None = not started).
    win_start: Option<u64>,
    latest_ts: u64,
}

impl Attributor {
    pub fn new() -> Self {
        let mut a = Self::default();
        a.tid_pid.insert(0, 0); // idle thread
        a
    }

    pub fn thread_start(&mut self, tid: u32, pid: u32) {
        self.tid_pid.insert(tid, pid);
        self.unresolved.remove(&tid);
        self.dead_tids.retain(|t| *t != tid);
    }

    /// Select the process whose threads are tracked individually (None = off). Changing the
    /// target discards the partial window.
    pub fn set_target(&mut self, pid: Option<u32>) {
        if self.target == pid {
            return;
        }
        self.target = pid;
        self.tthreads.clear();
        self.cpu_in.clear();
        self.sleeping.clear();
        self.busy_ticks = 0;
        self.win_start = None;
    }

    /// Timestamp ticks per second of `EventHeader.TimeStamp` (default 10 MHz).
    pub fn set_tick_freq(&mut self, hz: u64) {
        self.tick_freq = hz.max(1);
    }

    fn freq(&self) -> u64 {
        if self.tick_freq == 0 { 10_000_000 } else { self.tick_freq }
    }

    /// Record a thread name (Thread Start/DCStart v4 or SetName). Empty names are ignored.
    pub fn thread_name(&mut self, tid: u32, name: &str) {
        if name.is_empty() {
            return;
        }
        if self.names.len() < MAX_NAMES || self.names.contains_key(&tid) {
            self.names.insert(tid, name.to_string());
        }
    }

    pub fn thread_end(&mut self, tid: u32) {
        if tid != 0 {
            self.dead_tids.push(tid);
        }
    }

    pub fn process_start(&mut self, pid: u32) {
        self.keys.remove(&pid);
        self.dead_pids.retain(|p| *p != pid);
    }

    pub fn process_end(&mut self, pid: u32) {
        self.dead_pids.push(pid);
    }

    /// Delta since the previous event on `cpu`, or None for the first sample on that CPU
    /// and for glitched readings (the new reading becomes the baseline either way).
    fn delta(&mut self, cpu: usize, raw: &RawCounters) -> Option<PmcCounts> {
        if self.last.len() <= cpu {
            self.last.resize(cpu + 1, None);
        }
        let prev = self.last[cpu].replace(*raw)?;
        let d = |i: usize| delta48(prev[i], raw[i]);
        match (d(0), d(1), d(2), d(3)) {
            (Some(m), Some(r), Some(i), Some(c)) => {
                Some(PmcCounts { llc_misses: m, llc_references: r, instructions: i, cycles: c })
            }
            _ => {
                self.glitches += 1;
                None
            }
        }
    }

    /// Events dropped as counter glitches since the session began.
    pub fn glitches(&self) -> u64 {
        self.glitches
    }

    fn resolve_pid(&mut self, tid: u32, r: &mut dyn Resolver) -> Option<u32> {
        match self.tid_pid.get(&tid) {
            Some(p) => Some(*p),
            None if self.unresolved.contains_key(&tid) => None,
            None => match r.pid_of_tid(tid) {
                Some(p) => {
                    self.tid_pid.insert(tid, p);
                    Some(p)
                }
                None => {
                    self.unresolved.insert(tid, Instant::now());
                    None
                }
            },
        }
    }

    fn credit(&mut self, tid: u32, d: PmcCounts, r: &mut dyn Resolver) {
        self.lifetime.add(&d);
        let pid = self.resolve_pid(tid, r);
        if pid.is_some() && pid == self.target {
            self.tthreads.entry(tid).or_default().counts.add(&d);
        }
        let Some(pid) = pid else {
            self.unattributed.add(&d);
            return;
        };
        let key = *self.keys.entry(pid).or_insert_with(|| r.proc_key(pid));
        self.acc.entry(key).or_default().add(&d);
    }

    /// Context switch: the delta belongs to the thread that was running (`OldThreadId`).
    pub fn on_cswitch(&mut self, cpu: usize, old_tid: u32, raw: &RawCounters, r: &mut dyn Resolver) {
        if let Some(d) = self.delta(cpu, raw) {
            self.credit(old_tid, d, r);
        }
    }

    /// Context switch with everything the event carries. `ts` is `EventHeader.TimeStamp`;
    /// `raw` is the PMC reading if the event had one. Counts go to the old thread (as
    /// `on_cswitch`) and, while a target is set, the old thread's run time (`ts` minus the time
    /// it was switched in on this CPU) is added to it and to the all-CPU busy total.
    #[cfg(test)]
    pub fn on_cswitch_ex(
        &mut self,
        cpu: usize,
        new_tid: u32,
        old_tid: u32,
        ts: u64,
        raw: Option<&RawCounters>,
        r: &mut dyn Resolver,
    ) {
        self.on_cswitch_wait(cpu, new_tid, old_tid, ts, -1, raw, r);
    }

    /// [`on_cswitch_ex`](Self::on_cswitch_ex) plus the CSwitch `OldThreadWaitReason`. A target
    /// thread that switches out with [`WAIT_DELAY_EXECUTION`] starts a sleep span that ends when it
    /// is switched in again; the span length goes to its `sleep_share`.
    #[allow(clippy::too_many_arguments)]
    pub fn on_cswitch_wait(
        &mut self,
        cpu: usize,
        new_tid: u32,
        old_tid: u32,
        ts: u64,
        old_wait_reason: i8,
        raw: Option<&RawCounters>,
        r: &mut dyn Resolver,
    ) {
        if let Some(raw) = raw {
            self.on_cswitch(cpu, old_tid, raw, r);
        }
        if self.target.is_none() {
            return;
        }
        self.latest_ts = self.latest_ts.max(ts);
        self.win_start.get_or_insert(ts);
        if self.cpu_in.len() <= cpu {
            self.cpu_in.resize(cpu + 1, None);
        }
        if let Some((tid, since)) = self.cpu_in[cpu]
            && tid == old_tid
            && ts > since
        {
            self.add_run(tid, ts - since, r);
        }
        self.cpu_in[cpu] = Some((new_tid, ts));
        if let Some(since) = self.sleeping.remove(&new_tid)
            && ts > since
        {
            self.tthreads.entry(new_tid).or_default().sleep_ticks += ts - since;
        }
        if old_wait_reason == WAIT_DELAY_EXECUTION
            && old_tid != 0
            && let pid = self.resolve_pid(old_tid, r)
            && pid.is_some()
            && pid == self.target
        {
            self.sleeping.insert(old_tid, ts);
        }
    }

    fn add_run(&mut self, tid: u32, ticks: u64, r: &mut dyn Resolver) {
        if tid == 0 {
            return; // idle thread
        }
        self.busy_ticks += ticks;
        let pid = self.resolve_pid(tid, r);
        if pid.is_some() && pid == self.target {
            self.tthreads.entry(tid).or_default().run_ticks += ticks;
        }
    }

    /// Profile tick: the delta belongs to the interrupted thread.
    pub fn on_profile(&mut self, cpu: usize, tid: u32, raw: &RawCounters, r: &mut dyn Resolver) {
        if let Some(d) = self.delta(cpu, raw) {
            self.credit(tid, d, r);
        }
    }

    /// Counters credited since the session began (not reset by `flush`).
    pub fn lifetime(&self) -> PmcCounts {
        self.lifetime
    }

    /// Counters whose thread could not be resolved (lifetime).
    pub fn unattributed(&self) -> PmcCounts {
        self.unattributed
    }

    /// Like [`flush`](Self::flush), plus the target thread window and the all-CPU busy fraction.
    /// `ncpu` = logical CPUs.
    pub fn flush_full(&mut self, interval: Duration, events_lost: u64, ncpu: u32, r: &mut dyn Resolver) -> Flushed {
        let (target, total_busy) = self.flush_runtime(ncpu, r);
        let sample = self.flush(interval, events_lost);
        Flushed { sample, target, total_busy }
    }

    fn flush_runtime(&mut self, ncpu: u32, r: &mut dyn Resolver) -> (Option<TargetThreads>, Option<f32>) {
        let Some(pid) = self.target else { return (None, None) };
        let freq = self.freq();
        let Some(start) = self.win_start else { return (None, None) };
        if self.latest_ts <= start {
            return (None, None);
        }
        let latest = self.latest_ts;
        let window = latest - start;
        if window < freq / 10 {
            return (None, None);
        }
        // Threads still on a CPU have not been switched out: credit them up to the newest event.
        for cpu in 0..self.cpu_in.len() {
            if let Some((tid, since)) = self.cpu_in[cpu]
                && latest > since
            {
                self.add_run(tid, latest - since, r);
                self.cpu_in[cpu] = Some((tid, latest));
            }
        }
        // Threads still asleep: credit the span up to the newest event.
        let sleepers: Vec<(u32, u64)> = self.sleeping.iter().map(|(t, s)| (*t, *s)).collect();
        for (tid, since) in sleepers {
            if latest > since {
                self.tthreads.entry(tid).or_default().sleep_ticks += latest - since;
                self.sleeping.insert(tid, latest);
            }
        }
        let mut threads: Vec<ThreadStat> = self
            .tthreads
            .drain()
            .filter(|(_, a)| a.run_ticks > 0 || a.counts.instructions > 0)
            .map(|(tid, a)| ThreadStat {
                tid,
                name: self.names.get(&tid).cloned(),
                busy: (a.run_ticks as f64 / window as f64).min(1.0) as f32,
                counts: a.counts,
                is_presenter: false,
                sleep_share: (a.sleep_ticks as f64 / window as f64).min(1.0) as f32,
            })
            .collect();
        threads.sort_by(|a, b| b.busy.total_cmp(&a.busy).then(a.tid.cmp(&b.tid)));
        threads.truncate(MAX_TARGET_THREADS);
        let total = (self.busy_ticks as f64 / (window as f64 * ncpu.max(1) as f64)).clamp(0.0, 1.0) as f32;
        self.busy_ticks = 0;
        self.win_start = Some(latest);
        let interval = Duration::from_secs_f64(window as f64 / freq as f64);
        (Some(TargetThreads { pid, interval, threads }), Some(total))
    }

    /// Take the accumulated per-process deltas and start a new interval.
    pub fn flush(&mut self, interval: Duration, events_lost: u64) -> PmcSample {
        for t in self.dead_tids.drain(..) {
            self.tid_pid.remove(&t);
            self.names.remove(&t);
            self.sleeping.remove(&t);
        }
        for p in self.dead_pids.drain(..) {
            self.keys.remove(&p);
        }
        self.unresolved.retain(|_, t| t.elapsed() < UNRESOLVED_TTL);
        let mut per_process: Vec<(ProcKey, PmcCounts)> = self.acc.drain().collect();
        per_process.sort_by_key(|(k, c)| (std::cmp::Reverse(c.llc_misses), *k));
        let mut total = PmcCounts::default();
        for (_, c) in &per_process {
            total.add(c);
        }
        PmcSample { interval, per_process, total, events_lost }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        threads: HashMap<u32, u32>,
        lookups: u32,
    }
    impl Resolver for Fake {
        fn pid_of_tid(&mut self, tid: u32) -> Option<u32> {
            self.lookups += 1;
            self.threads.get(&tid).copied()
        }
        fn proc_key(&mut self, pid: u32) -> ProcKey {
            ProcKey { pid, create_time: 1000 + pid as u64 }
        }
    }

    fn raw(m: u64, r: u64, i: u64, c: u64) -> RawCounters {
        [m, r, i, c]
    }

    #[test]
    fn wrap_48_bit() {
        assert_eq!(delta48(10, 25), Some(15));
        assert_eq!(delta48(MASK48 - 4, 5), Some(10));
        assert_eq!(delta48(7, 7), Some(0));
        // 64-bit style monotonic counters beyond 48 bits are not mistaken for wraps.
        assert_eq!(delta48(1 << 50, (1 << 50) + 3), Some(3));
    }

    #[test]
    fn small_backwards_step_is_a_glitch_not_a_wrap() {
        // Seen live under Hyper-V: a reading slightly lower than the previous one.
        assert_eq!(delta48(1_000_000, 999_990), None);
        // Implausible forward jump.
        assert_eq!(delta48(0, MAX_PLAUSIBLE_DELTA + 1), None);
    }

    #[test]
    fn glitched_event_is_dropped_and_rebaselined() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        a.thread_start(10, 100);
        a.on_cswitch(0, 10, &raw(100, 200, 1000, 2000), &mut r); // baseline
        // Only the instruction counter steps back slightly: whole event dropped.
        a.on_cswitch(0, 10, &raw(110, 220, 990, 2100), &mut r);
        assert_eq!(a.glitches(), 1);
        assert_eq!(a.lifetime(), PmcCounts::default());
        // Next event is measured from the glitched reading.
        a.on_cswitch(0, 10, &raw(115, 230, 1090, 2300), &mut r);
        let s = a.flush(Duration::from_secs(1), 0);
        assert_eq!(s.total, PmcCounts { llc_misses: 5, llc_references: 10, instructions: 100, cycles: 200 });
    }

    #[test]
    fn first_sample_per_cpu_is_baseline_only() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        a.thread_start(10, 100);
        a.on_cswitch(0, 10, &raw(5, 5, 5, 5), &mut r);
        assert_eq!(a.lifetime(), PmcCounts::default());
        // A different CPU has its own baseline.
        a.on_cswitch(1, 10, &raw(900, 900, 900, 900), &mut r);
        assert_eq!(a.lifetime(), PmcCounts::default());
        a.on_cswitch(0, 10, &raw(8, 9, 20, 30), &mut r);
        let s = a.flush(Duration::from_millis(250), 0);
        assert_eq!(s.total, PmcCounts { llc_misses: 3, llc_references: 4, instructions: 15, cycles: 25 });
    }

    #[test]
    fn cswitch_credits_old_thread() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        a.thread_start(10, 100);
        a.thread_start(20, 200);
        a.on_cswitch(0, 20, &raw(0, 0, 0, 0), &mut r); // baseline
        // switch 10 -> 20: delta goes to 10 (OldThreadId), process 100
        a.on_cswitch(0, 10, &raw(10, 20, 300, 400), &mut r);
        // switch 20 -> 10: delta goes to 20, process 200
        a.on_cswitch(0, 20, &raw(11, 22, 310, 450), &mut r);
        let s = a.flush(Duration::from_millis(250), 7);
        assert_eq!(s.events_lost, 7);
        let get = |pid| s.per_process.iter().find(|(k, _)| k.pid == pid).unwrap().1;
        assert_eq!(get(100).instructions, 300);
        assert_eq!(get(200).instructions, 10);
        assert_eq!(get(100).llc_misses, 10);
        assert_eq!(s.per_process[0].0.create_time, 1100); // sorted by misses desc, key resolved
        assert_eq!(s.total.instructions, 310);
    }

    #[test]
    fn profile_credits_its_own_thread_and_wraps() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        a.thread_start(5, 50);
        a.on_profile(2, 5, &raw(MASK48 - 1, 0, 0, 0), &mut r);
        a.on_profile(2, 5, &raw(3, 1, 2, 3), &mut r);
        let s = a.flush(Duration::from_secs(1), 0);
        assert_eq!(s.total.llc_misses, 5);
        assert_eq!(s.total.llc_references, 1);
    }

    #[test]
    fn unknown_tid_resolved_once_and_cached() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        r.threads.insert(77, 700);
        a.on_profile(0, 77, &raw(0, 0, 0, 0), &mut r);
        a.on_profile(0, 77, &raw(1, 1, 1, 1), &mut r);
        a.on_profile(0, 77, &raw(2, 2, 2, 2), &mut r);
        assert_eq!(r.lookups, 1);
        let s = a.flush(Duration::from_secs(1), 0);
        assert_eq!(s.per_process.len(), 1);
        assert_eq!(s.per_process[0].0.pid, 700);
        assert_eq!(s.total.instructions, 2);
    }

    #[test]
    fn unresolvable_tid_is_unattributed_and_negative_cached() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        a.on_profile(0, 99, &raw(0, 0, 0, 0), &mut r);
        a.on_profile(0, 99, &raw(1, 1, 1, 1), &mut r);
        a.on_profile(0, 99, &raw(2, 2, 2, 2), &mut r);
        assert_eq!(r.lookups, 1);
        assert_eq!(a.unattributed().instructions, 2);
        assert!(a.flush(Duration::from_secs(1), 0).per_process.is_empty());
    }

    #[test]
    fn ended_thread_still_credited_until_flush() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        a.thread_start(10, 100);
        a.on_cswitch(0, 10, &raw(0, 0, 0, 0), &mut r);
        a.thread_end(10);
        a.on_cswitch(0, 10, &raw(0, 0, 50, 60), &mut r); // final switch after End
        let s = a.flush(Duration::from_secs(1), 0);
        assert_eq!(s.per_process[0].0.pid, 100);
        assert_eq!(s.total.instructions, 50);
        assert!(!a.tid_pid.contains_key(&10));
    }

    #[test]
    fn idle_thread_maps_to_pid_zero() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        a.on_cswitch(0, 0, &raw(0, 0, 0, 0), &mut r);
        a.on_cswitch(0, 0, &raw(0, 0, 9, 9), &mut r);
        let s = a.flush(Duration::from_secs(1), 0);
        assert_eq!(s.per_process[0].0.pid, 0);
        assert_eq!(r.lookups, 0);
    }

    /// Per-event cost of the attribution hot path (run with `--release -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn bench_hot_path() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        for t in 0..3000u32 {
            a.thread_start(t + 1, 100 + t % 300);
        }
        let n = 5_000_000u64;
        let mut x = 12345u64;
        let mut cnt = [0u64; 4];
        let t0 = std::time::Instant::now();
        for i in 0..n {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let cpu = (x >> 33) as usize % 28;
            let tid = ((x >> 12) as u32 % 3000) + 1;
            for c in &mut cnt {
                *c += 1000 + (i & 7);
            }
            a.on_cswitch(cpu, tid, &cnt, &mut r);
            if i % 250_000 == 0 {
                std::hint::black_box(a.flush(Duration::from_secs(1), 0));
            }
        }
        let ns = t0.elapsed().as_secs_f64() * 1e9 / n as f64;
        println!("attributor hot path: {ns:.1} ns/event");
    }

    // ---- target thread accounting ----

    fn target_attr() -> (Attributor, Fake) {
        let mut a = Attributor::new();
        a.set_tick_freq(1000); // 1 tick = 1 ms
        a.set_target(Some(100));
        let mut r = Fake::default();
        r.threads.insert(11, 100);
        (a, r)
    }

    #[test]
    fn run_time_from_switch_timestamps() {
        let (mut a, mut r) = target_attr();
        a.thread_start(10, 100);
        a.thread_start(20, 200);
        // cpu0: idle -> 10 at t=1000, 10 -> 20 at 1400, 20 -> idle at 1500, idle -> 10 at 1600.
        a.on_cswitch_ex(0, 10, 0, 1000, None, &mut r);
        a.on_cswitch_ex(0, 20, 10, 1400, None, &mut r);
        a.on_cswitch_ex(0, 0, 20, 1500, None, &mut r);
        a.on_cswitch_ex(0, 10, 0, 1600, None, &mut r);
        // cpu1 runs thread 10 from 1000 to 2000 (thread 10 on two CPUs is odd but fine here).
        a.on_cswitch_ex(1, 10, 0, 1000, None, &mut r);
        a.on_cswitch_ex(1, 0, 10, 2000, None, &mut r);
        // window = 1000..2000 = 1 s; thread 10 is still running on cpu0 since 1600.
        let f = a.flush_full(Duration::from_secs(1), 0, 2, &mut r);
        let t = f.target.unwrap();
        assert_eq!(t.pid, 100);
        assert_eq!(t.interval, Duration::from_secs(1));
        assert_eq!(t.threads.len(), 1); // thread 20 belongs to pid 200: filtered
        let th = &t.threads[0];
        assert_eq!(th.tid, 10);
        // 400 (cpu0) + 400 (cpu0 partial to 2000) + 1000 (cpu1) = 1800 ticks; clamped to 1.0.
        assert_eq!(th.busy, 1.0);
        // total busy: (1800 + thread 20's 100) / (1000 * 2 cpus)
        assert!((f.total_busy.unwrap() - 0.95).abs() < 1e-6);
        assert!(!th.is_presenter);
    }

    #[test]
    fn busy_fraction_of_single_thread() {
        let (mut a, mut r) = target_attr();
        a.thread_start(10, 100);
        a.on_cswitch_ex(0, 10, 0, 0, None, &mut r);
        a.on_cswitch_ex(0, 0, 10, 100, None, &mut r);
        a.on_cswitch_ex(0, 10, 0, 500, None, &mut r);
        a.on_cswitch_ex(0, 0, 10, 700, None, &mut r);
        a.on_cswitch_ex(0, 0, 0, 1100, None, &mut r);
        let t = a.flush_full(Duration::from_secs(1), 0, 4, &mut r).target.unwrap();
        // thread ran 100 + 200 ticks of a 1100 tick window
        assert_eq!(t.threads[0].tid, 10);
        assert!(t.threads[0].busy > 0.19 && t.threads[0].busy < 0.31, "{}", t.threads[0].busy);
    }

    #[test]
    fn short_window_keeps_accumulating() {
        let (mut a, mut r) = target_attr();
        a.thread_start(10, 100);
        a.on_cswitch_ex(0, 10, 0, 1000, None, &mut r);
        a.on_cswitch_ex(0, 0, 10, 1050, None, &mut r);
        assert!(a.flush_full(Duration::from_millis(250), 0, 1, &mut r).target.is_none());
        a.on_cswitch_ex(0, 10, 0, 1100, None, &mut r);
        a.on_cswitch_ex(0, 0, 10, 1300, None, &mut r);
        let f = a.flush_full(Duration::from_millis(250), 0, 1, &mut r);
        let t = f.target.unwrap();
        assert_eq!(t.interval, Duration::from_millis(300));
        assert!((t.threads[0].busy - 250.0 / 300.0).abs() < 1e-6);
    }

    #[test]
    fn no_target_no_tracking() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        a.thread_start(10, 100);
        a.on_cswitch_ex(0, 10, 0, 1000, None, &mut r);
        a.on_cswitch_ex(0, 0, 10, 9000, None, &mut r);
        let f = a.flush_full(Duration::from_secs(1), 0, 1, &mut r);
        assert!(f.target.is_none() && f.total_busy.is_none());
    }

    #[test]
    fn target_counts_and_names_only_for_target() {
        let (mut a, mut r) = target_attr();
        a.thread_start(10, 100);
        a.thread_start(20, 200);
        a.thread_name(10, "RenderThread");
        a.on_cswitch_ex(0, 10, 0, 1000, Some(&raw(0, 0, 0, 0)), &mut r);
        a.on_cswitch_ex(0, 20, 10, 1500, Some(&raw(5, 6, 700, 800)), &mut r); // 10 ran
        a.on_cswitch_ex(0, 10, 20, 2000, Some(&raw(9, 9, 900, 900)), &mut r); // 20 ran
        let f = a.flush_full(Duration::from_secs(1), 0, 1, &mut r);
        let t = f.target.unwrap();
        assert_eq!(t.threads.len(), 1);
        assert_eq!(t.threads[0].name.as_deref(), Some("RenderThread"));
        assert_eq!(t.threads[0].counts.instructions, 700);
        // per-process result unchanged
        assert_eq!(f.sample.total.instructions, 900);
    }

    #[test]
    fn unknown_thread_of_target_resolved_via_resolver() {
        let (mut a, mut r) = target_attr(); // Fake knows tid 11 -> pid 100
        a.on_cswitch_ex(0, 11, 0, 1000, None, &mut r);
        a.on_cswitch_ex(0, 0, 11, 1500, None, &mut r);
        a.on_cswitch_ex(0, 0, 0, 2000, None, &mut r);
        let t = a.flush_full(Duration::from_secs(1), 0, 1, &mut r).target.unwrap();
        assert_eq!(t.threads[0].tid, 11);
        assert!((t.threads[0].busy - 0.5).abs() < 1e-6);
    }

    #[test]
    fn delay_execution_wait_becomes_sleep_share() {
        let (mut a, mut r) = target_attr();
        a.thread_start(10, 100);
        // t=0 thread 10 runs; t=100 it sleeps (wait reason 4); t=600 it wakes; runs until 700.
        a.on_cswitch_wait(0, 10, 0, 0, 0, None, &mut r);
        a.on_cswitch_wait(0, 0, 10, 100, WAIT_DELAY_EXECUTION, None, &mut r);
        a.on_cswitch_wait(0, 10, 0, 600, 0, None, &mut r);
        // Then a non-sleep wait (Executive = 0) at 700 must not count.
        a.on_cswitch_wait(0, 0, 10, 700, 0, None, &mut r);
        a.on_cswitch_wait(0, 10, 0, 900, 0, None, &mut r);
        a.on_cswitch_wait(0, 0, 10, 1000, 0, None, &mut r);
        let t = a.flush_full(Duration::from_secs(1), 0, 1, &mut r).target.unwrap();
        assert_eq!(t.threads[0].tid, 10);
        assert!((t.threads[0].sleep_share - 0.5).abs() < 1e-6, "{}", t.threads[0].sleep_share);
    }

    #[test]
    fn sleep_still_pending_at_flush_is_credited_and_continues() {
        let (mut a, mut r) = target_attr();
        a.thread_start(10, 100);
        a.on_cswitch_wait(0, 10, 0, 0, 0, None, &mut r);
        a.on_cswitch_wait(0, 0, 10, 200, WAIT_DELAY_EXECUTION, None, &mut r);
        a.on_cswitch_wait(0, 0, 0, 1000, 0, None, &mut r); // window end, thread 10 still asleep
        let t = a.flush_full(Duration::from_secs(1), 0, 1, &mut r).target.unwrap();
        assert!((t.threads[0].sleep_share - 0.8).abs() < 1e-6, "{}", t.threads[0].sleep_share);
        // Next window: wakes at 1400 after sleeping 400 of 500 ticks.
        a.on_cswitch_wait(0, 10, 0, 1400, 0, None, &mut r);
        a.on_cswitch_wait(0, 0, 10, 1500, 0, None, &mut r);
        let t = a.flush_full(Duration::from_secs(1), 0, 1, &mut r).target.unwrap();
        assert!((t.threads[0].sleep_share - 0.8).abs() < 1e-6, "{}", t.threads[0].sleep_share);
    }

    #[test]
    fn other_process_sleep_is_ignored() {
        let (mut a, mut r) = target_attr();
        a.thread_start(20, 200);
        a.on_cswitch_wait(0, 20, 0, 0, 0, None, &mut r);
        a.on_cswitch_wait(0, 0, 20, 100, WAIT_DELAY_EXECUTION, None, &mut r);
        assert!(a.sleeping.is_empty());
    }

    #[test]
    fn unresolved_cache_survives_flush() {
        let mut a = Attributor::new();
        let mut r = Fake::default();
        a.on_profile(0, 99, &raw(0, 0, 0, 0), &mut r);
        a.flush(Duration::from_secs(1), 0);
        a.on_profile(0, 99, &raw(1, 1, 1, 1), &mut r);
        assert_eq!(r.lookups, 1);
    }

    #[test]
    fn changing_target_resets_window() {
        let (mut a, mut r) = target_attr();
        a.thread_start(10, 100);
        a.on_cswitch_ex(0, 10, 0, 1000, None, &mut r);
        a.set_target(Some(200));
        a.on_cswitch_ex(0, 0, 10, 3000, None, &mut r);
        assert!(a.flush_full(Duration::from_secs(1), 0, 1, &mut r).target.is_none());
    }
}
