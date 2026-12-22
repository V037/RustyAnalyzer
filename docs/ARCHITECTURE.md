# RustyAnalyzer — Architecture

A Windows 11 desktop app that shows physical RAM usage, the installed memory modules, and **estimated** DRAM bandwidth per process, per channel and per stick. It also visualizes how CPU cycles pull data from RAM into the caches.

Stack: Rust 2024, eframe/egui 0.38, rendered by wgpu **forced to the DirectX 12 backend**, plus raw `windows` crate APIs. There are no kernel drivers.

## Honesty rules (apply everywhere)

- **Exact** (no admin needed): RAM totals, memory composition, slots/modules, per-process working set, private bytes and page faults.
- **Exact counter values**, but attributed at context switches and profile ticks (admin needed): LLC misses, LLC references, instructions retired, core cycles, and the ratios derived from them (miss %, MPKI, IPC).
- **Estimates** that must be labelled "est." in the UI:
  - DRAM traffic = `LLCMisses × 64 B`. This is *LLC fill traffic* (demand reads, RFO stores and L2 prefetch). Writebacks, non-temporal stores and DMA are **not** included.
  - Per-channel / per-stick traffic = total split across populated channels, assuming even interleaving, then within a channel by capacity. With a single populated channel this is exactly 100% to that channel. Say so in the UI.
- When counters are unavailable, **grey out** the PMC columns and show the reason. Do not hide them.

## Workspace

```
crates/model      shared plain-data types (the contract). Owned by the architect. Do not edit without asking.
crates/collector  no-admin data: memory totals, SMBIOS slots, processes, elevation helpers
crates/pmc        admin-only ETW hardware-counter session + `pmc-probe` CLI
crates/app        eframe UI (DX12), mock data source, aggregator
```

`app` depends on `collector` and `pmc` only with the `live` feature, so the UI builds and runs on mock data (`cargo run -p app`) while the other crates are still in progress.

Shared dependency versions live in the root `[workspace.dependencies]` (`windows = "0.101"`, `crossbeam-channel`, `log`). Use them as `windows = { workspace = true, features = [...] }`.

## Data flow

```
collector (1 Hz) ─┐
                  ├─> app::aggregator ──Snapshot──> crossbeam channel ──> UI thread
pmc (4 Hz)       ─┘   (joins by ProcKey, then pid)                      (request_repaint_after)
```

The aggregator runs on its own thread. It keeps the latest `PmcSample`s, normalises them to per-second rates, joins them to the processes, computes `ChannelEstimate`s and sends a `Snapshot` every ~500 ms.

## `collector` public API (contract)

```rust
pub fn is_elevated() -> bool;
/// ShellExecuteW "runas" on the current exe with the same args. Caller exits on Ok.
pub fn relaunch_as_admin() -> Result<(), String>;

pub struct SystemInfo { pub cpu_name: String, pub logical_cpus: u32, pub numa_nodes: u32 }
pub fn system_info() -> SystemInfo;

/// All memory slots from SMBIOS (GetSystemFirmwareTable 'RSMB', type 17, including EMPTY slots,
/// Size==0 -> populated=false). Parse DeviceLocator like "DIMM_B1", "ChannelA-DIMM0", "A1"
/// into channel letter + slot; BankLabel "NODE n" -> socket. Fallback: WMI Win32_PhysicalMemory.
pub fn read_dimms() -> Result<Vec<model::DimmInfo>, String>;

pub struct MemSampler { /* keeps PDH query open */ }
impl MemSampler {
    pub fn new() -> Self;               // PDH failure is non-fatal -> composition fields None
    pub fn sample(&mut self) -> model::MemTotals;
}

pub struct ProcessSampler { /* previous sample for rates */ }
impl ProcessSampler {
    pub fn new() -> Self;
    /// NtQuerySystemInformation(SystemProcessInformation): one call, no handles.
    /// key = (UniqueProcessId, CreateTime). Rates computed against the previous call.
    pub fn sample(&mut self) -> Vec<model::ProcessMem>;
    /// CPU % (of one core) used by this process itself since the previous sample.
    pub fn self_cpu_percent(&self) -> f32;
}
```

Also `examples/dump.rs`, which prints everything once in plain text (`cargo run -p collector --example dump`).

## `pmc` public API (contract)

