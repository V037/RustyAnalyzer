use model::MemTotals;
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::core::PCWSTR;

type Counter = PDH_HCOUNTER;

struct Pdh {
    query: PDH_HQUERY,
    standby: Vec<Counter>,
    modified: Vec<Counter>,
    free_zero: Vec<Counter>,
}

/// Samples whole-system memory figures. PDH failures are non-fatal.
pub struct MemSampler {
    pdh: Option<Pdh>,
}

fn add(query: PDH_HQUERY, path: &str) -> Option<Counter> {
    let w: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let mut c = PDH_HCOUNTER::default();
    let st = unsafe { PdhAddEnglishCounterW(query, PCWSTR(w.as_ptr()), 0, &mut c) };
    (st == 0).then_some(c)
}

fn read(c: Counter) -> Option<u64> {
    let mut v = PDH_FMT_COUNTERVALUE::default();
    let st = unsafe { PdhGetFormattedCounterValue(c, PDH_FMT_LARGE, None, &mut v) };
    if st != 0 || v.CStatus != 0 {
        return None;
    }
    Some(unsafe { v.Anonymous.largeValue }.max(0) as u64)
}

fn sum(cs: &[Counter]) -> Option<u64> {
    let mut total = 0u64;
    let mut any = false;
    for &c in cs {
        if let Some(v) = read(c) {
            total += v;
            any = true;
        }
    }
    any.then_some(total)
}

impl Default for MemSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl MemSampler {
    pub fn new() -> Self {
        let mut query = PDH_HQUERY::default();
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
            log::warn!("PdhOpenQuery failed; memory composition unavailable");
            return Self { pdh: None };
        }
        let list = |paths: &[&str]| -> Vec<Counter> { paths.iter().filter_map(|p| add(query, p)).collect() };
        let standby = list(&[
            "\\Memory\\Standby Cache Core Bytes",
            "\\Memory\\Standby Cache Normal Priority Bytes",
            "\\Memory\\Standby Cache Reserve Bytes",
        ]);
        let modified = list(&["\\Memory\\Modified Page List Bytes"]);
        let free_zero = list(&["\\Memory\\Free & Zero Page List Bytes"]);
        if standby.is_empty() && modified.is_empty() && free_zero.is_empty() {
            unsafe { PdhCloseQuery(query) };
            return Self { pdh: None };
        }
        unsafe { PdhCollectQueryData(query) };
        Self { pdh: Some(Pdh { query, standby, modified, free_zero }) }
    }

    pub fn sample(&mut self) -> MemTotals {
        let mut m = MemTotals::default();
        unsafe {
            let mut ms = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            if GlobalMemoryStatusEx(&mut ms).is_ok() {
                m.total_phys = ms.ullTotalPhys;
                m.avail_phys = ms.ullAvailPhys;
                m.used_phys = ms.ullTotalPhys.saturating_sub(ms.ullAvailPhys);
                m.load_percent = ms.dwMemoryLoad;
            }
            let mut pi = PERFORMANCE_INFORMATION { cb: size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
            if GetPerformanceInfo(&mut pi, pi.cb).is_ok() {
                let ps = pi.PageSize as u64;
                m.commit_total = pi.CommitTotal as u64 * ps;
                m.commit_limit = pi.CommitLimit as u64 * ps;
                m.system_cache = pi.SystemCache as u64 * ps;
                m.kernel_paged = pi.KernelPaged as u64 * ps;
                m.kernel_nonpaged = pi.KernelNonpaged as u64 * ps;
            }
        }
        if let Some(p) = &self.pdh
            && unsafe { PdhCollectQueryData(p.query) } == 0
        {
            m.standby = sum(&p.standby);
            m.modified = sum(&p.modified);
            m.free_zero = sum(&p.free_zero);
        }
        m
    }
}

impl Drop for MemSampler {
    fn drop(&mut self) {
        if let Some(p) = self.pdh.take() {
            unsafe { PdhCloseQuery(p.query) };
        }
    }
}
