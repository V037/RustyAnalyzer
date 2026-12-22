<img src="docs/readme/header.svg" alt="RustyAnalyzer: finds what is limiting your game" width="100%">

**RustyAnalyzer tells you, in plain words, why your game isn't running faster.** It watches the graphics card, the CPU and the memory while you play, names the one thing holding the game back, and suggests what would actually help. It runs on Windows and is written in Rust.

> **Status: early (0.1.0).** It has only been tried with a couple of games on one PC, so treat its verdicts as a hint. There are no prebuilt downloads yet: see [Build and run](#build-and-run).

<img src="docs/readme/verdicts.gif" alt="The Game page going through several verdicts: RAM speed, RAM space, stutters, engine, frame limit, graphics card and main CPU thread" width="100%">

<sub>All screenshots and animations use demo data and made-up example sessions, not measurements of real games.</sub>

## How to use it

1. **Pick** a game, or leave it on Auto to follow the game in front of you.
2. **Record** while you play. Press the button, or **Ctrl+Shift+F9** from inside the game.
3. **Read the report**: what limited the game, for how much of the session, and what to do about it.

## Features

### Find the bottleneck

- **Live verdict** with a confidence level: Clearly, Probably or Not sure.
- **Limit meter** showing how busy the graphics card and the game's main thread are, side by side.
- **Thinking or waiting**: splits the main thread's time into real work and waiting for RAM.
- **Where each frame's time goes**: the game thread, helpers, render thread and graphics card on one timeline.
- **Graphics card headroom**: roughly how many FPS the card could draw if nothing else held it back.
- **Advice** for each verdict, with an expected FPS range only when the data supports one.
- **Warnings** when the CPU may be throttling or when a measurement is less reliable.

<img src="docs/readme/decision.svg" alt="The ten checks behind a verdict, in order: RAM space, graphics memory, graphics card, frame limit, RAM speed, main CPU thread, all CPU cores, CPU chain, engine, stutters" width="100%">

If none of the checks match, the verdict is an honest "Not sure yet". The live verdict is smoothed over the last 10 seconds so that it doesn't flicker.

### Record and report

- **Global hotkey** with sounds: one for start, one for stop, and an error sound if there is nothing to record.
- **Session report**: main verdict, share of each verdict, averages, FPS timeline and advice.
- **Worst stutters**, each with its likely cause: disk reads, paging, another app, a memory traffic spike, or the game itself.
- **Background apps** that were using the CPU, RAM or graphics card while you played.
- **Saved automatically**, even if you close the app while recording.
- **Copy the summary** as text to share it.

<img src="docs/readme/report.png" alt="Session report with the main verdict, averages, a coloured timeline and the worst stutters" width="100%">

<img src="docs/readme/stutter.svg" alt="Graph of frame times: three frames rise above the 2.5x line and are marked as stutters" width="100%">

### Watch while you play

<img src="docs/readme/overlay.png" alt="Compact overlay with recording time, FPS, the current limit and the stutter count" width="320" align="right">

- **Compact overlay**, always on top: recording time, FPS, current limit, frame graph and stutter count.
- It works over windowed and borderless games, but not over exclusive fullscreen.
- **Frame times**, average FPS and the slowest 1%, for DirectX, Vulkan and OpenGL games.
- **Follows the game by name**, so it keeps going when the game restarts.

<br clear="right">

### Compare sessions

- **History** keeps every recording. Select two to see what changed, for example before and after an upgrade.

<img src="docs/readme/history.png" alt="Two recordings side by side with a list of what changed" width="100%">

### Know your memory

- **Memory board**: which slots and channels are filled, with the type, speed and size of each module.
- **Channel advice**: which slots to fill, and with what, if you are leaving memory channels unused.
- **RAM speed test**: measures in about 5 seconds how fast your memory really is.
- **RAM space**: in use, modified, standby and free.

<img src="docs/readme/system.png" alt="My system page with the memory board, RAM gauges, channel advice and RAM speed test" width="100%">

### Dig deeper

- **Data flow**: an animated view of data moving from the RAM sticks to the CPU cores.
- **Latency**: L1, L2, L3 and RAM delay, and how it grows as the memory gets busier.
- **Threads**: the game's busiest threads with their role, load and cache misses.
- **History charts**: five minutes of RAM use and bandwidth, including the top 5 apps.

<img src="docs/readme/dataflow.gif" alt="Animated diagram of data moving from RAM through the memory controller and caches to the CPU cores" width="100%">

<img src="docs/readme/latency.png" alt="Latency page with a latency ladder, latency over time and a bandwidth versus latency curve" width="100%">

<details>
<summary>Threads page</summary>
<br>
<img src="docs/readme/threads.png" alt="Table of the game's busiest threads" width="100%">
</details>

### Good manners

- **Light**: the status bar always shows the app's own CPU use.
- **Local**: recordings are plain text files in `%LOCALAPPDATA%\RustyAnalyzer\sessions`. Nothing is uploaded.
- **Demo mode**: try every page with made-up data, no game and no admin rights.
- **Keyboard shortcuts**: `1`-`5` pages, `Space` pause, `Esc` back, `Ctrl` `+`/`-` zoom.

## How it works

```mermaid
flowchart LR
    F["Frame events"] --> A
    G["Graphics card load"] --> A
    C["CPU hardware counters"] --> A
    M["Paging and memory use"] --> A
    L["RAM latency probe"] --> A
    A{{"Analysis, once per second"}} --> V["Live verdict"]
    A --> O["Overlay"]
    A --> R["Session report"]
    R --> H["History"]
```

- **It does not touch the game.** RustyAnalyzer uses system-wide Windows tracing and performance counters. It does not inject code, install hooks or a driver, or read the game's memory. It normally opens no other process at all; if Windows' process list lacks a detail it needs, it may briefly open a process, possibly the game, with limited query-only access. No anti-cheat vendor has reviewed it, so use it at your own risk.
- **Some numbers are estimates.** Windows has no direct reading of RAM traffic per app, so it is estimated from CPU cache misses. The share of time spent waiting on RAM is approximate too.

## Requirements

- Windows with a DirectX 12 graphics card. Developed and tested on Windows 11.
- **Administrator rights** for frame capture and CPU counters, which the verdicts depend on. Without them you still get the memory and system information, and the app can restart itself as admin.
- Access to the CPU's hardware counters. A hypervisor or another profiling tool can block them; the app says so when that happens.

## Build and run

Install [Rust](https://rustup.rs) (a recent stable version; developed with 1.100) and the Visual Studio C++ build tools, then:

```powershell
git clone https://github.com/V037/RustyAnalyzer.git
cd RustyAnalyzer
cargo run --release -p app
```

To look around with demo data:

```powershell
cargo run --release -p app -- --mock
```

Run the tests with `cargo test --workspace`.

## Code layout

| Crate | Purpose |
|---|---|
| `app` | User interface, live data source and demo data |
| `analysis` | Verdicts, reports and advice |
| `frames` | Frame capture |
| `pmc` | CPU hardware counters |
| `collector` | Memory, process, GPU and system information |
| `latency` | Memory latency probe and RAM speed test |
| `model` | Shared data types |

The design is described in [docs/GAME_BOTTLENECK.md](docs/GAME_BOTTLENECK.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## License

[MIT](LICENSE)

<!-- The animated tiles are generated: edit tools/build_readme_art.py, then run `python tools/build_readme_art.py` -->
