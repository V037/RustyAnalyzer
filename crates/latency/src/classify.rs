//! Per-process bottleneck classifier and system saturation. Pure logic, no I/O.
//!
//! Rules are documented in docs/ARCHITECTURE.md ("`latency::classify`"). One interpretation note:
//! `events_lost > 0` yields `InsufficientData` (model contract: "Too few cycles or lost events: no
//! verdict") with `Confidence::Low`.

use model::{
    BottleneckInfo, BottleneckKind, CongestionLevel, Confidence, CurvePoint, LatencySample, ProcKey, ProcessRow,
    Saturation,
};
use std::collections::HashMap;

pub const EMA_ALPHA: f64 = 0.4;
pub const HYSTERESIS_UPDATES: u32 = 3;
pub const MIN_CYCLES_PER_SEC: f64 = 50e6;
pub const MEDIUM_CYCLES_PER_SEC: f64 = 150e6;
pub const HIGH_CYCLES_PER_SEC: f64 = 500e6;
pub const MIN_GHZ: f64 = 1.2;
pub const MAX_GHZ: f64 = 3.3;
pub const IPC_COMPUTE: f64 = 1.5;
pub const IPC_LATENCY: f64 = 0.7;
pub const STREAM_EXP: f64 = 1.2;
pub const LAT_EXP: f64 = 0.4;
pub const LOW_EXP: f64 = 0.25;
pub const L3_EXP: f64 = 0.3;
pub const IPC_MAX: f64 = 4.0;
const CONGESTION_RATIO: f64 = 1.25;
const CONGESTION_UPDATES: u32 = 3;
const CONGESTION_UTIL: f64 = 0.5;
/// Utilisation at/above which elevated latency counts as "Loaded" rather than power-state jitter.
pub const LOADED_UTIL: f64 = 0.3;
/// Loaded/idle latency ratio at/above which latency is considered elevated.
pub const ELEVATED_LATENCY_RATIO: f64 = 1.25;

/// Expected loaded DRAM latency at `bps` from the calibration curve (piecewise linear over points
/// sorted by bandwidth, with (0 B/s, idle_ns) prepended; points without `dram_ns` are skipped;
/// clamped to the last point beyond the curve).
pub fn expected_dram_ns(curve: &[CurvePoint], idle_ns: f64, bps: f64) -> f64 {
    let mut pts: Vec<(f64, f64)> = std::iter::once((0.0, idle_ns))
        .chain(curve.iter().filter_map(|p| p.dram_ns.map(|ns| (p.bytes_per_sec, ns))))
        .collect();
    pts[1..].sort_by(|a, b| a.0.total_cmp(&b.0));
    let bps = bps.max(0.0);
    for w in pts.windows(2) {
        let ((x0, y0), (x1, y1)) = (w[0], w[1]);
        if bps <= x1 {
            if x1 <= x0 {
                return y1;
            }
            return y0 + (y1 - y0) * ((bps - x0) / (x1 - x0)).clamp(0.0, 1.0);
        }
    }
    pts.last().map_or(idle_ns, |p| p.1)
}

/// Interpretation of latency vs bandwidth. Elevated latency at low bandwidth is power management.
pub fn congestion_level(util: Option<f64>, latency_ratio: Option<f64>, congested: bool) -> CongestionLevel {
    let Some(util) = util else { return CongestionLevel::Unknown };
    if congested {
        return CongestionLevel::Congested;
    }
    let elevated = latency_ratio.is_some_and(|r| r >= ELEVATED_LATENCY_RATIO);
    match (elevated, util >= LOADED_UTIL) {
        (true, true) => CongestionLevel::Loaded,
        (true, false) => CongestionLevel::PowerJitter,
        _ => CongestionLevel::Ok,
    }
}

/// Upper bound on the fraction of cycles stalled on DRAM: exposure counts prefetches and can
/// exceed what IPC allows, so cap it by the cycles IPC leaves unused.
pub fn dram_stall_bound(dram_exp: f64, ipc: f64) -> f64 {
    dram_exp.min((1.0 - ipc / IPC_MAX).max(0.0))
}

pub struct ClassifyInput<'a> {
    pub rows: &'a mut [ProcessRow], // pmc per-second counts already filled
    pub latency: &'a LatencySample,
    pub total_bps: f64,   // est. total DRAM bytes/s
    pub ceiling_bps: f64, // measured read ceiling or theoretical peak
    pub ceiling_measured: bool,
    pub events_lost: u64,
    pub logical_cpus: u32,
    /// Calibration read-sweep curve (latency vs bandwidth), if calibrated.
    pub curve: Option<&'a [CurvePoint]>,
}

#[derive(Default)]
struct ProcState {
    dram_ema: Option<f64>,
    l3_ema: Option<f64>,
    shown: Option<BottleneckKind>,
    shown_reason: String,
    pending: Option<(BottleneckKind, u32)>,
    seen: u64,
}

#[derive(Default)]
pub struct Classifier {
    procs: HashMap<ProcKey, ProcState>,
    congestion_streak: u32,
    generation: u64,
}

fn ema(prev: Option<f64>, x: f64) -> f64 {
    match prev {
        Some(p) => EMA_ALPHA * x + (1.0 - EMA_ALPHA) * p,
        None => x,
    }
}

fn label(k: BottleneckKind) -> &'static str {
    match k {
        BottleneckKind::InsufficientData => "insufficient data",
        BottleneckKind::Compute => "compute",
        BottleneckKind::L3Latency => "L3 latency",
        BottleneckKind::DramLatency => "DRAM latency",
        BottleneckKind::DramStreaming => "DRAM streaming",
        BottleneckKind::DramBandwidth => "DRAM bandwidth",
        BottleneckKind::Mixed => "mixed / moderate memory",
    }
}

