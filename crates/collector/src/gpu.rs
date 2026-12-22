//! GPU utilisation / memory of every process via PDH ("GPU Engine", "GPU Process Memory",
//! "GPU Adapter Memory"). System-wide counters only: no handle to any other process is opened.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use model::GpuStats;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
use windows::Win32::System::Performance::PDH_HCOUNTER;
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::w;

use crate::pdh::{ArrayBuf, Query};

/// FNV-1a over UTF-16 units; used as an allocation-free key for instance-name fragments.
fn hash16(s: &[u16]) -> u64 {
    s.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &c| (h ^ c as u64).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Parses `pid_<digits>_` at the start of a UTF-16 instance name; returns (pid, rest after `_`).
fn split_pid(name: &[u16]) -> Option<(u32, &[u16])> {
    const PREFIX: [u16; 4] = [b'p' as u16, b'i' as u16, b'd' as u16, b'_' as u16];
    let rest = name.strip_prefix(&PREFIX)?;
    let mut pid = 0u32;
    let mut n = 0;
    for &c in rest {
        match c {
            0x30..=0x39 => pid = pid.checked_mul(10)?.checked_add((c - 0x30) as u32)?,
            _ => break,
        }
        n += 1;
    }
    (n > 0 && rest.get(n) == Some(&(b'_' as u16))).then(|| (pid, &rest[n + 1..]))
}

/// `pid_<P>_..._engtype_<X>` -> (pid, hash of the part after the pid = identifies the physical
/// engine, hash of the engine type). Allocation free.
pub(crate) fn parse_engine_instance(name: &[u16]) -> Option<(u32, u64, u64)> {
    let (pid, rest) = split_pid(name)?;
    const PAT: &[u8] = b"engtype_";
    let at = rest.windows(PAT.len()).rposition(|w| w.iter().zip(PAT).all(|(a, b)| *a == *b as u16))?;
    Some((pid, hash16(rest), hash16(&rest[at + PAT.len()..])))
}

/// `pid_<P>_luid_...` -> pid.
pub(crate) fn parse_pid(name: &[u16]) -> Option<u32> {
    split_pid(name).map(|(p, _)| p)
}

/// True if hardware-accelerated GPU scheduling is on (HwSchMode == 2). It makes the per-process
/// engine counters less exact, so the UI warns about it.
pub fn hags_enabled() -> bool {
    let mut v = 0u32;
    let mut len = size_of::<u32>() as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers"),
            w!("HwSchMode"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut len),
        )
    };
    rc.0 == 0 && v == 2
}

/// Dedicated video memory of the adapter with the most of it (software adapters skipped); 0 if unknown.
fn dxgi_dedicated_total() -> u64 {
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return 0 };
        let mut best = 0u64;
        let mut i = 0;
        while let Ok(a) = f.EnumAdapters1(i) {
            i += 1;
            if let Ok(d) = a.GetDesc1()
                && d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0
            {
                best = best.max(d.DedicatedVideoMemory as u64);
            }
        }
        best
    }
}

#[derive(Default)]
struct PidGpu {
    /// (engine type hash, summed utilisation percent); a pid has only a handful of types.
    engines: Vec<(u64, f64)>,
    dedicated: f64,
    shared: f64,
}

/// `\GPU Engine(*)` is the expensive counter (hundreds of instances): refreshed this often.
const ENGINE_EVERY: Duration = Duration::from_secs(2);
/// Memory counters change slowly.
const MEMORY_EVERY: Duration = Duration::from_secs(5);

pub struct GpuSampler {
    /// Rate counters (need two collections) live in their own query so the engine and memory
    /// cadences are independent.
    q_engine: Query,
    q_mem: Query,
    c_engine: PDH_HCOUNTER,
    c_dedicated: Option<PDH_HCOUNTER>,
    c_shared: Option<PDH_HCOUNTER>,
    c_adapter: Option<PDH_HCOUNTER>,
    per_pid: HashMap<u32, PidGpu>,
    /// Physical engine hash -> summed percent (scratch, reused).
    phys: HashMap<u64, f64>,
    scratch: ArrayBuf,
    last_engine: Instant,
    last_mem: Option<Instant>,
    adapter_util: f32,
    adapter_used: u64,
    adapter_total: u64,
}

impl GpuSampler {
    /// Err if PDH or the GPU Engine counters are unavailable (no WDDM 2.0+ GPU driver, old Windows).
    pub fn new() -> Result<Self, String> {
        let q_engine = Query::open().ok_or("PdhOpenQuery failed")?;
        let c_engine = q_engine
            .add("\\GPU Engine(*)\\Utilization Percentage")
            .ok_or("PDH counter \\GPU Engine(*)\\Utilization Percentage is not available")?;
        let q_mem = Query::open().ok_or("PdhOpenQuery failed")?;
        let c_dedicated = q_mem.add("\\GPU Process Memory(*)\\Dedicated Usage");
        let c_shared = q_mem.add("\\GPU Process Memory(*)\\Shared Usage");
        let c_adapter = q_mem.add("\\GPU Adapter Memory(*)\\Dedicated Usage");
        q_engine.collect(); // baseline for the rate counters
        q_mem.collect();
        Ok(Self {
            q_engine,
            q_mem,
            c_engine,
            c_dedicated,
            c_shared,
            c_adapter,
            per_pid: HashMap::new(),
            phys: HashMap::new(),
            scratch: ArrayBuf::default(),
            last_engine: Instant::now(),
            last_mem: None,
            adapter_util: 0.0,
            adapter_used: 0,
            adapter_total: dxgi_dedicated_total(),
        })
    }

