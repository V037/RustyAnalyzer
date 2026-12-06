//! Shared plain-data types exchanged between the collectors and the UI.
//!
//! This crate is the contract between `collector`, `pmc` and `app`.
//! Keep it dependency-free and change it only deliberately: every other
//! crate compiles against these definitions.

use std::time::{Duration, SystemTime};

/// Size of one cache line on x86. Every LLC miss moves (at least) this many bytes from DRAM.
pub const CACHE_LINE_BYTES: u64 = 64;

// ---------------------------------------------------------------------------
// System memory (no admin needed) — produced by `collector`
// ---------------------------------------------------------------------------

/// Whole-system physical memory figures, in bytes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemTotals {
    pub total_phys: u64,
    pub avail_phys: u64,
    /// total_phys - avail_phys
    pub used_phys: u64,
    pub commit_total: u64,
    pub commit_limit: u64,
    /// System file cache (GetPerformanceInfo SystemCache * PageSize).
    pub system_cache: u64,
    pub kernel_paged: u64,
    pub kernel_nonpaged: u64,
    /// Memory load 0..=100 as reported by GlobalMemoryStatusEx.
    pub load_percent: u32,
    /// RAMMap-style composition (PDH \Memory counters). None if PDH failed.
    pub standby: Option<u64>,
    pub modified: Option<u64>,
    pub free_zero: Option<u64>,
}

/// One memory slot (SMBIOS type 17). Empty slots are included with `populated == false`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DimmInfo {
    pub populated: bool,
    /// Raw DeviceLocator, e.g. "DIMM_B1".
    pub device_locator: String,
    /// Raw BankLabel, e.g. "NODE 1".
    pub bank_label: String,
    /// Parsed channel letter, e.g. 'B'. None if the locator could not be parsed.
    pub channel: Option<char>,
    /// Parsed slot index within the channel, e.g. 1 for "B1".
    pub slot: Option<u8>,
    /// Parsed socket / NUMA node index (0-based), from BankLabel "NODE n" (n-1) when present.
    pub socket: u8,
    pub capacity_bytes: u64,
    /// Rated speed in MT/s.
    pub speed_mts: u32,
    /// Configured (actual) speed in MT/s.
    pub configured_speed_mts: u32,
    pub manufacturer: String,
    pub part_number: String,
    pub serial_number: String,
    /// SMBIOS memory type string, e.g. "DDR4".
    pub memory_type: String,
    /// Data width in bits (usually 64).
    pub data_width_bits: u16,
    /// Number of ranks, 0 if unknown.
    pub ranks: u8,
    /// Registered (RDIMM) bit from SMBIOS type detail.
    pub registered: bool,
}

impl DimmInfo {
    /// Theoretical peak bandwidth of this module's channel in bytes/sec
    /// (configured MT/s * 8 bytes per transfer; DDR channels carry 64 data bits,
    /// ECC modules report 72 but the extra 8 bits are check bits, not payload).
    pub fn peak_bytes_per_sec(&self) -> u64 {
        let mts = if self.configured_speed_mts > 0 { self.configured_speed_mts } else { self.speed_mts };
        mts as u64 * 1_000_000 * 8
    }
}

/// Stable process identity: pids get reused, (pid, create_time) does not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProcKey {
    pub pid: u32,
    /// Process create time as a FILETIME (100ns since 1601). 0 for Idle/System if unknown.
    pub create_time: u64,
}

/// Memory-related facts about one process (no admin needed).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcessMem {
    pub key: ProcKey,
    pub name: String,
    /// Full image path if available.
    pub exe_path: Option<String>,
    pub working_set: u64,
    pub private_bytes: u64,
    pub peak_working_set: u64,
    /// Hard + soft page faults per second since the previous sample.
    pub page_faults_per_sec: f64,
    /// CPU usage in percent of ONE logical core (0..=100*ncpu).
    pub cpu_percent: f32,
}

// ---------------------------------------------------------------------------
// Hardware counters (admin needed) — produced by `pmc`
// ---------------------------------------------------------------------------

/// State of the hardware performance counter session.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum PmcStatus {
    /// Not started yet.
    #[default]
    Idle,
    /// Process is not elevated; counters unavailable.
    NeedsAdmin,
    /// Self-test showed counters stay zero (typically the hypervisor hides the PMU).
    PmuUnavailable(String),
    /// Another tool (WPR, VTune, xperf...) owns the PMC configuration.
    SessionBusy(String),
    /// Session running and self-test passed.
    Running,
    /// Session failed; message is shown to the user verbatim.
    Error(String),
}

/// Raw counter deltas attributed to one process over one interval.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PmcCounts {
    pub llc_misses: u64,
    pub llc_references: u64,
    pub instructions: u64,
    pub cycles: u64,
}

