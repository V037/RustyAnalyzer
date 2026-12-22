//! Session persistence: `%LOCALAPPDATA%\RustyAnalyzer\sessions\<exe>-<unix>.txt`.
//!
//! Format: `key=value` header lines, then `[timeline]` (CSV: at_secs,verdict,fps,gpu,main) and
//! `[stutters]` (CSV: at_secs,frame_ms,cause). Text values escape `\`, newline, CR and tab.

use crate::{verdict_from_name, verdict_name};
use model::{Advice, Confidence, SessionReport, Stutter, TimelinePoint};
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

const MAGIC: &str = "RustyAnalyzer-session v1";

pub fn sessions_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(base).join("RustyAnalyzer").join("sessions"))
}

pub fn save(r: &SessionReport) -> Result<PathBuf> {
    let dir =
        sessions_dir().ok_or_else(|| Error::new(ErrorKind::NotFound, "LOCALAPPDATA is not set"))?;
    save_in(&dir, r)
}

pub fn save_in(dir: &Path, r: &SessionReport) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let safe: String = r
        .exe
        .chars()
        .map(|c| {
            if "\\/:*?\"<>|".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let path = dir.join(format!("{safe}-{}.txt", r.started_unix));
    std::fs::write(&path, encode(r))?;
    Ok(path)
}

pub fn load(p: &Path) -> Result<SessionReport> {
    decode(&std::fs::read_to_string(p)?)
}

/// Saved sessions (path, exe, started unix), newest first.
pub fn list() -> Vec<(PathBuf, String, u64)> {
    sessions_dir().map(|d| list_in(&d)).unwrap_or_default()
}

pub fn list_in(dir: &Path) -> Vec<(PathBuf, String, u64)> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension()? != "txt" {
                return None;
            }
            let stem = p.file_stem()?.to_str()?;
            let (exe, unix) = stem.rsplit_once('-')?;
            Some((p.clone(), exe.to_string(), unix.parse::<u64>().ok()?))
        })
        .collect();
    v.sort_by(|a, b| b.2.cmp(&a.2).then(a.1.cmp(&b.1)));
    v
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

fn unesc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn conf_name(c: Confidence) -> &'static str {
    match c {
        Confidence::Low => "Low",
        Confidence::Medium => "Medium",
        Confidence::High => "High",
    }
}

fn encode(r: &SessionReport) -> String {
    let mut s = String::new();
    let mut kv = |k: &str, v: String| {
        s.push_str(k);
        s.push('=');
        s.push_str(&v);
        s.push('\n');
    };
    kv("format", MAGIC.to_string());
    kv("exe", esc(&r.exe));
    kv("started_unix", r.started_unix.to_string());
    kv("duration_secs", r.duration_secs.to_string());
    kv("fps_avg", r.fps_avg.to_string());
    kv("low1_fps", r.low1_fps.to_string());
    kv("main_verdict", verdict_name(r.main_verdict).to_string());
    if let Some(c) = r.confidence {
        kv("confidence", conf_name(c).to_string());
    }
    kv("summary", esc(&r.summary));
    if let Some(x) = &r.secondary {
        kv("secondary", esc(x));
    }
    kv("avg_gpu_util", r.avg_gpu_util.to_string());
    kv("avg_main_thread_busy", r.avg_main_thread_busy.to_string());
    if let Some(x) = r.avg_main_thread_ram_share {
        kv("avg_main_thread_ram_share", x.to_string());
    }
    if let Some((lo, hi)) = r.avg_ram_share_range {
        kv("avg_ram_share_range", format!("{lo}\t{hi}"));
    }
    for (v, share) in &r.verdict_shares {
        kv("share", format!("{}\t{share}", verdict_name(*v)));
    }
    for (exe, what) in &r.background {
        kv("background", format!("{}\t{}", esc(exe), esc(what)));
    }
    for w in &r.warnings {
        kv("warning", esc(w));
    }
    for a in &r.advice {
        let range = a
            .fps_range
            .map_or("-\t-".to_string(), |(lo, hi)| format!("{lo}\t{hi}"));
        kv("advice", format!("{range}\t{}", esc(&a.text)));
    }
    s.push_str("[timeline]\n");
    for t in &r.timeline {
        s.push_str(&format!(
            "{},{},{},{},{}\n",
            t.at_secs,
            verdict_name(t.verdict),
            t.fps,
            t.gpu_util,
            t.main_thread_busy
        ));
    }
    s.push_str("[stutters]\n");
    for t in &r.worst_stutters {
        s.push_str(&format!(
            "{},{},{}\n",
            t.at_secs,
            t.frame_ms,
            t.cause.as_deref().map(esc).unwrap_or_default()
        ));
    }
    s
}