/// Does `kind`'s own table condition still hold for the current numbers? Used to decide whether a
/// held verdict can be replaced immediately. Rules 4-6 include "IPC < 1.5" (rule 3 precedes them);
/// Mixed is the fallback, so it holds only while nothing else does (never, once a flip is clear-cut).
fn own_rule_holds(kind: BottleneckKind, bw_cond: bool, ipc: f64, d: f64, l3: f64) -> bool {
    match kind {
        BottleneckKind::DramBandwidth => bw_cond,
        BottleneckKind::Compute => ipc >= IPC_COMPUTE || (d < LOW_EXP && l3 < L3_EXP),
        BottleneckKind::DramStreaming => ipc < IPC_COMPUTE && d >= STREAM_EXP,
        BottleneckKind::DramLatency => ipc < IPC_COMPUTE && d >= LAT_EXP && ipc < IPC_LATENCY,
        BottleneckKind::L3Latency => ipc < IPC_COMPUTE && d < LOW_EXP && l3 >= L3_EXP && ipc < 1.0,
        BottleneckKind::Mixed | BottleneckKind::InsufficientData => false,
    }
}

fn fmt_rate(x: f64) -> String {
    if x >= 1e9 {
        format!("{:.1}G/s", x / 1e9)
    } else if x >= 1e6 {
        format!("{:.1}M/s", x / 1e6)
    } else if x >= 1e3 {
        format!("{:.1}k/s", x / 1e3)
    } else {
        format!("{x:.0}/s")
    }
}