```rust
pub struct PmcConfig { pub interval: Duration /* default 250 ms */, pub session_name: String /* "RustyAnalyzer-PMC" */ }
impl Default for PmcConfig { .. }

pub struct PmcSession { .. }           // Drop stops the trace and joins the thread
impl PmcSession {
    /// Errors map to model::PmcStatus: NeedsAdmin, SessionBusy(msg), PmuUnavailable(msg), Error(msg).
    pub fn start(cfg: PmcConfig) -> Result<(PmcSession, crossbeam_channel::Receiver<model::PmcSample>), model::PmcStatus>;
    pub fn stop(self);
}
```

Implementation notes (from the design review):

1. Enable `SeSystemProfilePrivilege` with `AdjustTokenPrivileges`. Return `NeedsAdmin` if the process is not elevated.
2. Stop a stale session with the same name (`ControlTraceW` STOP) left by a crash.
3. Start a **private system-logger session**: `EVENT_TRACE_SYSTEM_LOGGER_MODE | EVENT_TRACE_REAL_TIME_MODE`. Do **not** use "NT Kernel Logger".
4. `TraceSetInformation(TracePmcCounterListInfo, [29 LLCMisses, 28 LLCReference, 33 InstructionsRetiredFixed, 34 UnhaltedCoreCyclesFixed])`. Resolve IDs by name through `TraceQueryInformation(TraceProfileSourceListInfo)` rather than trusting the numbers. Failure → `SessionBusy`.
5. `TraceSetInformation(TracePmcEventListInfo, [Thread CSwitch (type 36), PerfInfo SampledProfile (type 46)])`. The profile events credit long-running threads every ~1 ms.
6. Enable the kernel groups for process, thread (with rundown), cswitch and profile, via `TraceSetInformation(TraceSystemTraceEnableFlagsInfo)` or the SystemTraceProvider GUID with `EnableTraceEx2`, whichever works on Win11.
7. Consume with `OpenTraceW` + `ProcessTrace` on a worker thread.
   - The PMC values are in the extended data item `EVENT_HEADER_EXT_TYPE_PMC_COUNTERS` (one u64 per configured counter, in order).
   - Get the CPU from `BufferContext.ProcessorIndex`.
   - Keep the last counter values per CPU. The delta is credited to the thread that *was running*: CSwitch → `OldThreadId`; SampledProfile → its `ThreadId`.
   - Handle 48-bit wrap and the first sample on each CPU.
8. tid → ProcKey map from Thread Start/End/DCStart (types 1, 2, 3) and Process Start/DCStart for create time. Unknown tid → pid via `OpenThread` + `GetProcessIdOfThread`, cached.
9. Every `interval`, flush a `PmcSample` (per-ProcKey deltas + total + events lost).
10. **Self-test** after start: busy-spin ~200 ms. If total instructions or LLC references are still 0, return `PmuUnavailable("hypervisor/VBS likely hides the PMU …")`.

Also `src/bin/pmc-probe.rs`: runs the session for N seconds and prints the top processes by est. MB/s, MPKI and IPC each second.

## `app`

- `main.rs`: parse `--mock` (forced when the `live` feature is off). eframe `NativeOptions` with `wgpu_options` forcing `Backends::DX12`. Window title "RustyAnalyzer".
- `mock.rs`: a thread that produces realistic `Snapshot`s at 2 Hz. It covers ~60 processes, a few memory hogs, the 1 × 32 GB DDR4-2400 RDIMM in `DIMM_B1` of 8 slots, and drifting bandwidth. A key toggles the PmcStatus states to exercise every failure UI.
- `aggregator.rs` (live only, written by the architect at integration).
- `ui/`: the UI style, described below.

### UI style: dark "instrument panel"

The look is dense, calm and technical, like btop, Intel PCM and a DAW meter bridge. Numbers use a monospace font, right-aligned, with units.

- Palette:
  - bg `#0B0E13`, panels `#131820`, lines `#232B36`
  - text `#C9D1D9`, dim `#6E7681`
  - accent cyan `#36C5D6` for memory and data
  - heat ramp cyan → amber `#F0A500` → red `#F85149` for bandwidth utilisation
  - green `#3FB950` for OK states
  - est. badge in dim italic