impl PmcCounts {
    pub fn add(&mut self, o: &PmcCounts) {
        self.llc_misses += o.llc_misses;
        self.llc_references += o.llc_references;
        self.instructions += o.instructions;
        self.cycles += o.cycles;
    }
    /// Estimated bytes read from DRAM (demand misses only).
    pub fn est_dram_bytes(&self) -> u64 {
        self.llc_misses * CACHE_LINE_BYTES
    }
    /// LLC misses / LLC references, 0..=1.
    pub fn llc_miss_ratio(&self) -> Option<f64> {
        (self.llc_references > 0).then(|| self.llc_misses as f64 / self.llc_references as f64)
    }
    /// LLC misses per 1000 instructions.
    pub fn mpki(&self) -> Option<f64> {
        (self.instructions > 0).then(|| self.llc_misses as f64 * 1000.0 / self.instructions as f64)
    }
    /// Instructions per cycle.
    pub fn ipc(&self) -> Option<f64> {
        (self.cycles > 0).then(|| self.instructions as f64 / self.cycles as f64)
    }
}

/// One aggregation window from the PMC session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PmcSample {
    pub interval: Duration,
    /// Per-process counts for this interval. Pid 0 = Idle, 4 = System.
    /// create_time may be 0 when the pmc crate could not determine it; the
    /// aggregator then matches on pid only.
    pub per_process: Vec<(ProcKey, PmcCounts)>,
    /// Sum over all processes.
    pub total: PmcCounts,
    /// Events lost by ETW in this interval (non-zero means numbers are undercounted).
    pub events_lost: u64,
}

// ---------------------------------------------------------------------------
// Combined snapshot — produced by `app`'s aggregator, consumed by the UI
// ---------------------------------------------------------------------------

/// Estimated traffic for one memory channel.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChannelEstimate {
    pub socket: u8,
    pub channel: char,
    /// Indices into `Snapshot::dimms` of the modules on this channel.
    pub dimm_indices: Vec<usize>,
    pub est_bytes_per_sec: f64,
    pub peak_bytes_per_sec: f64,
}

/// One row of the process table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcessRow {
    pub mem: ProcessMem,
    /// Counter rates for this process, None when PMC is not running.
    pub pmc: Option<PmcCounts>,
    /// Estimated DRAM read bandwidth in bytes/sec, None when PMC is not running.
    pub est_bytes_per_sec: Option<f64>,
    /// Heuristic bottleneck verdict, None when PMC or latency data is missing.
    pub bottleneck: Option<BottleneckInfo>,
}

/// Everything the UI needs for one frame of data.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub taken_at: SystemTime,
    pub mem: MemTotals,
    pub dimms: Vec<DimmInfo>,
    pub channels: Vec<ChannelEstimate>,
    pub processes: Vec<ProcessRow>,
    pub pmc_status: PmcStatus,
    /// System-wide counters for the last PMC interval, normalised to per-second.
    pub pmc_total_per_sec: Option<PmcCounts>,
    /// Estimated total DRAM read bandwidth, bytes/sec.
    pub est_total_bytes_per_sec: Option<f64>,
    pub events_lost: u64,
    pub cpu_name: String,
    pub logical_cpus: u32,
    pub numa_nodes: u32,
    /// CPU time of RustyAnalyzer itself, percent of one core (honesty about overhead).
    pub self_cpu_percent: f32,
    pub latency: Option<LatencySample>,
    pub calibration: CalibrationState,
    pub saturation: Option<Saturation>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            taken_at: SystemTime::UNIX_EPOCH,
            mem: MemTotals::default(),
            dimms: Vec::new(),
            channels: Vec::new(),
            processes: Vec::new(),
            pmc_status: PmcStatus::Idle,
            pmc_total_per_sec: None,
            est_total_bytes_per_sec: None,
            events_lost: 0,
            cpu_name: String::new(),
            logical_cpus: 0,
            numa_nodes: 0,
            self_cpu_percent: 0.0,
            latency: None,
            calibration: CalibrationState::NotRun,
            saturation: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Latency & saturation — produced by `latency` (probe) and `app` (classifier)
// ---------------------------------------------------------------------------

/// Measured load-to-use latency of one memory level.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LevelLatency {
    pub ns: f64,
    /// Same value in core cycles at the TSC rate (cache latencies are fixed in cycles).
    pub cycles: f64,
}

