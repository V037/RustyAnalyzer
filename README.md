# RustyAnalyzer

A Windows app that tells you, in plain words, what is limiting your game: the graphics card, the CPU, RAM speed, RAM space, graphics memory, or nothing at all because you are hitting a frame cap. It also suggests what would actually help.

> **Status: early (0.1.0).** It has only been tried with a couple of games on one PC, so treat its verdicts as a hint. There are no prebuilt downloads yet.

## How it works

1. **Pick** a game, or leave it on Auto to follow the game in front of you.
2. **Record** while you play. Press the button, or **Ctrl+Shift+F9** from inside the game. One sound confirms the start and another the stop; an error sound means recording could not start.
3. **Read the report**: what limited the game and for how much of the session, the worst stutters with their likely causes, which background apps got in the way, and what would help.

Possible verdicts:

| Verdict | Meaning |
|---|---|
| Frame limit | The game is hitting an FPS cap or V-Sync, with headroom to spare |
| Graphics card | The GPU is the limit |
| Main CPU thread | One thread of the game is the limit |
| CPU chain | No single core is full, but the game's threads wait on each other |
| Waiting on RAM speed | The main thread spends much of its time waiting for memory |
| All CPU cores | Nearly every core is busy |
| RAM space | Windows is swapping to disk |
| Graphics memory | The game is running out of VRAM |
| Stutters | Mostly smooth, with spikes from loading or background work |
| Engine | The game is waiting on itself |
| Not sure | Not enough evidence; record longer in a busy scene |

## Pages

- **Game**: pick a game, watch it live and record.
- **Report**: the result of a recording.
- **My system**: memory slots and channels, RAM latency, and a RAM speed test.
- **History**: saved recordings, with a side-by-side comparison of two.
- **Advanced**: latency, data flow and per-thread hardware counters.

There is also a small always-on-top overlay. It works over windowed and borderless games, but not over exclusive fullscreen.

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

To look around with made-up data and no admin rights:

```powershell
cargo run --release -p app -- --mock
```

Run the tests with `cargo test --workspace`.

## Good to know

- **Some numbers are estimates.** Windows has no direct reading of RAM traffic per app, so it is estimated from CPU cache misses. The share of time spent waiting on RAM is approximate too.
- **How it reads games.** It uses system-wide Windows tracing and performance counters. It does not inject code, install hooks or a driver, or read the game's memory. It may open limited, query-only handles to running processes, including the game, to look up names and start times. No anti-cheat vendor has reviewed it, so use it at your own risk.
- **Your data stays local.** Recordings are plain text files in `%LOCALAPPDATA%\RustyAnalyzer\sessions`.

## Code layout

| Crate | Purpose |
|---|---|
| `app` | User interface, live data source and mock data |
| `analysis` | Verdicts, reports and advice |
| `frames` | Frame capture |
| `pmc` | CPU hardware counters |
| `collector` | Memory, process, GPU and system information |
| `latency` | Memory latency probe and RAM speed test |
| `model` | Shared data types |

The design is described in [docs/GAME_BOTTLENECK.md](docs/GAME_BOTTLENECK.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). The architecture document still mentions some pages that have since been removed.

## License

[MIT](LICENSE)
