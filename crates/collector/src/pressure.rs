//! System-wide memory pressure / CPU performance counters (PDH). The per-target fields of
//! `model::Pressure` (hard faults, read bytes, presenter GHz) are left at zero / None: the app fills
//! them from `ProcessSampler::pressure_for` and the PMC data.

use model::Pressure;
use windows::Win32::System::Performance::PDH_HCOUNTER;

use crate::pdh::{self, Query};

pub struct PressureSampler {
    query: Query,
    pages_input: Option<PDH_HCOUNTER>,
    available: Option<PDH_HCOUNTER>,
    committed: Option<PDH_HCOUNTER>,
    commit_limit: Option<PDH_HCOUNTER>,
    cpu_perf: Option<PDH_HCOUNTER>,
}

impl PressureSampler {
    /// None if PDH cannot be opened at all.
    pub fn new() -> Option<Self> {
        let query = Query::open()?;
        let s = Self {
            pages_input: query.add("\\Memory\\Pages Input/sec"),
            available: query.add("\\Memory\\Available Bytes"),
            committed: query.add("\\Memory\\Committed Bytes"),
            commit_limit: query.add("\\Memory\\Commit Limit"),
            cpu_perf: query.add("\\Processor Information(_Total)\\% Processor Performance"),
            query,
        };
        s.query.collect();
        Some(s)
    }

    /// Call about once per second. Missing counters give 0. `cpu_perf_pct` is 100 at base clock
    /// (above = turbo, below = throttled / power saving).
    pub fn sample(&mut self) -> Pressure {
        let mut p = Pressure::default();
        if !self.query.collect() {
            return p;
        }
        let v = |c: Option<PDH_HCOUNTER>| c.and_then(pdh::value).unwrap_or(0.0).max(0.0);
        p.pages_input_per_sec = v(self.pages_input);
        p.available_bytes = v(self.available) as u64;
        p.commit_bytes = v(self.committed) as u64;
        p.commit_limit_bytes = v(self.commit_limit) as u64;
        p.cpu_perf_pct = v(self.cpu_perf) as f32;
        p
    }
}