/// One result of the pointer-chase probe.
#[derive(Debug, Clone, PartialEq)]
pub struct LatencySample {
    pub taken_at: SystemTime,
    /// Cache levels, refreshed every ~30 s (None until first measured).
    pub l1: Option<LevelLatency>,
    pub l2: Option<LevelLatency>,
    pub l3: Option<LevelLatency>,
    /// DRAM load-to-use latency under the current system load, median of sub-runs.
    /// With 4 KiB pages this INCLUDES the TLB page walk (what normal apps experience).
    pub dram_ns: f64,
    /// 10th percentile of the sub-runs ("best case right now").
    pub dram_best_ns: f64,
    /// Idle baseline: minimum over several warmed runs (taken at startup, refined over time).
    pub dram_idle_ns: Option<f64>,
    /// Page size the DRAM buffer used (4096 or 2 MiB).
    pub page_size: u64,
    /// Logical CPU the probe was pinned to and its NUMA node.
    pub probe_cpu: u32,
    pub numa_node: u32,
    /// Calibrated TSC frequency.
    pub tsc_ghz: f64,
    /// Fraction of wall time the probe spent measuring (overhead honesty), 0..1.
    pub duty_cycle: f64,
}

/// One point of the bandwidth-vs-latency curve measured during calibration.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CurvePoint {
    pub threads: u32,
    pub bytes_per_sec: f64,
    /// Loaded DRAM latency measured concurrently by the pointer chase. None if not measured.
    pub dram_ns: Option<f64>,
}

/// Result of the on-demand bandwidth ceiling benchmark.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BandwidthCeiling {
    /// Best read-only bandwidth over the thread sweep, bytes/sec.
    pub read_bps: f64,
    /// Best copy bandwidth (counting read + write bytes), bytes/sec.
    pub copy_bps: f64,
    /// Read-kernel sweep points (threads ascending): the machine's latency-vs-load curve.
    pub curve: Vec<CurvePoint>,
    /// Known bytes read / (LLC misses x 64) during the read kernel; None without PMC.
    pub read_pmc_ratio: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum CalibrationState {
    #[default]
    NotRun,
    /// progress 0..1
    Running(f32),
    Done(BandwidthCeiling),
    Failed(String),
}

/// Likely limiting resource of a process (heuristic, always "est.").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BottleneckKind {
    /// Too few cycles or lost events: no verdict.
    InsufficientData,
    Compute,
    /// Waiting on L3 hits.
    L3Latency,
    /// Few overlapping DRAM misses: pointer-chasing style.
    DramLatency,
    /// Many overlapping DRAM misses but the system is not saturated.
    DramStreaming,
    /// Large share of DRAM traffic while the system is near the measured ceiling.
    DramBandwidth,
    /// Moderate memory exposure with middling IPC: neither clearly core- nor memory-bound.
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BottleneckInfo {
    pub kind: BottleneckKind,
    pub confidence: Confidence,
    /// misses/s x loaded DRAM ns x 1e-9 / (cycles/s / GHz) — "DRAM latency exposure (est.)".
    /// 0.3..1.2 => latency-bound-ish; >1.2 => misses overlap (streaming).
    pub dram_exposure: f64,
    /// Same for L3 hits ((refs - misses) x L3 ns); an UPPER BOUND (refs include L2 prefetches).
    pub l3_exposure: f64,
    /// Honest upper bound on the fraction of cycles stalled on DRAM:
    /// min(dram_exposure, 1 - IPC/IPC_MAX). LLC misses include prefetches, so raw exposure
    /// can exceed what IPC allows.
    pub dram_stall_bound: f64,
    /// DRAM latency (ns) used for the exposure: curve-expected at current bandwidth when
    /// calibrated, else the idle baseline; the loaded median only when congested.
    pub dram_ns_used: f64,
    /// Human-readable rule that fired, with the numbers.
    pub reason: String,
}

/// System-wide saturation indicators.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Saturation {
    /// Est. total DRAM traffic / measured read ceiling (or theoretical peak if not calibrated), 0..
    pub bw_utilisation: f64,
    /// True if utilisation is against a measured ceiling rather than theoretical peak.
    pub bw_vs_measured: bool,
    /// Loaded / idle DRAM latency, clamped >= 1.
    pub latency_ratio: Option<f64>,
    /// Sustained congestion (ratio >= 1.25 for 3 samples AND utilisation > 50%).
    pub congested: bool,
    /// DRAM latency the calibration curve predicts at the current bandwidth
    /// (interpolated, idle baseline at 0 GB/s). None without a calibration or bandwidth.
    pub expected_dram_ns: Option<f64>,
    /// What the top-bar chip should say.
    pub level: CongestionLevel,
}

/// Interpretation of loaded DRAM latency. At low bandwidth, latency above idle is caused by
/// power management (core/uncore clocking down), not by contention.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CongestionLevel {
    /// No bandwidth data (PMC off) — latency alone can't tell contention from power saving.
    #[default]
    Unknown,
    Ok,
    /// Latency well above idle but bandwidth low: power-state jitter, not contention.
    PowerJitter,
    /// Substantial bandwidth use and latency rising with it.
    Loaded,
    /// Sustained: utilisation > 50% and latency >= 1.25x idle for 3 samples.
    Congested,
}
