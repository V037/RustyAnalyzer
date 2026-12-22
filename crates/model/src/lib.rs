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
    /// Game bottleneck mode.
    pub game: GameSnapshot,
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
            game: GameSnapshot::default(),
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

// ---------------------------------------------------------------------------
// Game bottleneck mode (docs/GAME_BOTTLENECK.md). Owned by the architect.
// ---------------------------------------------------------------------------

/// What the user chose to analyse. Followed by exe name so a relaunch (Roblox starts a new
/// process per server) keeps the same session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TargetSel {
    /// Lock onto the foreground app that is presenting frames.
    #[default]
    Auto,
    /// A specific executable, matched case-insensitively (e.g. "RobloxPlayerBeta.exe").
    Exe(String),
}

/// An app that can be picked: has a visible top-level window and/or presents frames.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Candidate {
    pub pid: u32,
    pub exe: String,
    pub title: String,
    /// Frames per second over the last ~2 s, None if not presenting.
    pub fps: Option<f32>,
    pub is_foreground: bool,
}

/// How frames reach the screen (from DxgKrnl / DXGI events; Unknown if not determined).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresentMode {
    #[default]
    Unknown,
    /// Composed by DWM (windowed / borderless without independent flip).
    Composed,
    /// Independent flip / hardware flip (borderless or fullscreen, low latency).
    IndependentFlip,
    /// Legacy exclusive fullscreen.
    ExclusiveFullscreen,
}

/// One unusually long frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Stutter {
    /// Seconds since the session (or app) started, on the snapshot clock.
    pub at_secs: f64,
    pub frame_ms: f32,
    /// Plain-language cause if one correlated ("disk loading", "paging", "Chrome spiked"), else None.
    pub cause: Option<String>,
}

/// Frame statistics of the target over the analysis window (~5 s live, whole session in reports).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FrameStats {
    pub pid: u32,
    pub fps_avg: f32,
    pub frame_ms_avg: f32,
    /// 99th percentile frame time.
    pub frame_ms_p99: f32,
    /// 1000 / p99, "1% low".
    pub low1_fps: f32,
    /// SyncInterval of the last present (0 = V-Sync off), None if unknown (e.g. Vulkan).
    pub sync_interval: Option<u32>,
    pub present_mode: PresentMode,
    /// Thread that calls Present most often (the render/main thread candidate).
    pub presenter_tid: Option<u32>,
    /// Recent frame times in ms, oldest first (≤ 600 entries) for the graph.
    pub recent_ms: Vec<f32>,
    pub stutters: Vec<Stutter>,
}

/// One thread of the target process over the last interval.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ThreadStat {
    pub tid: u32,
    pub name: Option<String>,
    /// Run time / wall time, 0..=1 (fraction of one logical CPU).
    pub busy: f32,
    pub counts: PmcCounts,
    pub is_presenter: bool,
    /// Fraction of wall time spent in Sleep-like waits (CSwitch OldThreadWaitReason DelayExecution),
    /// 0..=1. A high value on the main thread suggests an engine frame limiter.
    pub sleep_share: f32,
}

/// GPU-side signals for the target (PDH, no handles to the game).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GpuStats {
    /// Max over engines of the target's GPU engine utilisation (3D usually), 0..=1.
    pub util: f32,
    /// Whole-adapter busiest engine, 0..=1 (other apps included).
    pub adapter_util: f32,
    pub proc_dedicated_bytes: u64,
    pub proc_shared_bytes: u64,
    pub adapter_dedicated_used: u64,
    /// 0 if unknown.
    pub adapter_dedicated_total: u64,
}

/// System/target pressure signals used for RAM-space, disk, and throttling checks.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pressure {
    pub target_hard_faults_per_sec: f64,
    pub target_read_bytes_per_sec: f64,
    pub pages_input_per_sec: f64,
    pub available_bytes: u64,
    pub commit_bytes: u64,
    pub commit_limit_bytes: u64,
    /// "% Processor Performance" (100 = base clock; >100 turbo; <100 throttled).
    pub cpu_perf_pct: f32,
    /// Effective GHz of the presenter thread from PMC cycles / run time, if known.
    pub presenter_ghz: Option<f32>,
}

/// The plain-language verdicts (docs/GAME_BOTTLENECK.md "Verdicts").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GameVerdict {
    #[default]
    NotSure,
    /// Hitting a frame cap / V-Sync with headroom.
    Capped,
    Gpu,
    /// One CPU thread (the game's main/render thread) is the limit.
    CpuMainThread,
    /// Same, and a large part of that thread's time waits on RAM speed.
    CpuWaitingRam,
    /// Most logical CPUs busy.
    CpuAllCores,
    /// No single core is full, but the game's CPU work runs as a chain (main thread waits on
    /// physics/helper threads, or main → render → GPU run one after another).
    CpuChain,
    /// Neither the GPU nor any CPU chain is near full: the game waits on itself
    /// (engine timing/synchronisation or a non-standard limiter).
    EngineLimited,
    /// Paging: not enough RAM space.
    RamSpace,
    /// Graphics memory over budget.
    Vram,
    /// Smooth most of the time; spikes from loading/background.
    Stutters,
}

