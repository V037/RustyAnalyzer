//! `frames-probe [--manifest]`: print per-pid fps every second for 10 s (needs an elevated shell).
//! `--manifest` dumps the TDH manifest events of the three providers to verify event IDs.
//! Exit codes: 0 ok, 2 session could not start.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use frames::{FrameConfig, FrameSession, FrameTracker, now_qpc, qpc_frequency};
use windows::Win32::System::Diagnostics::ToolHelp::*;

/// pid -> exe name from a toolhelp snapshot (no process handles).
fn names() -> HashMap<u32, String> {
    let mut m = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return m;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e
                    .szExeFile
                    .iter()
                    .take_while(|&&c| c != 0)
                    .copied()
                    .collect::<Vec<_>>();
                m.insert(e.th32ProcessID, String::from_utf16_lossy(&n));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
    }
    m
}

fn main() {
    if std::env::args().any(|a| a == "--manifest") {
        for (n, g) in [
            ("DXGI", frames::GUID_DXGI),
            ("D3D9", frames::GUID_D3D9),
            ("DxgKrnl", frames::GUID_DXGKRNL),
        ] {
            println!("== {n}");
            match frames::tdh::describe_provider(&g) {
                Ok(v) => v.iter().for_each(|l| println!("{l}")),
                Err(e) => println!("error {e}"),
            }
        }
        return;
    }
    let (sess, rx) = match FrameSession::start(FrameConfig::default()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("cannot start frame session: {e}");
            std::process::exit(2);
        }
    };
    let mut tracker = FrameTracker::new(qpc_frequency());
    let t0 = Instant::now();
    let mut next = Duration::from_secs(1);
    let mut total = 0usize;
    while t0.elapsed() < Duration::from_secs(10) {
        if let Ok(b) = rx.recv_timeout(Duration::from_millis(50)) {
            total += b.len();
            b.iter().for_each(|e| tracker.push(e));
        }
        while let Ok(b) = rx.try_recv() {
            total += b.len();
            b.iter().for_each(|e| tracker.push(e));
        }
        if t0.elapsed() >= next {
            next += Duration::from_secs(1);
            let names = names();
            let now = now_qpc();
            println!(
                "-- t={:>2}s events={total} lost={}",
                t0.elapsed().as_secs(),
                sess.events_lost()
            );
            for (pid, fps) in tracker.presenting(now, 2.0) {
                let s = tracker.stats(pid, now, 2.0);
                println!(
                    "  pid {pid:>6} {:<24} {fps:>6.1} fps  p99 {:>5.1} ms  mode {:?}  sync {:?}  tid {:?}",
                    names.get(&pid).map_or("?", |s| s.as_str()),
                    s.as_ref().map_or(0.0, |s| s.frame_ms_p99),
                    s.as_ref().map(|s| s.present_mode),
                    s.as_ref().and_then(|s| s.sync_interval),
                    s.as_ref().and_then(|s| s.presenter_tid),
                );
            }
            tracker.prune(now);
        }
    }
    sess.stop();
}