- **Top bar**:
  - App name and CPU name.
  - RAM gauge as a stacked bar: in use / modified / standby / free, with used/total text.
  - Est. DRAM bandwidth gauge against theoretical peak (sum of populated channels).
  - PMC status chip (Running / Needs admin [Restart as admin] / PMU unavailable / Busy).
  - Pause button and the app's own CPU %.
- **Left panel, "Memory board"** (~300 px), drawn with the painter:
  - Sockets → channels A–D → slots, built from the SMBIOS data. Empty slots are ghosted outlines.
  - Populated modules are filled with the heat colour of their est. bandwidth and labelled with slot, size and speed.
  - Hover tooltip shows the full module info.
  - Warning badge when only one channel is populated: "Single-channel: ~1/4 of possible bandwidth".
- **Central tabs**:
  1. **Processes** (`egui_extras::TableBuilder`, sortable): Name, PID, Working set, Private, Est. DRAM MB/s (inline bar), LLC miss %, MPKI, IPC, CPU %, and a 60 s bandwidth sparkline. A search box sits at the top. Headers have tooltips explaining each metric. Exact and est. columns are marked.
  2. **Data flow**: animated diagram DRAM sticks → memory controller → L3 → L2/L1 → cores.
     - Particle density uses a log scale of the bandwidth.
     - Each link is labelled with GB/s, misses/s, and stall estimate ≈ misses × ~90 ns.
     - Selecting a process in the table highlights its share.
     - A reduced-motion toggle is available.
  3. **Roofline**: `egui_plot` scatter of IPC (y) vs MPKI (x, log). One point per process, sized by working set and labelled for the top 10. Shows how memory-bound each app is.
  4. **History**: 5-minute plots of RAM used (stacked composition) and est. bandwidth (total + top 5 processes).
- **Bottom status bar**: sample interval, ETW events lost, "est. = LLC fill traffic (reads+RFO+L2 prefetch), excludes writebacks", and the render backend (should say Dx12).
- Repaint with `request_repaint_after(16ms)` only while the Data-flow tab is visible and animating. Otherwise repaint at the data rate.

## Phases

1. UI on mock data, collector, pmc + probe (in parallel).
2. Integration: aggregator, `live` feature on by default, elevation flow.
3. Later: STREAM-style calibration benchmark (measured ceiling + read→total factor), elevated helper process over a named pipe so the UI can stay unelevated, and recording/replay of snapshots.

---

# Phase 2: latency and saturation

Goal: show memory latency (L1/L2/L3/DRAM) and flag, per app and system-wide, whether DRAM bandwidth, DRAM latency or L3 latency is the likely limit. Model types are in `crates/model` (`LatencySample`, `BandwidthCeiling`, `CalibrationState`, `BottleneckInfo`, `Saturation`).

## `latency` crate (no admin needed)

```rust
pub struct ProbeConfig {
    pub dram_interval: Duration,    // 2 s
    pub cache_interval: Duration,   // 30 s (cache latency is fixed in cycles)
    pub dram_buffer_bytes: usize,   // 256 MiB
}
impl Default for ProbeConfig { .. }

pub struct LatencyProbe { .. }      // Drop stops + joins
impl LatencyProbe {
    pub fn start(cfg: ProbeConfig) -> (LatencyProbe, crossbeam_channel::Receiver<model::LatencySample>);
    /// Pause/resume probing (paused while calibration runs, which does its own chase).
    pub fn set_paused(&self, paused: bool);
}

/// Blocking ~3-5 s. Saturates DRAM. Caller runs it on its own thread.
/// `progress` receives 0..1. Returns read/copy ceilings and the latency-vs-load curve.
pub fn run_calibration(progress: &dyn Fn(f32)) -> Result<model::BandwidthCeiling, String>;

pub mod classify;  // pure logic, unit-tested
```

There is also a `latency-probe` CLI bin. It prints the L1/L2/L3/DRAM latency once, then DRAM loaded latency every 2 s. `--calibrate` runs the ceiling sweep.

### Probe method