impl Classifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fills `row.bottleneck` for every row (None when the row has no PMC counts) and returns system saturation.
    pub fn update(&mut self, input: ClassifyInput) -> Saturation {
        self.generation += 1;
        let gen_id = self.generation;
        let lat = input.latency;
        let util = if input.ceiling_bps > 0.0 { input.total_bps / input.ceiling_bps } else { 0.0 };
        let l3_ns = lat.l3.map(|l| l.ns).unwrap_or(0.0);

        // System saturation first: the congestion level decides which DRAM latency rows are charged.
        let ratio = lat.dram_idle_ns.filter(|&i| i > 0.0).map(|i| (lat.dram_ns / i).max(1.0));
        if ratio.is_some_and(|r| r >= CONGESTION_RATIO) {
            self.congestion_streak += 1;
        } else {
            self.congestion_streak = 0;
        }
        let congested = self.congestion_streak >= CONGESTION_UPDATES && util > CONGESTION_UTIL;
        let expected = match (input.curve, lat.dram_idle_ns.filter(|&i| i > 0.0)) {
            (Some(c), Some(idle)) if !c.is_empty() => Some(expected_dram_ns(c, idle, input.total_bps)),
            _ => None,
        };
        let level = congestion_level(Some(util), ratio, congested);

        // DRAM latency used for exposure. Power-state jitter in the loaded median is not contention.
        let (dram_ns, ns_source) = if level == CongestionLevel::Congested {
            (lat.dram_ns, "loaded median (congested)".to_string())
        } else if let Some(e) = expected {
            (e, format!("expected from curve at {:.1} GB/s", input.total_bps / 1e9))
        } else if let Some(idle) = lat.dram_idle_ns.filter(|&i| i > 0.0) {
            (idle, "idle baseline".to_string())
        } else if lat.dram_best_ns > 0.0 {
            (lat.dram_best_ns, "best-case sample".to_string())
        } else {
            (lat.dram_ns, "loaded median".to_string())
        };

        for row in input.rows.iter_mut() {
            let pid = row.mem.key.pid;
            if pid == 0 {
                row.bottleneck = None;
                continue;
            }
            let Some(pmc) = row.pmc else {
                row.bottleneck = None;
                continue;
            };
            let kernel_aggregate = pid == 4
                || matches!(row.mem.name.as_str(), "System" | "Registry" | "Memory Compression" | "Secure System");
            if kernel_aggregate {
                row.bottleneck = Some(BottleneckInfo {
                    kind: BottleneckKind::InsufficientData,
                    confidence: Confidence::Low,
                    dram_exposure: 0.0,
                    l3_exposure: 0.0,
                    dram_stall_bound: 0.0,
                    dram_ns_used: dram_ns,
                    reason: "kernel aggregate (ISR/DPC/memory-manager threads)".to_string(),
                });
                continue;
            }
            let st = self.procs.entry(row.mem.key).or_default();
            st.seen = gen_id;

            let cycles = pmc.cycles as f64;
            let base_confidence = if input.events_lost == 0 && cycles >= HIGH_CYCLES_PER_SEC {
                Confidence::High
            } else if cycles >= MEDIUM_CYCLES_PER_SEC {
                Confidence::Medium
            } else {
                Confidence::Low
            };

            if cycles < MIN_CYCLES_PER_SEC || input.events_lost > 0 {
                // No verdict; no hysteresis, and the next real verdict shows immediately.
                st.shown = None;
                st.pending = None;
                let why = if input.events_lost > 0 {
                    format!("{} ETW events lost this interval", input.events_lost)
                } else {
                    format!("only {} cycles, need {}", fmt_rate(cycles), fmt_rate(MIN_CYCLES_PER_SEC))
                };
                row.bottleneck = Some(BottleneckInfo {
                    kind: BottleneckKind::InsufficientData,
                    confidence: Confidence::Low,
                    dram_exposure: st.dram_ema.unwrap_or(0.0),
                    l3_exposure: st.l3_ema.unwrap_or(0.0),
                    dram_stall_bound: 0.0,
                    dram_ns_used: dram_ns,
                    reason: format!("insufficient data: {why}"),
                });
                continue;
            }

            // Effective clock of this process: cycles/s over busy fraction of one core.
            let busy = row.mem.cpu_percent as f64 / 100.0;
            let ghz = if busy > 0.0 { cycles / busy / 1e9 } else { lat.tsc_ghz }.clamp(MIN_GHZ, MAX_GHZ);
            let misses = pmc.llc_misses as f64;
            let refs = pmc.llc_references as f64;
            let hits = (refs - misses).max(0.0);
            // exposure = events/s * ns * 1e-9 * (GHz*1e9) / cycles/s
            let dram_raw = misses * dram_ns * ghz / cycles;
            let l3_raw = hits * l3_ns * ghz / cycles;
            let dram_exp = ema(st.dram_ema, dram_raw);
            let l3_exp = ema(st.l3_ema, l3_raw);
            st.dram_ema = Some(dram_exp);
            st.l3_ema = Some(l3_exp);

            let ipc = pmc.ipc().unwrap_or(0.0);
            let stall = dram_stall_bound(dram_exp, ipc);
            let proc_bps = row.est_bytes_per_sec.unwrap_or(misses * model::CACHE_LINE_BYTES as f64);
            let share = if input.total_bps > 0.0 { proc_bps / input.total_bps } else { 0.0 };

            let numbers = format!(
                "DRAM exposure {:.2} (misses {} x {:.0} ns {}), L3 exposure {:.2}, IPC {:.2}, stall <= {:.0}% of cycles, util {:.0}%",
                dram_exp,
                fmt_rate(misses),
                dram_ns,
                ns_source,
                l3_exp,
                ipc,
                stall * 100.0,
                util * 100.0
            );
            let near = |x: f64, thr: f64| (x - thr).abs() <= 0.15 * thr;

            let mut cap = Confidence::High;
            // False when the deciding value sits within 15% of the threshold that decided the verdict.
            let mut clear_cut = true;
            let bw_cond = (util > 0.6 && share >= 0.25) || (input.ceiling_bps > 0.0 && proc_bps > 0.3 * input.ceiling_bps);
            let (raw, rule) = if bw_cond {
                (
                    BottleneckKind::DramBandwidth,
                    format!(
                        "DRAM bandwidth: process {:.1} GB/s = {:.0}% of traffic, system at {:.0}% of ceiling",
                        proc_bps / 1e9,
                        share * 100.0,
                        util * 100.0
                    ),
                )
            } else if ipc >= IPC_COMPUTE {
                (
                    BottleneckKind::Compute,
                    format!("IPC {ipc:.2} >= {IPC_COMPUTE:.1}: memory not limiting (stall <= {:.0}%); {numbers}", stall * 100.0),
                )
            } else if dram_exp >= STREAM_EXP {
                if near(dram_exp, STREAM_EXP) {
                    cap = Confidence::Medium;
                    clear_cut = false;
                }
                (BottleneckKind::DramStreaming, format!("DRAM streaming: {numbers}; misses overlap"))
            } else if dram_exp >= LAT_EXP && ipc < IPC_LATENCY {
                if near(dram_exp, LAT_EXP) {
                    cap = Confidence::Medium;
                    clear_cut = false;
                }
                (BottleneckKind::DramLatency, format!("DRAM latency: {numbers}"))
            } else if dram_exp < LOW_EXP && l3_exp >= L3_EXP && ipc < 1.0 {
                if near(dram_exp, LOW_EXP) || near(l3_exp, L3_EXP) {
                    cap = Confidence::Medium;
                    clear_cut = false;
                }
                (BottleneckKind::L3Latency, format!("L3 latency: {numbers} (L3 exposure is an upper bound)"))
            } else if dram_exp < LOW_EXP && l3_exp < L3_EXP {
                (BottleneckKind::Compute, format!("compute (core-bound: low memory exposure): {numbers}"))
            } else {
                cap = Confidence::Medium;
                (BottleneckKind::Mixed, format!("mixed / moderate memory: {numbers}"))
            };
            let confidence = base_confidence.min(cap);

            // Hysteresis: a clear-cut new kind replaces a shown kind whose own rule no longer holds
            // immediately; every other flip must win HYSTERESIS_UPDATES consecutive updates.
            let immediate = clear_cut && !st.shown.is_some_and(|k| own_rule_holds(k, bw_cond, ipc, dram_exp, l3_exp));
            let shown_now = st.shown;
            let (kind, reason) = match shown_now {
                None => {
                    st.shown = Some(raw);
                    st.shown_reason = rule;
                    st.pending = None;
                    (raw, st.shown_reason.clone())
                }
                Some(cur) if cur == raw => {
                    st.pending = None;
                    st.shown_reason = rule;
                    (cur, st.shown_reason.clone())
                }
                Some(cur) => {
                    let count = match st.pending {
                        Some((k, c)) if k == raw => c + 1,
                        _ => 1,
                    };
                    if immediate || count >= HYSTERESIS_UPDATES {
                        st.shown = Some(raw);
                        st.shown_reason = rule;
                        st.pending = None;
                        (raw, st.shown_reason.clone())
                    } else {
                        st.pending = Some((raw, count));
                        (
                            cur,
                            format!(
                                "{} [candidate: {} {}/{}]",
                                st.shown_reason,
                                label(raw),
                                count,
                                HYSTERESIS_UPDATES
                            ),
                        )
                    }
                }
            };

            row.bottleneck = Some(BottleneckInfo {
                kind,
                confidence,
                dram_exposure: dram_exp,
                l3_exposure: l3_exp,
                dram_stall_bound: stall,
                dram_ns_used: dram_ns,
                reason,
            });
        }

        // Forget processes that are gone.
        self.procs.retain(|_, s| s.seen == gen_id);

        Saturation {
            bw_utilisation: util,
            bw_vs_measured: input.ceiling_measured,
            latency_ratio: ratio,
            congested,
            expected_dram_ns: expected,
            level,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::{LevelLatency, PmcCounts, ProcessMem};
    use std::time::SystemTime;

    const DRAM_NS: f64 = 100.0;
    const CEILING: f64 = 15e9;

    fn lat(dram_ns: f64, idle: Option<f64>) -> LatencySample {
        LatencySample {
            taken_at: SystemTime::UNIX_EPOCH,
            l1: None,
            l2: None,
            l3: Some(LevelLatency { ns: 20.0, cycles: 48.0 }),
            dram_ns,
            dram_best_ns: dram_ns,
            dram_idle_ns: idle,
            page_size: 4096,
            probe_cpu: 0,
            numa_node: 0,
            tsc_ghz: 2.4,
            duty_cycle: 0.001,
        }
    }

    /// Row on one core at 2 GHz (cpu 100%).
    fn row(pid: u32, cycles: u64, instr: u64, misses: u64, refs: u64) -> ProcessRow {
        ProcessRow {
            mem: ProcessMem {
                key: ProcKey { pid, create_time: 1 },
                cpu_percent: 100.0,
                ..Default::default()
            },
            pmc: Some(PmcCounts { llc_misses: misses, llc_references: refs, instructions: instr, cycles }),
            est_bytes_per_sec: Some(misses as f64 * 64.0),
            bottleneck: None,
        }
    }

    struct Env {
        total_bps: f64,
        lost: u64,
        lat: LatencySample,
    }
    impl Env {
        fn new(total_bps: f64) -> Env {
            Env { total_bps, lost: 0, lat: lat(DRAM_NS, Some(DRAM_NS)) }
        }
        fn run(&self, c: &mut Classifier, rows: &mut [ProcessRow]) -> Saturation {
            c.update(ClassifyInput {
                rows,
                latency: &self.lat,
                total_bps: self.total_bps,
                ceiling_bps: CEILING,
                ceiling_measured: true,
                events_lost: self.lost,
                logical_cpus: 28,
                curve: None,
            })
        }
    }

    fn classify_one(env: &Env, r: ProcessRow) -> BottleneckInfo {
        let mut c = Classifier::new();
        let mut rows = [r];
        env.run(&mut c, &mut rows);
        rows[0].bottleneck.clone().unwrap()
    }

    // exposure = misses * 100ns * 2GHz / 2e9 cycles = misses * 1e-7
    #[test]
    fn insufficient_cycles() {
        let b = classify_one(&Env::new(1e9), row(1, 40_000_000, 40_000_000, 1_000_000, 2_000_000));
        assert_eq!(b.kind, BottleneckKind::InsufficientData);
        assert_eq!(b.confidence, Confidence::Low);
        assert!(b.reason.contains("insufficient"));
    }

    #[test]
    fn insufficient_on_lost_events() {
        let mut env = Env::new(1e9);
        env.lost = 5;
        let b = classify_one(&env, row(1, 2_000_000_000, 2_000_000_000, 1_000_000, 2_000_000));
        assert_eq!(b.kind, BottleneckKind::InsufficientData);
        assert_eq!(b.confidence, Confidence::Low);
        assert!(b.reason.contains("lost"));
    }

    #[test]
    fn no_pmc_means_no_verdict() {
        let mut r = row(1, 2_000_000_000, 1_000_000_000, 0, 0);
        r.pmc = None;
        r.bottleneck = Some(BottleneckInfo {
            kind: BottleneckKind::Compute,
            confidence: Confidence::High,
            dram_exposure: 0.0,
            l3_exposure: 0.0,
            dram_stall_bound: 0.0,
            dram_ns_used: 0.0,
            reason: String::new(),
        });
        let mut rows = [r];
        Env::new(0.0).run(&mut Classifier::new(), &mut rows);
        assert!(rows[0].bottleneck.is_none());
    }

    #[test]
    fn compute_when_exposures_low() {
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 4_000_000_000, 100_000, 300_000));
        assert_eq!(b.kind, BottleneckKind::Compute);
        assert!(b.dram_exposure < 0.15 && b.l3_exposure < 0.15);
    }

    #[test]
    fn dram_latency_rule() {
        // exposure 0.5, IPC 0.4, util ~6.7%
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 800_000_000, 5_000_000, 6_000_000));
        assert_eq!(b.kind, BottleneckKind::DramLatency);
        assert!((b.dram_exposure - 0.5).abs() < 1e-9, "{}", b.dram_exposure);
        assert!(b.reason.contains("exposure 0.50"), "{}", b.reason);
        assert!(b.reason.contains("IPC 0.40"), "{}", b.reason);
    }

    #[test]
    fn dram_latency_requires_low_ipc() {
        // Same exposure, IPC 1.5 -> falls through; not latency-bound.
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 3_000_000_000, 5_000_000, 6_000_000));
        assert_ne!(b.kind, BottleneckKind::DramLatency);
        assert_eq!(b.kind, BottleneckKind::Compute);
    }

    #[test]
    fn dram_streaming_rule() {
        // exposure 1.6 (16M misses/s -> 1.0 GB/s... 16e6*64=1.02 GB/s), util 7%
        let b = classify_one(&Env::new(1.1e9), row(1, 2_000_000_000, 2_000_000_000, 16_000_000, 20_000_000));
        assert_eq!(b.kind, BottleneckKind::DramStreaming);
        assert!(b.dram_exposure > 1.2);
    }

    #[test]
    fn dram_bandwidth_by_share_when_saturated() {
        // util 0.8, process share 50%.
        let total = 0.8 * CEILING;
        let mut r = row(1, 2_000_000_000, 2_000_000_000, 10_000_000, 12_000_000);
        r.est_bytes_per_sec = Some(total * 0.5);
        let b = classify_one(&Env::new(total), r);
        assert_eq!(b.kind, BottleneckKind::DramBandwidth);
        assert!(b.reason.contains("bandwidth"));
    }

    #[test]
    fn saturated_but_small_share_is_not_bandwidth() {
        let total = 0.8 * CEILING;
        let mut r = row(1, 2_000_000_000, 2_000_000_000, 100_000, 200_000);
        r.est_bytes_per_sec = Some(total * 0.1);
        let b = classify_one(&Env::new(total), r);
        assert_ne!(b.kind, BottleneckKind::DramBandwidth);
    }

    #[test]
    fn dram_bandwidth_by_absolute_share_of_ceiling() {
        // Process alone uses 35% of the ceiling while system util is only 40%.
        let mut r = row(1, 2_000_000_000, 2_000_000_000, 10_000_000, 12_000_000);
        r.est_bytes_per_sec = Some(0.35 * CEILING);
        let b = classify_one(&Env::new(0.4 * CEILING), r);
        assert_eq!(b.kind, BottleneckKind::DramBandwidth);
    }

    #[test]
    fn l3_latency_rule() {
        // hits 20M/s * 20 ns * 2 GHz / 2e9 = 0.4; misses 100k -> dram 0.01
        let b = classify_one(&Env::new(1e8), row(1, 2_000_000_000, 1_500_000_000, 100_000, 20_100_000));
        assert_eq!(b.kind, BottleneckKind::L3Latency);
        assert!((b.l3_exposure - 0.4).abs() < 1e-9, "{}", b.l3_exposure);
        assert!(b.dram_exposure < 0.3);
    }

    #[test]
    fn l3_not_flagged_when_dram_exposure_high() {
        // dram 0.5, IPC 0.85 (no latency rule) and L3 exposure 0.4 -> Mixed, not L3.
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 1_700_000_000, 5_000_000, 25_000_000));
        assert_eq!(b.kind, BottleneckKind::Mixed);
    }

    #[test]
    fn nothing_matched_falls_back_to_mixed() {
        // exposure 0.3, IPC 1.0: between LOW_EXP and LAT_EXP, no rule matches.
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 2_000_000_000, 3_000_000, 3_000_000));
        assert_eq!(b.kind, BottleneckKind::Mixed);
        assert!(b.reason.contains("mixed"));
    }

    #[test]
    fn high_ipc_is_compute_despite_exposure() {
        // svchost-like: IPC 2.2, exposure 0.8.
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 4_400_000_000, 8_000_000, 9_000_000));
        assert_eq!(b.kind, BottleneckKind::Compute);
        assert!(b.reason.contains("IPC 2.20"), "{}", b.reason);
        assert!(b.reason.contains("memory not limiting"), "{}", b.reason);
    }

    #[test]
    fn moderate_exposure_and_ipc_is_mixed_with_capped_confidence() {
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 1_700_000_000, 9_000_000, 10_000_000));
        assert_eq!(b.kind, BottleneckKind::Mixed);
        assert_eq!(b.confidence, Confidence::Medium);
    }

    #[test]
    fn idle_and_system_rows() {
        let env = Env::new(1e9);
        let mut rows = [row(0, 2_000_000_000, 2_000_000_000, 1_000_000, 2_000_000)];
        env.run(&mut Classifier::new(), &mut rows);
        assert!(rows[0].bottleneck.is_none());
        let b = classify_one(&env, row(4, 2_000_000_000, 2_000_000_000, 1_000_000, 2_000_000));
        assert_eq!(b.kind, BottleneckKind::InsufficientData);
        assert_eq!(b.confidence, Confidence::Low);
        assert!(b.reason.contains("kernel aggregate"));
        let mut r = row(99, 2_000_000_000, 2_000_000_000, 1_000_000, 2_000_000);
        r.mem.name = "Registry".into();
        assert_eq!(classify_one(&env, r).kind, BottleneckKind::InsufficientData);
    }

    #[test]
    fn noisy_loaded_median_ignored_when_not_congested() {
        let mut env = Env::new(1e8);
        env.lat = lat(300.0, Some(100.0)); // power jitter at 0.7% util
        let b = classify_one(&env, row(1, 2_000_000_000, 800_000_000, 5_000_000, 6_000_000));
        assert!((b.dram_ns_used - 100.0).abs() < 1e-9);
        assert!((b.dram_exposure - 0.5).abs() < 1e-9, "{}", b.dram_exposure);
        assert!(b.reason.contains("100 ns idle baseline"), "{}", b.reason);
    }

    #[test]
    fn congested_uses_loaded_median() {
        let mut env = Env::new(0.7 * CEILING);
        env.lat = lat(130.0, Some(100.0));
        let mut c = Classifier::new();
        let mut b = None;
        for _ in 0..3 {
            let mut rows = [row(1, 2_000_000_000, 800_000_000, 5_000_000, 6_000_000)];
            env.run(&mut c, &mut rows);
            b = rows[0].bottleneck.clone();
        }
        let b = b.unwrap();
        assert!((b.dram_ns_used - 130.0).abs() < 1e-9, "{}", b.dram_ns_used);
        assert!((b.dram_exposure - 0.65).abs() < 0.2);
    }

    #[test]
    fn curve_expected_ns_used_when_calibrated() {
        let env = Env::new(5e9);
        let curve = [pt(10.0, Some(140.0))];
        let mut rows = [row(1, 2_000_000_000, 800_000_000, 5_000_000, 6_000_000)];
        Classifier::new().update(ClassifyInput {
            rows: &mut rows,
            latency: &env.lat,
            total_bps: 5e9,
            ceiling_bps: CEILING,
            ceiling_measured: true,
            events_lost: 0,
            logical_cpus: 28,
            curve: Some(&curve),
        });
        let b = rows[0].bottleneck.clone().unwrap();
        assert!((b.dram_ns_used - 120.0).abs() < 1e-9, "{}", b.dram_ns_used);
        assert!(b.reason.contains("120 ns expected from curve at 5.0 GB/s"), "{}", b.reason);
    }

    #[test]
    fn stall_bound_formula() {
        assert!((dram_stall_bound(0.9, 0.85) - 0.7875).abs() < 1e-12);
        assert!((dram_stall_bound(0.3, 0.85) - 0.3).abs() < 1e-12);
        assert_eq!(dram_stall_bound(0.5, 5.0), 0.0);
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 1_700_000_000, 9_000_000, 10_000_000));
        assert!((b.dram_stall_bound - 0.7875).abs() < 1e-9, "{}", b.dram_stall_bound);
    }

    #[test]
    fn confidence_capped_near_thresholds() {
        // exposure 1.25 (within 15% of 1.2), IPC 1.0, 2 GHz cycles -> would be High.
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 2_000_000_000, 12_500_000, 13_000_000));
        assert_eq!(b.kind, BottleneckKind::DramStreaming);
        assert_eq!(b.confidence, Confidence::Medium);
        // exposure 2.0, clearly streaming -> High.
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 2_000_000_000, 20_000_000, 21_000_000));
        assert_eq!(b.kind, BottleneckKind::DramStreaming);
        assert_eq!(b.confidence, Confidence::High);
        // exposure 0.5, IPC 0.4: clear latency verdict stays High; 0.42 is near 0.4 -> Medium.
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 800_000_000, 5_000_000, 6_000_000));
        assert_eq!(b.confidence, Confidence::High);
        let b = classify_one(&Env::new(1e9), row(1, 2_000_000_000, 800_000_000, 4_200_000, 5_000_000));
        assert_eq!(b.kind, BottleneckKind::DramLatency);
        assert_eq!(b.confidence, Confidence::Medium);
    }

    #[test]
    fn ghz_derived_from_cpu_percent_and_clamped() {
        // cycles 1e9 at 50% cpu -> 2 GHz; exposure = misses*100*2/1e9.
        let mut r = row(1, 1_000_000_000, 500_000_000, 2_500_000, 3_000_000);
        r.mem.cpu_percent = 50.0;
        let b = classify_one(&Env::new(1e8), r);
        assert!((b.dram_exposure - 0.5).abs() < 1e-9, "{}", b.dram_exposure);
        // 10% cpu -> 10 GHz clamped to 3.3.
        let mut r = row(1, 1_000_000_000, 500_000_000, 2_500_000, 3_000_000);
        r.mem.cpu_percent = 10.0;
        let b = classify_one(&Env::new(1e8), r);
        assert!((b.dram_exposure - 2_500_000.0 * 100.0 * 3.3 / 1e9).abs() < 1e-9);
    }

    #[test]
    fn ema_smooths_exposure() {
        let env = Env::new(1e8);
        let mut c = Classifier::new();
        let mut rows = [row(1, 2_000_000_000, 4_000_000_000, 5_000_000, 5_000_000)]; // 0.5
        env.run(&mut c, &mut rows);
        assert!((rows[0].bottleneck.as_ref().unwrap().dram_exposure - 0.5).abs() < 1e-9);
        let mut rows = [row(1, 2_000_000_000, 4_000_000_000, 0, 0)]; // raw 0
        env.run(&mut c, &mut rows);
        let e = rows[0].bottleneck.as_ref().unwrap().dram_exposure;
        assert!((e - 0.3).abs() < 1e-9, "{e}"); // 0.4*0 + 0.6*0.5
    }

    const KEY1: ProcKey = ProcKey { pid: 1, create_time: 1 };

    fn shown_of(c: &Classifier) -> Option<BottleneckKind> {
        c.procs[&KEY1].shown
    }

    /// Classifier whose pid-1 state already shows `kind` with the given smoothed exposures.
    fn primed(kind: BottleneckKind, dram: f64, l3: f64) -> Classifier {
        let mut c = Classifier::new();
        c.procs.insert(
            KEY1,
            ProcState { dram_ema: Some(dram), l3_ema: Some(l3), shown: Some(kind), shown_reason: "old".into(), ..Default::default() },
        );
        c
    }

    fn step(env: &Env, c: &mut Classifier, r: ProcessRow) -> BottleneckInfo {
        let mut rows = [r];
        env.run(c, &mut rows);
        rows[0].bottleneck.clone().unwrap()
    }

    #[test]
    fn clear_cut_flip_is_immediate_when_shown_rule_fails() {
        let env = Env::new(1e8);
        let mut c = Classifier::new();
        // IPC 2.0 -> Compute shown.
        let b = step(&env, &mut c, row(1, 2_000_000_000, 4_000_000_000, 0, 0));
        assert_eq!(b.kind, BottleneckKind::Compute);
        // IPC 0.4, EMA exposure 0.8 (far from 0.4): DramLatency, clear-cut, Compute's rule fails.
        let b = step(&env, &mut c, row(1, 2_000_000_000, 800_000_000, 20_000_000, 21_000_000));
        assert_eq!(b.kind, BottleneckKind::DramLatency);
        assert!(!b.reason.contains("candidate"), "{}", b.reason);
        assert_eq!(shown_of(&c), Some(BottleneckKind::DramLatency));
    }

    #[test]
    fn near_threshold_flip_still_needs_three_updates() {
        let env = Env::new(1e8);
        let mut c = Classifier::new();
        // Exposure 0.42 (within 15% of 0.4) at IPC 2.0: Compute.
        let hi = || row(1, 2_000_000_000, 4_000_000_000, 4_200_000, 4_200_000);
        let lo = || row(1, 2_000_000_000, 800_000_000, 4_200_000, 4_200_000);
        assert_eq!(step(&env, &mut c, hi()).kind, BottleneckKind::Compute);
        // Same exposure at IPC 0.4: raw DramLatency, but near threshold -> held for 2 updates.
        let b = step(&env, &mut c, lo());
        assert_eq!(b.kind, BottleneckKind::Compute);
        assert!(b.reason.contains("[candidate: DRAM latency 1/3]"), "{}", b.reason);
        let b = step(&env, &mut c, lo());
        assert_eq!(b.kind, BottleneckKind::Compute);
        assert!(b.reason.contains("2/3"), "{}", b.reason);
        assert_eq!(step(&env, &mut c, lo()).kind, BottleneckKind::DramLatency);
    }

    #[test]
    fn near_threshold_candidate_streak_resets_when_old_kind_returns() {
        let env = Env::new(1e8);
        let mut c = Classifier::new();
        let hi = || row(1, 2_000_000_000, 4_000_000_000, 4_200_000, 4_200_000);
        let lo = || row(1, 2_000_000_000, 800_000_000, 4_200_000, 4_200_000);
        step(&env, &mut c, hi());
        for _ in 0..2 {
            assert_eq!(step(&env, &mut c, lo()).kind, BottleneckKind::Compute);
        }
        step(&env, &mut c, hi());
        assert_eq!(c.procs[&KEY1].pending, None);
        // Counter restarted: two more contradicting updates still do not flip, the third does.
        for _ in 0..2 {
            assert_eq!(step(&env, &mut c, lo()).kind, BottleneckKind::Compute);
        }
        assert_eq!(step(&env, &mut c, lo()).kind, BottleneckKind::DramLatency);
    }

    #[test]
    fn live_example_streaming_shown_at_exposure_0_92() {
        // rusty-analyzer: exposure 0.92, IPC 0.88 while "DRAM streaming" (needs >= 1.2).
        let env = Env::new(1e8);
        let mut c = primed(BottleneckKind::DramStreaming, 0.92, 0.0);
        let b = step(&env, &mut c, row(1, 2_000_000_000, 1_760_000_000, 9_200_000, 9_200_000));
        assert!((b.dram_exposure - 0.92).abs() < 1e-9, "{}", b.dram_exposure);
        assert_eq!(b.kind, BottleneckKind::Mixed);
        assert!(!b.reason.contains("candidate"), "{}", b.reason);
    }

    #[test]
    fn live_example_l3_latency_shown_at_exposure_0_38() {
        // claude.exe: exposure 0.38 while "L3 latency" (needs exposure < 0.25).
        let env = Env::new(1e8);
        let mut c = primed(BottleneckKind::L3Latency, 0.38, 0.4);
        // 3.8M misses, 20M L3 hits (l3 exposure 0.4), IPC 0.9.
        let b = step(&env, &mut c, row(1, 2_000_000_000, 1_800_000_000, 3_800_000, 23_800_000));
        assert!((b.dram_exposure - 0.38).abs() < 1e-9, "{}", b.dram_exposure);
        assert_eq!(b.kind, BottleneckKind::Mixed);
    }

    #[test]
    fn held_verdict_keeps_candidate_when_shown_rule_still_holds() {
        // Shown DramLatency (d 0.5, IPC 0.4); IPC rises to 1.0 but d >= 0.4 and ... IPC >= 0.7
        // breaks the latency rule, so the flip to Mixed is clear-cut (d 0.5 is not near 0.4) and immediate.
        let env = Env::new(1e8);
        let mut c = primed(BottleneckKind::DramLatency, 0.5, 0.0);
        let b = step(&env, &mut c, row(1, 2_000_000_000, 2_000_000_000, 5_000_000, 5_000_000));
        assert_eq!(b.kind, BottleneckKind::Mixed);
        // Shown streaming (d 1.5, IPC 1.0) with IPC dropping to 0.9 and d still >= 1.2: same raw kind.
        let mut c = primed(BottleneckKind::DramStreaming, 1.5, 0.0);
        let b = step(&env, &mut c, row(1, 2_000_000_000, 1_800_000_000, 15_000_000, 15_000_000));
        assert_eq!(b.kind, BottleneckKind::DramStreaming);
        // Shown Compute by IPC (>= 1.5) while d is high: rule still holds, a clear-cut DramLatency
        // candidate cannot appear (IPC rule has precedence), so nothing flips.
        let mut c = primed(BottleneckKind::Compute, 0.8, 0.0);
        let b = step(&env, &mut c, row(1, 2_000_000_000, 3_200_000_000, 8_000_000, 8_000_000));
        assert_eq!(b.kind, BottleneckKind::Compute);
    }

    #[test]
    fn insufficient_data_is_immediate_and_resets_hysteresis() {
        let env = Env::new(1e8);
        let mut c = Classifier::new();
        let mut rows = [row(1, 2_000_000_000, 4_000_000_000, 0, 0)];
        env.run(&mut c, &mut rows);
        let mut rows = [row(1, 10_000_000, 10_000_000, 0, 0)];
        env.run(&mut c, &mut rows);
        assert_eq!(rows[0].bottleneck.as_ref().unwrap().kind, BottleneckKind::InsufficientData);
        // Back with data: shown immediately, no 3-update delay.
        let mut rows = [row(1, 2_000_000_000, 400_000_000, 20_000_000, 21_000_000)];
        env.run(&mut c, &mut rows);
        assert_ne!(rows[0].bottleneck.as_ref().unwrap().kind, BottleneckKind::InsufficientData);
    }

    #[test]
    fn confidence_levels() {
        let env = Env::new(1e8);
        let b = classify_one(&env, row(1, 600_000_000, 600_000_000, 0, 0));
        assert_eq!(b.confidence, Confidence::High);
        let b = classify_one(&env, row(1, 200_000_000, 200_000_000, 0, 0));
        assert_eq!(b.confidence, Confidence::Medium);
        let b = classify_one(&env, row(1, 80_000_000, 80_000_000, 0, 0));
        assert_eq!(b.confidence, Confidence::Low);
        assert_eq!(b.kind, BottleneckKind::Compute);
    }

    #[test]
    fn state_is_dropped_for_vanished_processes() {
        let env = Env::new(1e8);
        let mut c = Classifier::new();
        let mut rows = [row(1, 2_000_000_000, 4_000_000_000, 0, 0), row(2, 2_000_000_000, 4_000_000_000, 0, 0)];
        env.run(&mut c, &mut rows);
        assert_eq!(c.procs.len(), 2);
        let mut rows = [row(2, 2_000_000_000, 4_000_000_000, 0, 0)];
        env.run(&mut c, &mut rows);
        assert_eq!(c.procs.len(), 1);
    }

    #[test]
    fn saturation_utilisation_and_ratio() {
        let mut env = Env::new(0.3 * CEILING);
        env.lat = lat(120.0, Some(100.0));
        let sat = env.run(&mut Classifier::new(), &mut []);
        assert!((sat.bw_utilisation - 0.3).abs() < 1e-9);
        assert!(sat.bw_vs_measured);
        assert!((sat.latency_ratio.unwrap() - 1.2).abs() < 1e-9);
        assert!(!sat.congested);
        // loaded faster than idle clamps to 1
        env.lat = lat(80.0, Some(100.0));
        assert_eq!(env.run(&mut Classifier::new(), &mut []).latency_ratio, Some(1.0));
        // no idle baseline
        env.lat = lat(80.0, None);
        assert_eq!(env.run(&mut Classifier::new(), &mut []).latency_ratio, None);
    }

    #[test]
    fn congestion_needs_three_updates_and_util() {
        let mut env = Env::new(0.7 * CEILING);
        env.lat = lat(130.0, Some(100.0)); // ratio 1.3
        let mut c = Classifier::new();
        assert!(!env.run(&mut c, &mut []).congested);
        assert!(!env.run(&mut c, &mut []).congested);
        assert!(env.run(&mut c, &mut []).congested);
        // streak broken by one calm update
        env.lat = lat(110.0, Some(100.0));
        assert!(!env.run(&mut c, &mut []).congested);
        env.lat = lat(130.0, Some(100.0));
        assert!(!env.run(&mut c, &mut []).congested);
        assert!(!env.run(&mut c, &mut []).congested);
        assert!(env.run(&mut c, &mut []).congested);
        // low utilisation suppresses the flag even with a long streak
        env.total_bps = 0.4 * CEILING;
        assert!(!env.run(&mut c, &mut []).congested);
    }

    #[test]
    fn unmeasured_ceiling_is_reported() {
        let env = Env::new(1e9);
        let sat = Classifier::new().update(ClassifyInput {
            rows: &mut [],
            latency: &env.lat,
            total_bps: 1e9,
            ceiling_bps: 19.2e9,
            ceiling_measured: false,
            events_lost: 0,
            logical_cpus: 28,
            curve: None,
        });
        assert!(!sat.bw_vs_measured);
        assert!((sat.bw_utilisation - 1e9 / 19.2e9).abs() < 1e-12);
    }

    fn pt(gbps: f64, ns: Option<f64>) -> CurvePoint {
        CurvePoint { bytes_per_sec: gbps * 1e9, dram_ns: ns, ..Default::default() }
    }

    #[test]
    fn expected_interpolates_and_prepends_idle() {
        let curve = [pt(10.0, Some(140.0)), pt(14.0, Some(500.0))];
        // between idle (0, 100) and first point (10, 140)
        assert!((expected_dram_ns(&curve, 100.0, 5e9) - 120.0).abs() < 1e-9);
        assert!((expected_dram_ns(&curve, 100.0, 0.0) - 100.0).abs() < 1e-9);
        // between two points
        assert!((expected_dram_ns(&curve, 100.0, 12e9) - 320.0).abs() < 1e-9);
        assert!((expected_dram_ns(&curve, 100.0, 10e9) - 140.0).abs() < 1e-9);
    }

    #[test]
    fn expected_clamps_beyond_last_and_handles_empty() {
        let curve = [pt(10.0, Some(140.0)), pt(14.0, Some(500.0))];
        assert_eq!(expected_dram_ns(&curve, 100.0, 50e9), 500.0);
        assert_eq!(expected_dram_ns(&[], 100.0, 5e9), 100.0);
    }

    #[test]
    fn expected_skips_points_without_latency_and_sorts() {
        let curve = [pt(14.0, Some(500.0)), pt(12.0, None), pt(10.0, Some(140.0))];
        assert!((expected_dram_ns(&curve, 100.0, 12e9) - 320.0).abs() < 1e-9);
    }

    #[test]
    fn congestion_level_branches() {
        use CongestionLevel::*;
        assert_eq!(congestion_level(None, Some(3.0), true), Unknown);
        assert_eq!(congestion_level(Some(0.9), Some(1.0), true), Congested);
        assert_eq!(congestion_level(Some(0.3), Some(1.25), false), Loaded);
        assert_eq!(congestion_level(Some(0.8), Some(2.0), false), Loaded);
        assert_eq!(congestion_level(Some(0.1), Some(2.0), false), PowerJitter);
        assert_eq!(congestion_level(Some(0.29), Some(1.25), false), PowerJitter);
        assert_eq!(congestion_level(Some(0.5), Some(1.2), false), Ok);
        assert_eq!(congestion_level(Some(0.1), None, false), Ok);
    }

    #[test]
    fn classifier_fills_expected_and_level() {
        let mut env = Env::new(0.1 * CEILING);
        env.lat = lat(200.0, Some(100.0));
        let curve = [pt(10.0, Some(140.0))];
        let sat = Classifier::new().update(ClassifyInput {
            rows: &mut [],
            latency: &env.lat,
            total_bps: env.total_bps,
            ceiling_bps: CEILING,
            ceiling_measured: true,
            events_lost: 0,
            logical_cpus: 28,
            curve: Some(&curve),
        });
        assert_eq!(sat.level, CongestionLevel::PowerJitter);
        let e = sat.expected_dram_ns.unwrap();
        assert!((e - (100.0 + 40.0 * 1.5 / 10.0)).abs() < 1e-9, "{e}");
    }
}
