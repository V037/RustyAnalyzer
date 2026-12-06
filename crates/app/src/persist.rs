// save/load are only reachable from the live aggregator; the mock build uses saved_at/describe_age.
#![cfg_attr(not(feature = "live"), allow(dead_code))]
//! Persistence of the bandwidth-ceiling calibration across restarts.
//!
//! File: `%LOCALAPPDATA%\RustyAnalyzer\calibration.txt`, line based `key=value` text:
//!
//! ```text
//! version=1
//! saved_unix=1796582400
//! cpu=Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz
//! logical_cpus=28
//! dimm=DIMM_B1|34359738368|2400        (one per populated module, sorted)
//! read_bps=15500000000
//! copy_bps=14000000000
//! read_pmc_ratio=0.98                  (omitted when unknown)
//! curve=4|12000000000|110.5            (threads|bytes_per_sec|dram_ns, dram_ns may be "-")
//! ```
//!
//! A saved ceiling is only reused when the machine fingerprint (CPU name, logical CPU count and the
//! populated DIMMs' locator + capacity + configured speed) matches the current machine.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use model::{BandwidthCeiling, CurvePoint, DimmInfo};

const VERSION: u32 = 1;

/// What identifies the machine a calibration was measured on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub cpu_name: String,
    pub logical_cpus: u32,
    /// "locator|capacity_bytes|configured_mts" per populated DIMM, sorted.
    pub dimms: Vec<String>,
}

impl Fingerprint {
    pub fn new(cpu_name: &str, logical_cpus: u32, dimms: &[DimmInfo]) -> Self {
        let mut d: Vec<String> = dimms
            .iter()
            .filter(|d| d.populated)
            .map(|d| format!("{}|{}|{}", d.device_locator.trim(), d.capacity_bytes, d.configured_speed_mts))
            .collect();
        d.sort();
        Self { cpu_name: cpu_name.trim().to_string(), logical_cpus, dimms: d }
    }
}

pub struct Saved {
    pub fingerprint: Fingerprint,
    pub saved_at: SystemTime,
    pub ceiling: BandwidthCeiling,
}

pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("RustyAnalyzer").join("calibration.txt"))
}

pub fn serialize(fp: &Fingerprint, saved_at: SystemTime, c: &BandwidthCeiling) -> String {
    use std::fmt::Write;
    let unix = saved_at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut s = String::new();
    let _ = writeln!(s, "version={VERSION}");
    let _ = writeln!(s, "saved_unix={unix}");
    let _ = writeln!(s, "cpu={}", fp.cpu_name.replace(['\r', '\n'], " "));
    let _ = writeln!(s, "logical_cpus={}", fp.logical_cpus);
    for d in &fp.dimms {
        let _ = writeln!(s, "dimm={}", d.replace(['\r', '\n'], " "));
    }
    let _ = writeln!(s, "read_bps={}", c.read_bps);
    let _ = writeln!(s, "copy_bps={}", c.copy_bps);
    if let Some(r) = c.read_pmc_ratio {
        let _ = writeln!(s, "read_pmc_ratio={r}");
    }
    for p in &c.curve {
        match p.dram_ns {
            Some(ns) => {
                let _ = writeln!(s, "curve={}|{}|{}", p.threads, p.bytes_per_sec, ns);
            }
            None => {
                let _ = writeln!(s, "curve={}|{}|-", p.threads, p.bytes_per_sec);
            }
        }
    }
    s
}

pub fn parse(text: &str) -> Result<Saved, String> {
    let mut version = None;
    let mut saved_unix = None;
    let mut cpu = None;
    let mut logical = None;
    let mut dimms = Vec::new();
    let mut c = BandwidthCeiling::default();
    let mut have_read = false;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let bad = |what: &str| format!("bad {what}: {v:?}");
        match k {
            "version" => version = Some(v.parse::<u32>().map_err(|_| bad("version"))?),
            "saved_unix" => saved_unix = Some(v.parse::<u64>().map_err(|_| bad("saved_unix"))?),
            "cpu" => cpu = Some(v.to_string()),
            "logical_cpus" => logical = Some(v.parse::<u32>().map_err(|_| bad("logical_cpus"))?),
            "dimm" => dimms.push(v.to_string()),
            "read_bps" => {
                c.read_bps = v.parse().map_err(|_| bad("read_bps"))?;
                have_read = true;
            }
            "copy_bps" => c.copy_bps = v.parse().map_err(|_| bad("copy_bps"))?,
            "read_pmc_ratio" => c.read_pmc_ratio = Some(v.parse().map_err(|_| bad("read_pmc_ratio"))?),
            "curve" => {
                let mut it = v.split('|');
                let (Some(t), Some(b), Some(n)) = (it.next(), it.next(), it.next()) else { return Err(bad("curve")) };
                c.curve.push(CurvePoint {
                    threads: t.parse().map_err(|_| bad("curve threads"))?,
                    bytes_per_sec: b.parse().map_err(|_| bad("curve bytes"))?,
                    dram_ns: if n == "-" { None } else { Some(n.parse().map_err(|_| bad("curve ns"))?) },
                });
            }
            _ => {}
        }
    }
    if version != Some(VERSION) {
        return Err(format!("unsupported version {version:?}"));
    }
    if !(have_read && c.read_bps.is_finite() && c.read_bps > 0.0) {
        return Err("missing or invalid read_bps".into());
    }
    dimms.sort();
    Ok(Saved {
        fingerprint: Fingerprint { cpu_name: cpu.ok_or("missing cpu")?, logical_cpus: logical.ok_or("missing logical_cpus")?, dimms },
        saved_at: UNIX_EPOCH + Duration::from_secs(saved_unix.ok_or("missing saved_unix")?),
        ceiling: c,
    })
}