- Pointer chase over a single random cycle built with Sattolo's algorithm.
- One node per 128 B (one line of each adjacent-line pair), so the Broadwell adjacent-line prefetcher gives no help.
- Buffers: L1 16 KiB, L2 128 KiB, L3 6 MiB, DRAM 256 MiB. Allocate once, touch every page, and keep them. Try `VirtualLock`; failure is not fatal.
- 4 KiB pages. The DRAM figure includes the TLB walk; label it "load-to-use".
- Timing: rdtsc, calibrated once against QPC → `tsc_ghz`. Report the median of ~8 sub-runs and p10 as best.
- Warm up by spinning ~1 ms before measuring (C-states, frequency ramp).
- DRAM burst: about 2–3 ms total, every 2 s.
- Pin with `SetThreadAffinityMask` to a core on the NUMA node that owns the memory. With one node, use the last physical core. Prefer a core whose HT sibling is idle.
- ABOVE_NORMAL priority during bursts only. Turn off EcoQoS (`SetThreadInformation(ThreadPowerThrottling)`).
- **Idle baseline** = minimum over warmed runs. Broadwell-EP's uncore frequency scaling can make "idle" slower than lightly loaded, so track the running minimum.
- Report `duty_cycle` (time spent measuring / wall time).

### Calibration

- Read kernel (sum over 64-bit words with 4 independent accumulators) and copy kernel over a 1 GiB buffer.
- Thread sweep 1, 2, 4, 8 and N physical cores; keep the max.
- During each read-sweep step, run the pointer chase concurrently on another core and record `CurvePoint { threads, bytes_per_sec, dram_ns }`.
- `copy_bps` counts read and write bytes.
- `read_pmc_ratio`: None (the aggregator may fill it in later).
- Expect about 15–16 GB/s read on this single-channel DDR4-2400.

### `latency::classify` (pure, unit-tested)

```rust
pub struct ClassifyInput<'a> {
    pub rows: &'a mut [model::ProcessRow],        // pmc per-second counts already filled
    pub latency: &'a model::LatencySample,
    pub total_bps: f64,                            // est. total DRAM bytes/s
    pub ceiling_bps: f64,                          // measured read ceiling or theoretical peak
    pub ceiling_measured: bool,
    pub events_lost: u64,
    pub logical_cpus: u32,
}
pub struct Classifier { /* EMA + hysteresis state keyed by ProcKey; congestion history */ }
impl Classifier {
    pub fn new() -> Self;
    /// Fills row.bottleneck for every row and returns system Saturation.
    pub fn update(&mut self, input: ClassifyInput) -> model::Saturation;
}
```

Rules (from the design review, revised after live-data review):

- **Per-process GHz** = cycles/s ÷ (cpu_percent/100), clamped to 1.2–3.3 GHz.
- **DRAM ns used** (`dram_ns_used`): if the saturation level is `Congested`, the loaded median `dram_ns`; else if a calibration curve and idle baseline exist, `expected_dram_ns(curve, idle, total_bps)`; else `dram_idle_ns`, else `dram_best_ns`, else `dram_ns`. Power-state jitter in the loaded median is not contention. Saturation/level is computed first in the same update.
- **dram_exposure** = misses/s × dram_ns_used × GHz ÷ cycles/s (estimate; counts prefetches). **l3_exposure** = (refs − misses)/s × l3_ns, the same way; an upper bound. Both smoothed with an EMA (α = 0.4) per ProcKey.
- **dram_stall_bound** = min(dram_exp, max(0, 1 − IPC/4.0)).
- **Hysteresis:** a new kind replaces the shown one immediately when it is clear-cut (its deciding value is not within 15% of the threshold that decided it) AND the shown kind's own rule no longer holds (e.g. shown DRAM streaming but d < 1.2). Every other flip, i.e. a near-threshold candidate or a shown rule that still holds, needs the same new kind to win 3 consecutive updates. InsufficientData is always immediate. While held, the reason carries `[candidate: <kind> n/3]` and the UI fades the chip and names the candidate in the tooltip.
- **Confidence:** High: cycles ≥ 500 M/s and no lost events; Medium: cycles ≥ 150 M/s; otherwise Low. Mixed is capped at Medium; verdicts from rules 4–6 are capped at Medium when d (or l3 for L3Latency) is within 15% of the threshold that decided it.
- **reason:** includes exposure, ns used and its source ("113 ns idle baseline", "125 ns expected from curve at 1.7 GB/s"), IPC and stall bound.

Decision table (d = smoothed DRAM exposure, l3 = smoothed L3 exposure; first match wins):

