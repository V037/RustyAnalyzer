//! Pure attribution logic: per-CPU counter deltas and thread -> process crediting.
//!
//! No OS calls live here; unknown threads / processes are resolved through the
//! [`Resolver`] trait so the logic can be unit tested.
//!
//! Counter order everywhere is `[llc_misses, llc_references, instructions, cycles]`,
//! which is the order the counters are configured in the ETW session.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::time::Duration;

use model::{PmcCounts, PmcSample, ProcKey};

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
type FastSet<K> = HashSet<K, BuildHasherDefault<FastHasher>>;

pub const COUNTER_COUNT: usize = 4;
pub type RawCounters = [u64; COUNTER_COUNT];

const MASK48: u64 = (1u64 << 48) - 1;

/// Largest believable delta between two events on one CPU, for any counter.
/// 2^36 = ~6.9e10, i.e. ~14 s of cycles at 5 GHz; events arrive at least every ~1 ms.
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
    /// Tids we could not resolve in this interval (avoid hammering OpenThread).
    unresolved: FastSet<u32>,
    acc: FastMap<ProcKey, PmcCounts>,
    lifetime: PmcCounts,
    unattributed: PmcCounts,
    /// Events dropped because a counter went backwards or jumped implausibly.
    glitches: u64,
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

    fn credit(&mut self, tid: u32, d: PmcCounts, r: &mut dyn Resolver) {
        self.lifetime.add(&d);
        let pid = match self.tid_pid.get(&tid) {
            Some(p) => Some(*p),
            None if self.unresolved.contains(&tid) => None,
            None => match r.pid_of_tid(tid) {
                Some(p) => {
                    self.tid_pid.insert(tid, p);
                    Some(p)
                }
                None => {
                    self.unresolved.insert(tid);
                    None
                }
            },
        };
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

    /// Take the accumulated per-process deltas and start a new interval.
    pub fn flush(&mut self, interval: Duration, events_lost: u64) -> PmcSample {
        for t in self.dead_tids.drain(..) {
            self.tid_pid.remove(&t);
        }
        for p in self.dead_pids.drain(..) {
            self.keys.remove(&p);
        }
        self.unresolved.clear();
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
}