/// Load the saved ceiling if it exists and was measured on this machine. Logs why otherwise.
pub fn load(current: &Fingerprint) -> Option<(BandwidthCeiling, SystemTime)> {
    let p = path()?;
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("calibration file {}: {e}", p.display());
            }
            return None;
        }
    };
    match parse(&text) {
        Ok(s) if s.fingerprint == *current => {
            log::info!("loaded saved calibration (read {:.2} GB/s)", s.ceiling.read_bps / 1e9);
            Some((s.ceiling, s.saved_at))
        }
        Ok(s) => {
            log::info!("ignoring saved calibration: machine fingerprint differs (saved {:?}, now {:?})", s.fingerprint, current);
            None
        }
        Err(e) => {
            log::warn!("ignoring unreadable calibration file: {e}");
            None
        }
    }
}

/// Save after a successful calibration. Failures are logged, never fatal.
pub fn save(fp: &Fingerprint, c: &BandwidthCeiling) {
    let Some(p) = path() else { return };
    if let Some(dir) = p.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        log::warn!("cannot create {}: {e}", dir.display());
        return;
    }
    if let Err(e) = std::fs::write(&p, serialize(fp, SystemTime::now(), c)) {
        log::warn!("cannot write {}: {e}", p.display());
    }
}

/// When the saved calibration was measured (from the file), for display in the UI.
pub fn saved_at() -> Option<SystemTime> {
    let text = std::fs::read_to_string(path()?).ok()?;
    let unix = text.lines().find_map(|l| l.strip_prefix("saved_unix="))?.parse::<u64>().ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(unix))
}

/// "2026-12-06 18:40 UTC, 3 h ago".
pub fn describe_age(t: SystemTime) -> String {
    let ago = SystemTime::now().duration_since(t).unwrap_or_default().as_secs();
    let rel = match ago {
        0..=89 => "just now".to_string(),
        90..=5399 => format!("{} min ago", ago / 60),
        5400..=129_599 => format!("{} h ago", (ago + 1800) / 3600),
        _ => format!("{} d ago", ago / 86_400),
    };
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let (hh, mm) = ((secs % 86_400) / 3600, (secs % 3600) / 60);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02} UTC, {rel}")
}

/// Days since 1970-01-01 -> (year, month, day), proleptic Gregorian (Hinnant).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dimm(loc: &str, cap: u64, mts: u32, populated: bool) -> DimmInfo {
        DimmInfo { populated, device_locator: loc.into(), capacity_bytes: cap, configured_speed_mts: mts, ..Default::default() }
    }

    fn sample() -> (Fingerprint, BandwidthCeiling) {
        let fp = Fingerprint::new("Xeon E5", 28, &[dimm("DIMM_B1", 32 << 30, 2400, true), dimm("DIMM_A1 (inferred)", 0, 0, false)]);
        let c = BandwidthCeiling {
            read_bps: 15.5e9,
            copy_bps: 14.25e9,
            read_pmc_ratio: Some(0.97),
            curve: vec![
                CurvePoint { threads: 1, bytes_per_sec: 9.1e9, dram_ns: Some(101.5) },
                CurvePoint { threads: 8, bytes_per_sec: 15.5e9, dram_ns: None },
            ],
        };
        (fp, c)
    }

    #[test]
    fn round_trip() {
        let (fp, c) = sample();
        let t = UNIX_EPOCH + Duration::from_secs(1_796_582_400);
        let s = parse(&serialize(&fp, t, &c)).unwrap();
        assert_eq!(s.fingerprint, fp);
        assert_eq!(s.ceiling, c);
        assert_eq!(s.saved_at, t);
        assert_eq!(fp.dimms.len(), 1, "empty slots are not part of the fingerprint");
    }

    #[test]
    fn fingerprint_mismatch_and_garbage() {
        let (fp, c) = sample();
        let s = parse(&serialize(&fp, SystemTime::now(), &c)).unwrap();
        let other = Fingerprint::new("Xeon E5", 28, &[dimm("DIMM_B1", 16 << 30, 2400, true)]);
        assert_ne!(s.fingerprint, other);
        let cpu = Fingerprint::new("Other CPU", 28, &[dimm("DIMM_B1", 32 << 30, 2400, true)]);
        assert_ne!(s.fingerprint, cpu);
        assert!(parse("garbage").is_err());
        assert!(parse("version=1\nread_bps=abc\n").is_err());
    }

    #[test]
    fn date_formatting() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_793), (2026, 12, 6));
    }
}