| # | Condition | Verdict |
|---|-----------|---------|
| 0 | pid 0 (Idle) | no verdict (`None`) |
| 0 | pid 4 or name System / Registry / Memory Compression / Secure System | InsufficientData, Low ("kernel aggregate (ISR/DPC/memory-manager threads)") |
| 1 | cycles < 50 M/s, or events_lost > 0 | InsufficientData (Low) |
| 2 | (util > 0.6 AND share ≥ 25%) OR process bps > 0.3 × ceiling | DramBandwidth |
| 3 | IPC ≥ 1.5 | Compute (memory not limiting) |
| 4 | d ≥ 1.2 | DramStreaming |
| 5 | d ≥ 0.4 AND IPC < 0.7 | DramLatency |
| 6 | d < 0.25 AND l3 ≥ 0.3 AND IPC < 1.0 | L3Latency |
| 7 | d < 0.25 AND l3 < 0.3 | Compute (core-bound: low memory exposure) |
| 8 | otherwise | Mixed ("mixed / moderate memory"); Compute is never a fallback |

- **Saturation:**
  - `bw_utilisation` = total ÷ ceiling.
  - `latency_ratio` = max(1, dram_ns ÷ dram_idle_ns).
  - `congested` = ratio ≥ 1.25 for 3 consecutive updates AND util > 0.5.

## UI additions (app)

- `UiCommand::RunCalibration` comes from a "Measure ceiling" button. A modal first warns: "saturates RAM for ~5 s; other apps will stutter".
- **Top bar:** self CPU is the average of the last ~10 s of samples (tooltip shows the last sample). "DRAM 97 ns est. (idle 92) · L3 18 ns". L1/L2 and cycles go in the tooltip. Add a congestion chip (OK / Loaded / Congested) and show the bandwidth gauge against the measured ceiling when calibrated.
- **Processes tab:** "Bottleneck" column with a coloured chip "Likely: DRAM latency" plus a confidence dot. The tooltip shows the reason, exposures and rule. Add a "DRAM exposure est." numeric column.
- **New "Latency" tab:**
  1. Latency ladder: bars for L1, L2, L3 and DRAM (log scale) in ns and cycles, with idle vs loaded DRAM marked.
  2. Loaded DRAM latency over time (5 min) with the idle baseline line.
  3. Bandwidth-vs-latency scatter: one point per probe sample (x = est. total GB/s, y = DRAM ns), drawn over the calibration curve when available. Show the calibration status and button here as well.
  4. Probe info: CPU, NUMA node, page size, duty cycle, and "includes TLB walk".
- **Data flow tab:** use the measured L3 and DRAM latency in the link labels instead of the hard-coded ~90 ns.

## UI ergonomics (app)