fn bad(msg: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, msg.into())
}

fn parse<T: std::str::FromStr>(s: &str, what: &str) -> Result<T> {
    s.trim()
        .parse()
        .map_err(|_| bad(format!("bad {what}: {s}")))
}

fn decode(text: &str) -> Result<SessionReport> {
    let mut r = SessionReport::default();
    let mut section = 0; // 0 header, 1 timeline, 2 stutters
    let mut saw_format = false;
    for line in text.lines() {
        match line {
            "[timeline]" => {
                section = 1;
                continue;
            }
            "[stutters]" => {
                section = 2;
                continue;
            }
            "" => continue,
            _ => {}
        }
        match section {
            0 => {
                let (k, v) = line
                    .split_once('=')
                    .ok_or_else(|| bad(format!("bad line: {line}")))?;
                match k {
                    "format" => saw_format = v == MAGIC,
                    "exe" => r.exe = unesc(v),
                    "started_unix" => r.started_unix = parse(v, k)?,
                    "duration_secs" => r.duration_secs = parse(v, k)?,
                    "fps_avg" => r.fps_avg = parse(v, k)?,
                    "low1_fps" => r.low1_fps = parse(v, k)?,
                    "main_verdict" => {
                        r.main_verdict = verdict_from_name(v).ok_or_else(|| bad("verdict"))?
                    }
                    "confidence" => {
                        r.confidence = Some(match v {
                            "Low" => Confidence::Low,
                            "Medium" => Confidence::Medium,
                            "High" => Confidence::High,
                            _ => return Err(bad("confidence")),
                        })
                    }
                    "summary" => r.summary = unesc(v),
                    "secondary" => r.secondary = Some(unesc(v)),
                    "avg_gpu_util" => r.avg_gpu_util = parse(v, k)?,
                    "avg_main_thread_busy" => r.avg_main_thread_busy = parse(v, k)?,
                    "avg_main_thread_ram_share" => r.avg_main_thread_ram_share = Some(parse(v, k)?),
                    "avg_ram_share_range" => {
                        let (lo, hi) = v.split_once('\t').ok_or_else(|| bad("ram range"))?;
                        r.avg_ram_share_range = Some((parse(lo, k)?, parse(hi, k)?));
                    }
                    "share" => {
                        let (n, x) = v.split_once('\t').ok_or_else(|| bad("share"))?;
                        r.verdict_shares.push((
                            verdict_from_name(n).ok_or_else(|| bad("share verdict"))?,
                            parse(x, "share")?,
                        ));
                    }
                    "background" => {
                        let (e, w) = v.split_once('\t').ok_or_else(|| bad("background"))?;
                        r.background.push((unesc(e), unesc(w)));
                    }
                    "warning" => r.warnings.push(unesc(v)),
                    "advice" => {
                        let mut p = v.splitn(3, '\t');
                        let (lo, hi, t) = (
                            p.next().unwrap_or("-"),
                            p.next().unwrap_or("-"),
                            p.next().unwrap_or(""),
                        );
                        let fps_range = if lo == "-" {
                            None
                        } else {
                            Some((parse(lo, "advice lo")?, parse(hi, "advice hi")?))
                        };
                        r.advice.push(Advice {
                            text: unesc(t),
                            fps_range,
                        });
                    }
                    _ => {} // forward compatible
                }
            }
            1 => {
                let p: Vec<&str> = line.split(',').collect();
                if p.len() != 5 {
                    return Err(bad(format!("bad timeline row: {line}")));
                }
                r.timeline.push(TimelinePoint {
                    at_secs: parse(p[0], "at_secs")?,
                    verdict: verdict_from_name(p[1]).ok_or_else(|| bad("timeline verdict"))?,
                    fps: parse(p[2], "fps")?,
                    gpu_util: parse(p[3], "gpu")?,
                    main_thread_busy: parse(p[4], "main")?,
                });
            }
            _ => {
                let p: Vec<&str> = line.splitn(3, ',').collect();
                if p.len() != 3 {
                    return Err(bad(format!("bad stutter row: {line}")));
                }
                r.worst_stutters.push(Stutter {
                    at_secs: parse(p[0], "at_secs")?,
                    frame_ms: parse(p[1], "frame_ms")?,
                    cause: (!p[2].is_empty()).then(|| unesc(p[2])),
                });
            }
        }
    }
    if !saw_format {
        return Err(bad("not a RustyAnalyzer session file"));
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::GameVerdict;

    fn sample() -> SessionReport {
        SessionReport {
            exe: "Game.exe".into(),
            started_unix: 1_700_000_000,
            duration_secs: 123.0,
            fps_avg: 71.3,
            low1_fps: 40.25,
            verdict_shares: vec![(GameVerdict::CpuWaitingRam, 0.7), (GameVerdict::Gpu, 0.3)],
            main_verdict: GameVerdict::CpuWaitingRam,
            confidence: Some(Confidence::Medium),
            summary: "Line one.\nLine two with \\ backslash and\ttab.".into(),
            secondary: Some("RAM speed is a contributing factor".into()),
            avg_gpu_util: 0.55,
            avg_main_thread_busy: 0.93,
            avg_main_thread_ram_share: Some(0.41),
            avg_ram_share_range: Some((0.2, 0.62)),
            timeline: vec![
                TimelinePoint {
                    at_secs: 0.0,
                    verdict: GameVerdict::Gpu,
                    fps: 70.5,
                    gpu_util: 0.9,
                    main_thread_busy: 0.5,
                },
                TimelinePoint {
                    at_secs: 1.0,
                    verdict: GameVerdict::CpuWaitingRam,
                    fps: 60.1,
                    gpu_util: 0.5,
                    main_thread_busy: 0.95,
                },
            ],
            worst_stutters: vec![
                Stutter {
                    at_secs: 5.0,
                    frame_ms: 80.5,
                    cause: Some("chrome.exe used a lot of CPU, again".into()),
                },
                Stutter {
                    at_secs: 9.0,
                    frame_ms: 60.0,
                    cause: None,
                },
            ],
            background: vec![("chrome.exe".into(), "CPU 30%, graphics card 5%".into())],
            warnings: vec!["HAGS is on".into()],
            advice: vec![
                Advice {
                    text: "Fill channels".into(),
                    fps_range: Some((60.0, 75.5)),
                },
                Advice {
                    text: "Close apps".into(),
                    fps_range: None,
                },
            ],
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("ra-analysis-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn roundtrip() {
        let dir = tmp("rt");
        let r = sample();
        let p = save_in(&dir, &r).unwrap();
        assert!(p.file_name().unwrap().to_str().unwrap() == "Game.exe-1700000000.txt");
        assert_eq!(load(&p).unwrap(), r);
        // Minimal report too.
        let m = SessionReport {
            exe: "a:b.exe".into(),
            ..Default::default()
        };
        let p = save_in(&dir, &m).unwrap();
        assert_eq!(load(&p).unwrap(), m);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn list_newest_first_and_garbage() {
        let dir = tmp("list");
        let mut a = sample();
        save_in(&dir, &a).unwrap();
        a.started_unix += 100;
        save_in(&dir, &a).unwrap();
        a.exe = "My-Game.exe".into();
        a.started_unix = 1_600_000_000;
        save_in(&dir, &a).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        std::fs::write(dir.join("readme.md"), "x").unwrap();
        let l = list_in(&dir);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].2, 1_700_000_100);
        assert_eq!(l[2].1, "My-Game.exe");
        assert!(load(&dir.join("notes.txt")).is_err());
        assert!(list_in(&dir.join("missing")).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
