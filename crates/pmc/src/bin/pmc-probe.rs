//! `pmc-probe [seconds]`: run a PMC session and print the top processes each second.
//! Needs an elevated shell. Exit codes: 0 ok, 2 needs admin, 3 other session failure.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use model::{PmcCounts, PmcStatus, ProcKey};
use pmc::{PmcConfig, PmcSession};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::core::PWSTR;

fn proc_name(pid: u32, cache: &mut HashMap<u32, String>) -> String {
    cache
        .entry(pid)
        .or_insert_with(|| match pid {
            0 => "Idle".into(),
            4 => "System".into(),
            _ => unsafe {
                let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                    return format!("pid {pid}");
                };
                let mut buf = [0u16; 520];
                let mut len = buf.len() as u32;
                let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
                let _ = CloseHandle(h);
                match r {
                    Ok(()) => {
                        let p = String::from_utf16_lossy(&buf[..len as usize]);
                        p.rsplit(['\\', '/']).next().unwrap_or(&p).to_string()
                    }
                    Err(_) => format!("pid {pid}"),
                }
            },
        })
        .clone()
}

fn fmt_opt(v: Option<f64>) -> String {
    v.map_or("    -".into(), |x| format!("{x:5.2}"))
}

fn main() {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    let (session, rx) = match PmcSession::start(PmcConfig::default()) {
        Ok(v) => v,
        Err(status) => {
            let (msg, code) = match &status {
                PmcStatus::NeedsAdmin => ("NeedsAdmin: run pmc-probe from an elevated (Administrator) shell".to_string(), 2),
                PmcStatus::SessionBusy(m) => (format!("SessionBusy: {m}"), 3),
                PmcStatus::PmuUnavailable(m) => (format!("PmuUnavailable: {m}"), 3),
                PmcStatus::Error(m) => (format!("Error: {m}"), 3),
                other => (format!("{other:?}"), 3),
            };
            eprintln!("pmc-probe: {msg}");
            std::process::exit(code);
        }
    };
    println!("PMC session running for {secs} s (est. MB/s = LLC misses x 64 B, excludes writebacks)");
    let mut names = HashMap::new();
    let end = Instant::now() + Duration::from_secs(secs);
    let mut win: HashMap<ProcKey, PmcCounts> = HashMap::new();
    let mut total = PmcCounts::default();
    let (mut span, mut lost) = (Duration::ZERO, 0u64);
    while Instant::now() < end {
        let Ok(s) = rx.recv_timeout(Duration::from_millis(500)) else { continue };
        for (k, c) in &s.per_process {
            win.entry(*k).or_default().add(c);
        }
        total.add(&s.total);
        span += s.interval;
        lost += s.events_lost;
        if span >= Duration::from_secs(1) {
            let secs = span.as_secs_f64();
            println!(
                "--- total {:8.1} MB/s est. | MPKI {} | IPC {} | miss% {} | lost {}",
                total.est_dram_bytes() as f64 / secs / 1e6,
                fmt_opt(total.mpki()),
                fmt_opt(total.ipc()),
                fmt_opt(total.llc_miss_ratio().map(|r| r * 100.0)),
                lost
            );
            let mut rows: Vec<_> = win.drain().collect();
            rows.sort_by_key(|(_, c)| std::cmp::Reverse(c.llc_misses));
            println!("{:>7}  {:<28} {:>10} {:>6} {:>6}", "PID", "NAME", "est MB/s", "MPKI", "IPC");
            for (k, c) in rows.iter().take(8) {
                println!(
                    "{:>7}  {:<28} {:>10.1} {} {}",
                    k.pid,
                    proc_name(k.pid, &mut names),
                    c.est_dram_bytes() as f64 / secs / 1e6,
                    fmt_opt(c.mpki()),
                    fmt_opt(c.ipc()),
                );
            }
            total = PmcCounts::default();
            span = Duration::ZERO;
            lost = 0;
        }
    }
    session.stop();
}
