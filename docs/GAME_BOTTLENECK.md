# Game bottleneck mode — final design (v1)

Reviewed by two Opus agents (technical feasibility + UX). This supersedes the process-table UI.

## Goal
A gamer who is not an engineer picks a game, plays, and is told in plain words what limits it —
graphics card, CPU main thread, CPU waiting on **RAM speed**, **RAM space**, graphics memory, stutters,
or nothing (capped) — plus what would actually help. Never say "RAM" alone: always "RAM speed" or "RAM space".

## Primary flow: Pick → Record → Report
1. **Pick** (home page). Default "Auto: the game in front of me". The list shows only apps presenting
   frames (FPS shown) plus windowed apps without FPS greyed. Follow the target by **exe name**, not pid
   (Roblox starts a new process per server join). Remember the last target.
2. **Record.** Button or global hotkey **Ctrl+Shift+F9** (start/stop) with a Windows sound/toast feedback
   because the user is fullscreen. While recording: calibration is refused and the latency probe is
   throttled to its slowest interval (it pins a core and would disturb the game).
3. **Report** (primary output) — session shares, not instantaneous values.
4. **Live** page: a status light, secondary. Optional **compact overlay**: always-on-top borderless
   small egui viewport (REC time, FPS, "Limit: GPU (probably)", stutter count, sparkline). Works over
   borderless/windowed games, not over exclusive fullscreen (say so).

## Verdicts (model::GameVerdict)
| Verdict | Plain text | Colour | What would help |
|---|---|---|---|
| Capped | "Running at its frame limit — your PC has X% to spare" | green | Raise FPS cap / quality |
| Gpu | "Your graphics card is the limit" | purple | Lower resolution/render scale/shadows. RAM upgrades won't help |
| CpuMainThread | "The game's main CPU thread is the limit" | orange | Lower view distance/object-heavy settings; faster-per-core CPU. GPU upgrade won't help |
| CpuWaitingRam | "The CPU is waiting on RAM speed" | cyan | Fill empty RAM channels (slot advice); close bandwidth-heavy apps |
| CpuAllCores | "All CPU cores are busy" | orange | Close background apps; more cores |
| RamSpace | "Running out of RAM space — Windows is swapping to disk" | amber | Close apps; add capacity |
| Vram | "Running out of graphics memory" | amber | Lower texture quality |
| Stutters | "Smooth mostly, with stutters from loading/background" | yellow | SSD; close the named app |
| NotSure | "Not sure yet" | grey | Record longer in a busy scene |
Thermal/power throttling is a warning badge, not a verdict.

### Decision rules (per 1 s tick, over a 5 s window) — `analysis` crate
Inputs: FrameStats, GpuStats (util = target's busiest engine), main thread = presenter thread if known
else busiest thread of the target, its busy (run time / wall) and PMC counts, Pressure, logical_cpus,
total CPU busy, refresh/cap guess, calibration curve.
1. No frames for the target in the window → NotSure ("not drawing frames").
2. RamSpace if target_hard_faults_per_sec > 200 sustained or pages_input/s > 500 with available < 5% of RAM.
3. Vram if adapter dedicated ≥ 90% of total AND target shared usage growing (> 64 MB over window).
4. Gpu if gpu.util ≥ 0.90.
5. Capped if gpu.util < 0.85 AND every role thread < 0.85 AND the MEDIAN frame time is within 3% of a common
   cap (or cap/n) AND ≥ 60% of frames lie within ±12% of that interval (robust to stutters and engine jitter;
   sync_interval alone never means capped). Headroom = 1 − max(gpu, main). Checked before the CPU-chain rules.
6. CpuAllCores if total CPU busy ≥ 0.90 of logical CPUs.
7. CPU main thread: gpu.util < 0.80 AND main_thread_busy ≥ 0.85 →
   CpuWaitingRam only if PMC confidence High, events_lost = 0, ram_share ≥ 0.35 and IPC < 0.8;
   else CpuMainThread, with secondary "RAM speed is a contributing factor (~N%)" when ram_share ≥ 0.15.
8. Stutters if p99 > 2.5 × median and ≥ 3 stutters in window, and none of the above.
9. Otherwise NotSure.
ram_share = `latency::classify` dram_stall_bound for the main thread's counts (upper bound; always
phrased "up to"). Spin-waits look like busy compute — the GPU rule always wins over CPU rules.
Smoothing: live verdict = majority of last 10 ticks, 3 s minimum hold. Confidence: share of ticks agreeing
≥ 75% → High ("Clearly"), 50–75% → Medium ("Probably"), else Low ("Not sure").