/// One part of the per-frame chain, e.g. ("Game thread", 28.0).
#[derive(Debug, Clone, PartialEq)]
pub struct ChainPart {
    pub label: String,
    pub ms: f32,
    /// Part runs in parallel with the previous one (drawn stacked under it) rather than after it.
    pub parallel: bool,
}

/// "What would help" line.
#[derive(Debug, Clone, PartialEq)]
pub struct Advice {
    pub text: String,
    /// Optional "up to" FPS range, only when defensible.
    pub fps_range: Option<(f32, f32)>,
}

/// Live analysis of the target, produced by the `analysis` crate in the aggregator.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GameAnalysis {
    pub exe: String,
    pub pid: u32,
    pub frames: FrameStats,
    pub gpu: GpuStats,
    /// Top threads of the target by busy, presenter first (≤ 8).
    pub threads: Vec<ThreadStat>,
    pub pressure: Pressure,
    /// "Game's main thread busy" 0..=1 (presenter or busiest thread).
    pub main_thread_busy: f32,
    /// Upper bound of the main thread's time waiting on RAM, 0..=1 (None without PMC).
    pub main_thread_ram_share: Option<f32>,
    /// Honest (low, high) range of the critical thread's time waiting on RAM, 0..=1.
    pub ram_share_range: Option<(f32, f32)>,
    /// Name of the thread treated as the game's main thread (e.g. "GameThread").
    pub main_thread_name: Option<String>,
    /// FPS the graphics card could reach if nothing else waited: fps / gpu util (None if util tiny).
    pub gpu_fps_capacity: Option<f32>,
    /// Per-frame time of the parts of the CPU/GPU chain, for the chain bar (ms per frame).
    pub chain: Vec<ChainPart>,
    /// Instantaneous verdict (after the 10 s majority / 3 s hold smoothing).
    pub verdict: GameVerdict,
    pub confidence: Option<Confidence>,
    /// One plain sentence with the deciding numbers.
    pub reason: String,
    /// Secondary line, e.g. "RAM speed is a contributing factor (~20%)".
    pub secondary: Option<String>,
    /// Warning badges (throttling, HAGS lowers GPU accuracy, PMC unavailable, ...).
    pub warnings: Vec<String>,
    pub advice: Vec<Advice>,
}

/// Recording state + finished session summary.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum RecordingState {
    #[default]
    Idle,
    Recording { exe: String, elapsed_secs: f64 },
}

/// Per-second timeline entry of a session.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelinePoint {
    pub at_secs: f64,
    pub verdict: GameVerdict,
    pub fps: f32,
    pub gpu_util: f32,
    pub main_thread_busy: f32,
}

/// Finished session report (also saved to disk for before/after comparison).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionReport {
    pub exe: String,
    /// Unix seconds when recording started.
    pub started_unix: u64,
    pub duration_secs: f64,
    pub fps_avg: f32,
    pub low1_fps: f32,
    /// Share of session time per verdict, sorted descending.
    pub verdict_shares: Vec<(GameVerdict, f32)>,
    pub main_verdict: GameVerdict,
    pub confidence: Option<Confidence>,
    pub summary: String,
    pub secondary: Option<String>,
    pub avg_gpu_util: f32,
    pub avg_main_thread_busy: f32,
    pub avg_main_thread_ram_share: Option<f32>,
    /// Session-average (low, high) range of the critical thread's time waiting on RAM speed.
    pub avg_ram_share_range: Option<(f32, f32)>,
    pub timeline: Vec<TimelinePoint>,
    /// Worst stutters (≤ 10).
    pub worst_stutters: Vec<Stutter>,
    /// Other apps that used the most CPU / RAM bandwidth / GPU during the session: (exe, what).
    pub background: Vec<(String, String)>,
    pub warnings: Vec<String>,
    pub advice: Vec<Advice>,
}

/// Game-mode part of the snapshot.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GameSnapshot {
    pub target: TargetSel,
    pub candidates: Vec<Candidate>,
    pub analysis: Option<GameAnalysis>,
    pub recording: RecordingState,
    /// Most recent finished report (also persisted).
    pub last_report: Option<SessionReport>,
    /// Frame capture status: None = running fine, Some(msg) = unavailable and why.
    pub frames_error: Option<String>,
}
