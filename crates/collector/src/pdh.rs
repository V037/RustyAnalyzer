//! Small PDH helpers shared by the GPU and pressure samplers.

use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue, PdhOpenQueryW,
};
use windows::core::PCWSTR;

const PDH_MORE_DATA: u32 = 0x8000_07D2;

pub struct Query(PDH_HQUERY);

impl Query {
    pub fn open() -> Option<Query> {
        let mut q = PDH_HQUERY::default();
        (unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut q) } == 0).then_some(Query(q))
    }

    /// Add a counter by its English path (wildcards allowed).
    pub fn add(&self, path: &str) -> Option<PDH_HCOUNTER> {
        let w: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut c = PDH_HCOUNTER::default();
        (unsafe { PdhAddEnglishCounterW(self.0, PCWSTR(w.as_ptr()), 0, &mut c) } == 0).then_some(c)
    }

    pub fn collect(&self) -> bool {
        unsafe { PdhCollectQueryData(self.0) == 0 }
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.0) };
    }
}

/// PDH_CSTATUS_VALID_DATA (0) or PDH_CSTATUS_NEW_DATA (1).
fn status_ok(s: u32) -> bool {
    s == 0 || s == 1
}

/// Value of a single (non-wildcard) counter as f64; None if not (yet) valid.
pub fn value(c: PDH_HCOUNTER) -> Option<f64> {
    let mut v = PDH_FMT_COUNTERVALUE::default();
    let st = unsafe { PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE, None, &mut v) };
    (st == 0 && status_ok(v.CStatus)).then_some(unsafe { v.Anonymous.doubleValue })
}

/// Reusable scratch buffer for wildcard counters: no per-call allocation once it has grown, and
/// instance names are handed out as borrowed UTF-16 slices instead of `String`s.
#[derive(Default)]
pub struct ArrayBuf {
    /// u64 elements keep the buffer 8-byte aligned for PDH_FMT_COUNTERVALUE_ITEM_W.
    buf: Vec<u64>,
}

impl ArrayBuf {
    /// Calls `f(instance_name_utf16, value)` for every valid item of the wildcard counter `c`.
    /// Returns false if the counter could not be read.
    pub fn for_each(&mut self, c: PDH_HCOUNTER, mut f: impl FnMut(&[u16], f64)) -> bool {
        let mut count = 0u32;
        for _ in 0..4 {
            let mut size = (self.buf.len() * 8) as u32;
            let ptr = if self.buf.is_empty() { None } else { Some(self.buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W) };
            let st = unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, ptr) };
            match st {
                0 => {
                    let items = unsafe { std::slice::from_raw_parts(self.buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W, count as usize) };
                    for i in items.iter().filter(|i| status_ok(i.FmtValue.CStatus)) {
                        let p = i.szName.0;
                        if p.is_null() {
                            continue;
                        }
                        // SAFETY: PDH NUL-terminates names inside the buffer we passed.
                        let mut n = 0usize;
                        while n < 1024 && unsafe { *p.add(n) } != 0 {
                            n += 1;
                        }
                        let name = unsafe { std::slice::from_raw_parts(p, n) };
                        f(name, unsafe { i.FmtValue.Anonymous.doubleValue });
                    }
                    return true;
                }
                PDH_MORE_DATA => {
                    // Grow with some slack: the instance count changes between samples.
                    self.buf.resize((size as usize + size as usize / 8).div_ceil(8) + 8, 0);
                }
                _ => return false,
            }
        }
        false
    }
}

/// All (instance name, value) pairs of a wildcard counter; invalid items are skipped.
#[allow(dead_code)]
pub fn array(c: PDH_HCOUNTER) -> Vec<(String, f64)> {
    let mut size = 0u32;
    let mut count = 0u32;
    let st = unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, None) };
    if st != PDH_MORE_DATA || size == 0 {
        return Vec::new();
    }
    // u64 elements keep the buffer 8-byte aligned for PDH_FMT_COUNTERVALUE_ITEM_W.
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let ptr = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
    let st = unsafe { PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, Some(ptr)) };
    if st != 0 {
        return Vec::new();
    }
    let items = unsafe { std::slice::from_raw_parts(ptr, count as usize) };
    items
        .iter()
        .filter(|i| status_ok(i.FmtValue.CStatus))
        .map(|i| {
            let name = unsafe { i.szName.to_string() }.unwrap_or_default();
            (name, unsafe { i.FmtValue.Anonymous.doubleValue })
        })
        .collect()
}