### Session report
Per-second TimelinePoint; verdict_shares over the session; main verdict = largest share excluding NotSure
(if NotSure > 60% → NotSure). Gate for CpuWaitingRam as the *session* verdict: CPU-limited ≥ 40% of the
session and the tick rule above. Worst 10 stutters with causes (disk read burst / hard-fault burst /
another app's CPU spike in the same second / unknown). Background thieves: top 3 other processes by CPU,
est. RAM bandwidth, GPU during the session. Saved as text (key=value + CSV timeline) under
`%LOCALAPPDATA%\RustyAnalyzer\sessions\<exe>-<unix>.txt`; History page lists them and compares two.

### "What would help" with numbers — only when defensible
FPS range for filling channels only when session verdict is CpuWaitingRam/CpuMainThread with ram_share,
calibration curve present, events_lost = 0:
S_hi = ram_share × main-thread time per frame, S_lo = 0.5 × S_hi; ns_new = expected latency on the curve at
current bandwidth / (populated channels after / before); ΔT = S × (1 − ns_new/ns_now); fps = 1000/(frame_ms − ΔT),
clamped by GPU time and the cap. Refuse when GPU-limited/capped ("won't raise FPS"). Never suggest faster
RAM when the CPU's max supported speed equals the installed speed (DDR4-2400 on E5-2680 v4).

### Channel advisor (My system page)
From SMBIOS: "You use 1 of 4 memory channels. Add 3 sticks matching yours (32 GB DDR4-2400 ECC RDIMM,
part ___) in A1, C1, D1. Your measured RAM speed: 15 GB/s of ~77 GB/s possible."

## Data sources
- **Frames (new crate `frames`)**: its own real-time ETW session "RustyAnalyzer-Frames" (not the PMC system
  logger — DxgKrnl bursts must not poison PMC events_lost). Providers: Microsoft-Windows-DXGI
  {CA11C036-0102-4A2D-A6AD-F03CFED5D3C9} Present start/stop (42/43), Microsoft-Windows-D3D9
  {783ACA0A-790E-4D7F-8451-AA850511C6B9} (1/2), Microsoft-Windows-DxgKrnl
  {802EC45A-1E99-4B83-9920-87C98277BA9D} present/flip events for Vulkan/GL coverage + present mode.
  Verify event IDs with TDH at startup. Raw QPC timestamps. Pure `present.rs` state machine, unit-tested.
- **GPU**: PDH `\GPU Engine(*)\Utilization Percentage` (parse pid_<P> from instance names), `\GPU Process
  Memory(*)\Dedicated Usage|Shared Usage`, `\GPU Adapter Memory(*)\Dedicated Usage`; adapter total via DXGI
  adapter desc. Detect HAGS (HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers HwSchMode=2) → warning.
- **Threads**: pmc `Attributor` per-thread aggregation for the target pid only (`set_target`), run time from
  CSwitch timestamps, thread names from Thread rundown/SetName.
- **Pressure**: SYSTEM_PROCESS_INFORMATION HardFaultCount / ReadTransferCount; PDH Memory\Pages Input/sec,
  Available Bytes, Committed Bytes, Commit Limit; Processor Information(_Total)\% Processor Performance.
- **Candidates**: EnumWindows + GetWindowThreadProcessId (no handles), exe name from the process sampler.

## Anti-cheat rules (hard)
Only system-wide ETW, PDH, NtQuerySystemInformation. Never OpenProcess with VM_READ/VM_OPERATION/DUP_HANDLE,
never ReadProcessMemory, hooks, injection, SetWindowsHookEx, SeDebugPrivilege. Prefer data from
SYSTEM_PROCESS_INFORMATION over PROCESS_QUERY_LIMITED handles to the target. Handle an ETW session being
killed gracefully.

## UI structure
Pages: **Game** (pick + live + record), **Report**, **My system** (memory board, bandwidth/latency, channel
advisor, "Test my RAM" = calibration), **History** (saved sessions, compare), **Advanced** (old Latency,
Data flow, History charts, raw per-thread PMC with the 7 technical kinds). Deleted: Processes tab, process
detail pane, Roofline, top-bar clutter (congestion chip, self CPU move to status bar).
Live screen: big verdict card + "Limit meter" = two independent bars "Graphics card busy" and
"Game's main thread busy" (split into thinking / waiting for RAM) — never a stacked CPU+GPU bar (they run in
parallel). Smoothness in words: "1 in 100 frames took longer than 32 ms".

## Work packages
- WP-A `crates/frames` (new): ETW frames session + present state machine.
- WP-B `crates/pmc` + `crates/collector`: per-thread target attribution, GPU/pressure/window samplers.
- WP-C `crates/analysis` (new, pure): verdict engine, smoothing, session report builder, advice, advisor,
  report save/load.
- WP-D `crates/app/src/ui/*` + `mock.rs`: new pages, overlay, hotkey, mock game scenarios.
- WP-E (after A–D) `crates/app/src/aggregator.rs` integration.