    /// Call about once per second; it is cheap when nothing is due: engine counters are re-read
    /// at most every 2 s and memory counters every 5 s, in between the last figures are kept.
    pub fn sample(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_engine) >= ENGINE_EVERY {
            self.sample_engines();
            self.last_engine = now;
        }
        if self.last_mem.is_none_or(|t| now.duration_since(t) >= MEMORY_EVERY) {
            self.sample_memory();
            self.last_mem = Some(now);
        }
    }

    /// Read every counter now, ignoring the throttle (benchmarks, first fill).
    pub fn sample_now(&mut self) {
        self.sample_engines();
        self.last_engine = Instant::now();
        self.sample_memory();
        self.last_mem = Some(self.last_engine);
    }

    fn sample_engines(&mut self) {
        if !self.q_engine.collect() {
            return;
        }
        for p in self.per_pid.values_mut() {
            p.engines.clear();
        }
        self.phys.clear();
        let (per_pid, phys) = (&mut self.per_pid, &mut self.phys);
        self.scratch.for_each(self.c_engine, |name, v| {
            let Some((pid, key, ty)) = parse_engine_instance(name) else { return };
            let e = &mut per_pid.entry(pid).or_default().engines;
            match e.iter_mut().find(|(t, _)| *t == ty) {
                Some((_, sum)) => *sum += v,
                None => e.push((ty, v)),
            }
            *phys.entry(key).or_default() += v;
        });
        self.adapter_util = (self.phys.values().copied().fold(0.0, f64::max) / 100.0).clamp(0.0, 1.0) as f32;
        // Forget pids that have neither engines nor memory.
        self.per_pid.retain(|_, p| !p.engines.is_empty() || p.dedicated > 0.0 || p.shared > 0.0);
    }

    fn sample_memory(&mut self) {
        if !self.q_mem.collect() {
            return;
        }
        for p in self.per_pid.values_mut() {
            p.dedicated = 0.0;
            p.shared = 0.0;
        }
        for (c, shared) in [(self.c_dedicated, false), (self.c_shared, true)] {
            let Some(c) = c else { continue };
            let per_pid = &mut self.per_pid;
            self.scratch.for_each(c, |name, v| {
                if let Some(pid) = parse_pid(name) {
                    let e = per_pid.entry(pid).or_default();
                    if shared {
                        e.shared += v;
                    } else {
                        e.dedicated += v;
                    }
                }
            });
        }
        let mut used = 0.0f64;
        if let Some(c) = self.c_adapter {
            self.scratch.for_each(c, |_, v| used = used.max(v));
        }
        self.adapter_used = used as u64;
    }

    /// GPU figures for `pid` from the last `sample`. `util` = busiest engine type of that pid
    /// (sum over its instances of that type) / 100. `adapter_util` = busiest physical engine of
    /// the whole system with all processes summed.
    pub fn stats_for(&self, pid: u32) -> GpuStats {
        let p = self.per_pid.get(&pid);
        GpuStats {
            util: p.map_or(0.0, |p| (p.engines.iter().map(|e| e.1).fold(0.0, f64::max) / 100.0).clamp(0.0, 1.0) as f32),
            adapter_util: self.adapter_util,
            proc_dedicated_bytes: p.map_or(0, |p| p.dedicated as u64),
            proc_shared_bytes: p.map_or(0, |p| p.shared as u64),
            adapter_dedicated_used: self.adapter_used,
            adapter_dedicated_total: self.adapter_total,
        }
    }

    /// Pid using the most GPU (busiest engine type), if any is above 0.
    pub fn busiest_pid(&self) -> Option<u32> {
        self.per_pid
            .iter()
            .map(|(pid, p)| (*pid, p.engines.iter().map(|e| e.1).fold(0.0, f64::max)))
            .filter(|(_, u)| *u > 0.0)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(pid, _)| pid)
    }

    pub fn hags_enabled(&self) -> bool {
        hags_enabled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn parses_engine_instance() {
        let n = w("pid_4242_luid_0x00000000_0x0000A1B2_phys_0_eng_3_engtype_VideoDecode");
        let (pid, key, ty) = parse_engine_instance(&n).unwrap();
        assert_eq!(pid, 4242);
        assert_eq!(ty, hash16(&w("VideoDecode")));
        assert_eq!(key, hash16(&w("luid_0x00000000_0x0000A1B2_phys_0_eng_3_engtype_VideoDecode")));
        let (_, _, t3d) = parse_engine_instance(&w("pid_7_luid_0x0_0x1_phys_0_eng_0_engtype_3D")).unwrap();
        assert_eq!(t3d, hash16(&w("3D")));
        // Same physical engine for different pids hashes equal.
        let (_, k1, _) = parse_engine_instance(&w("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D")).unwrap();
        let (_, k2, _) = parse_engine_instance(&w("pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D")).unwrap();
        assert_eq!(k1, k2);
        assert!(parse_engine_instance(&w("luid_0x0_phys_0")).is_none());
        assert!(parse_engine_instance(&w("pid_x_luid_engtype_3D")).is_none());
        assert!(parse_engine_instance(&w("pid_5_luid_no_type")).is_none());
    }

    #[test]
    fn parses_process_memory_instance() {
        assert_eq!(parse_pid(&w("pid_1234_luid_0x00000000_0x0000A1B2_phys_0")), Some(1234));
        assert_eq!(parse_pid(&w("luid_0x0_phys_0")), None);
        assert_eq!(parse_pid(&w("pid_99999999999_luid")), None);
    }
}