- **Process table columns:** order is Name, Bottleneck, DRAM MB/s, 60 s sparkline, CPU %, Working set, Private, DRAM exp., MPKI, IPC, LLC miss %, PID. When the table is narrower than the sum of column minimum widths, columns auto-hide from the right end of a fixed hide order (PID, LLC miss %, IPC, MPKI, DRAM exp., Private); Name is never hidden. A header context menu / "Columns" menu toggles columns by hand.
- **Grouping:** processes with the same image name collapse into one expandable row (CPU, memory and bandwidth are summed, MPKI/IPC are ratios of summed counts, the verdict is the highest-bandwidth member's). PID 0/4, Registry, Memory Compression and Secure System form a dimmed "System & kernel" group even when alone; Idle CPU is excluded from group sums. While the pointer is over the table the row order is frozen so rows do not jump.
- **Detail pane:** selecting a process row opens a resizable right panel (default 340 px, shown on every tab, declared before the central panel). It shows name, PID, selectable exe path, CPU, working set / private, DRAM rate and share of system traffic, a painter-drawn 5 minute DRAM MB/s line from `History::per_proc`, and the verdict chip with `verdict::details`. When the process leaves the snapshot the last values stay with a "process exited" note. The x button or Esc closes it.
- **Shortcuts** (all via `consume_key`, so one key is handled once): Ctrl+F focus search (and switch to Processes), 1-5 switch tabs, Space pause/resume, B toggle the board, Esc clears search text, else unfocuses search, else clears the selection (left to open popups when one is showing), Ctrl +/-/0 zoom (egui built-in), F9/F10 debug mock controls. Digits, Space and B are ignored while a text field has focus.
- **Persistence:** eframe `persistence` feature; window geometry via `persist_window`, plus string keys `tab`, `show_board`, `zoom`, `processes` (`processes::State::to_prefs` / `from_prefs`: sort, direction, column mask, grouping). Written in `App::save` (periodic and on exit); `RA_TAB` overrides the saved tab.
- **Hover cap:** egui-winit repaints on every mouse move (about 14% of a core while hovering). `raw_input_hook` flags frames whose events are only `PointerMoved`/`MouseMoved`, with no pending snapshot and no pointer button held; at the end of such a frame `ui` sleeps out the rest of a 33 ms slot, which coalesces further pointer events into the next frame (about 30 fps). Frames with clicks, keys, scroll, a new snapshot or an active drag/resize are never delayed. No `request_repaint` timers are involved; the debug log (`RUST_LOG=app=debug`) also reports passes per frames to spot multi-pass frames.

## Game mode data flow (live aggregator)

```
frames ETW session ─batches─> select loop ─> FrameTracker ┐
pmc (set_target, 1 Hz TargetThreads) ──────────────────────┤
collector: GpuSampler / PressureSampler / top_level_windows│  once per 1 s tick,
           ProcessSampler::pressure_for ───────────────────┼─> aggregator/game.rs ─> analysis::Analyzer ─> Snapshot.game
latency probe + calibration (curve, ceiling, dram ns) ─────┘                                  └─> analysis::Recorder (while recording)
```

- `aggregator/game.rs` owns the game state; `aggregator.rs` only forwards frame batches, commands and the 1 Hz context. Pure helpers (candidate filtering/sorting, target resolution, count normalisation, presenter clock) are unit-tested there.
- **Frames:** `frames::FrameSession` starts with the aggregator (own ETW session, separate from the PMC logger). On `Err` the plain message goes to `GameSnapshot.frames_error` ("Frame capture needs administrator rights"); the receiver closing later sets "Frame capture stopped unexpectedly". Present batches are drained in the aggregator `select!` loop into a `FrameTracker`, which is pruned every tick. The session is stopped on drop and before `RestartAsAdmin` exits.
- **Candidates (1 Hz):** `top_level_windows()` deduped by pid, exe names from the process rows, fps from `tracker.presenting(now, 2 s)`. Our own pid and shell/system exes are excluded; presenting pids without a window are added. Foreground first, then fps descending.
- **Target:** `UiCommand::SetTarget` stores a `TargetSel`. Auto = foreground candidate that presents frames, else the previously resolved exe if still running. `Exe(name)` = case-insensitive match, highest fps wins, else newest process. The pid change calls `pmc.set_target`; `analyzer.reset()` only when the exe changed (a Roblox relaunch keeps smoothing and the recording). While recording, Auto is pinned to the exe resolved at start.
- **Per tick (target present):** `tracker.stats(pid, now, 5 s)`; `take_target_threads()` (previous list kept when none is new) with counts divided by `TargetThreads::interval` so `analysis` sees per-second values, presenter flagged from `FrameStats::presenter_tid`; GPU stats; pressure (system PDH + per-target hard faults/read bytes from `SYSTEM_PROCESS_INFORMATION`, presenter GHz from cycles / run time); total CPU busy from PMC; DRAM latency from the classifier (`expected_dram_ns`) else idle latency; other processes (CPU share, est. DRAM bytes/s, GPU util) for stutter-cause and "background thieves".
- **Clock:** `FrameTracker::with_base(freq, base_qpc)` and `TickInput::now_secs = (now_qpc - base_qpc) / freq` share one origin, so stutter `at_secs` and recorder ticks are comparable; `Recorder` makes them session-relative.
- **Recording:** `StartRecording` needs a resolved target; it pauses the latency probe and `RunCalibration` is refused (and recording is refused while a calibration runs). Every tick the analysis is pushed to the `Recorder`; nothing is pushed while the target is missing, and recording only stops by itself when the app closes or restarts as admin, which saves it (`UiCommand::Shutdown`; the UI waits up to 5 s in `on_exit`). The global hotkey sends `ToggleRecording`: the aggregator decides and plays the matching start/stop/error sound. `StopRecording` finishes the report, saves it with `analysis::store::save`, publishes it as `last_report` and resumes the probe. On startup `last_report` is the newest saved session.
- **Anti-cheat:** only system-wide ETW, PDH and `NtQuerySystemInformation`; no handle to the game process is opened.
