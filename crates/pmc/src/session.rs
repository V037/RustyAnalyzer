//! ETW session control: StartTrace, TraceSetInformation, ControlTrace.
//!
//! ## How kernel groups are enabled (decision)
//!
//! The session is a *private system-logger session* (`EVENT_TRACE_SYSTEM_LOGGER_MODE`), not
//! "NT Kernel Logger". Kernel event groups can be turned on in three ways:
//!   1. `EVENT_TRACE_PROPERTIES.EnableFlags` at `StartTrace` time,
//!   2. `TraceSetInformation(TraceSystemTraceEnableFlagsInfo)` with a PERFINFO_GROUPMASK
//!      (array of 8 ULONGs; word 0 holds the classic `EVENT_TRACE_FLAG_*` bits),
//!   3. `EnableTraceEx2` on the per-group kernel provider GUIDs with keywords.
//!
//! We use (2): it is the documented way to change the kernel flags of a system-logger session
//! after it exists, so the PMC counter/event lists can be configured *before* any CSwitch or
//! profile event is generated (otherwise early events would carry no PMC data). Option (3) needs
//! one GUID/keyword mapping per group and gives no rundown guarantee. If (2) is rejected we fall
//! back to (1) via `ControlTrace(UPDATE)` with `EnableFlags`. The classic bits are enough:
//! PROCESS|THREAD give Start/End plus DCStart rundown, CSWITCH gives Thread opcode 36, PROFILE
//! gives PerfInfo SampledProfile opcode 46.

use model::PmcStatus;
use windows::Win32::Foundation::WIN32_ERROR;
use windows::Win32::System::Diagnostics::Etw::*;
use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
use windows::core::{GUID, PCWSTR};

use crate::{GUID_PERFINFO, GUID_THREAD};

pub const ERROR_ACCESS_DENIED: u32 = 5;
pub const ERROR_NOT_SUPPORTED: u32 = 50;
pub const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
pub const ERROR_ALREADY_EXISTS: u32 = 183;
pub const ERROR_MORE_DATA: u32 = 234;
pub const ERROR_BUSY: u32 = 170;
pub const ERROR_NO_SYSTEM_RESOURCES: u32 = 1450;

/// Private session GUID (any GUID except SystemTraceControlGuid).
const SESSION_GUID: GUID = GUID::from_u128(0x6f1d_52a4_9a3b_4c61_b0d2_7e41_c0de_5a11);

/// Counters in the order they appear in the PMC extended data item.
pub const WANTED_COUNTERS: [&str; 4] = ["LLCMisses", "LLCReference", "InstructionsRetiredFixed", "UnhaltedCoreCyclesFixed"];
/// Programmable alternatives when the fixed-function counters are not exposed.
const FALLBACK_INSTR: &str = "InstructionRetired";
const FALLBACK_CYCLES: &str = "UnhaltedCoreCycles";
/// Last-resort IDs (Intel, as printed by `wpr -pmcsources`) if the source list cannot be queried.
const DEFAULT_IDS: [u32; 4] = [29, 28, 33, 34];

const KERNEL_FLAGS: u32 = EVENT_TRACE_FLAG_PROCESS.0
    | EVENT_TRACE_FLAG_THREAD.0
    | EVENT_TRACE_FLAG_CSWITCH.0
    | EVENT_TRACE_FLAG_PROFILE.0;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[repr(C)]
struct PropsBuf {
    props: EVENT_TRACE_PROPERTIES,
    name: [u16; 128],
}

impl PropsBuf {
    fn new(name: &str) -> Box<PropsBuf> {
        // SAFETY: plain-old-data, all-zero is a valid value.
        let mut b: Box<PropsBuf> = Box::new(unsafe { std::mem::zeroed() });
        b.props.Wnode.BufferSize = size_of::<PropsBuf>() as u32;
        b.props.LoggerNameOffset = std::mem::offset_of!(PropsBuf, name) as u32;
        let w = wide(name);
        let n = w.len().min(127);
        b.name[..n].copy_from_slice(&w[..n]);
        b
    }
}

fn win_err(code: u32) -> String {
    format!("{} (Win32 error {code})", windows::core::Error::from(WIN32_ERROR(code).to_hresult()).message().trim())
}

/// Stop any session of this name (stale session from a crash). Returns the Win32 result.
pub fn stop_by_name(name: &str) -> u32 {
    let mut p = PropsBuf::new(name);
    let w = wide(name);
    unsafe { ControlTraceW(CONTROLTRACE_HANDLE::default(), PCWSTR(w.as_ptr()), &mut p.props, EVENT_TRACE_CONTROL_STOP).0 }
}

/// Sampled-profile (timer) interval in 100 ns units: 10 ms. The system default is 1 ms; every
/// profile tick on every CPU is an ETW event with PMC data, so 10 ms cuts that event rate 10x.
/// Context switches (the primary attribution source) are unaffected; profile ticks only credit
/// threads that run longer than the interval without switching.
pub const PROFILE_INTERVAL_100NS: u32 = 100_000;

pub struct Session {
    pub handle: CONTROLTRACE_HANDLE,
    pub name: String,
    stopped: bool,
    /// System profile interval before we changed it (restored on stop).
    prev_interval: std::cell::Cell<Option<u32>>,
}

impl Session {
    /// Create the system-logger session (no events enabled yet).
    pub fn start(name: &str) -> Result<Session, PmcStatus> {
        let mut ncpu = 8u32;
        unsafe {
            let mut si = SYSTEM_INFO::default();
            GetSystemInfo(&mut si);
            ncpu = ncpu.max(si.dwNumberOfProcessors);
        }
        let mut attempt = 0;
        loop {
            let mut p = PropsBuf::new(name);
            p.props.Wnode.Guid = SESSION_GUID;
            p.props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            p.props.Wnode.ClientContext = 1; // QPC timestamps
            p.props.BufferSize = 128; // KB
            p.props.MinimumBuffers = ncpu * 2;
            p.props.MaximumBuffers = ncpu * 8;
            p.props.FlushTimer = 1; // seconds; keeps real-time delivery latency low
            p.props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
            let mut handle = CONTROLTRACE_HANDLE::default();
            let w = wide(name);
            let rc = unsafe { StartTraceW(&mut handle, PCWSTR(w.as_ptr()), &mut p.props) }.0;
            match rc {
                0 => {
                    return Ok(Session {
                        handle,
                        name: name.to_string(),
                        stopped: false,
                        prev_interval: std::cell::Cell::new(None),
                    });
                }
                ERROR_ACCESS_DENIED => return Err(PmcStatus::NeedsAdmin),
                ERROR_ALREADY_EXISTS if attempt == 0 => {
                    log::warn!("stale ETW session '{name}' found, stopping it");
                    stop_by_name(name);
                    attempt += 1;
                }
                ERROR_ALREADY_EXISTS => {
                    return Err(PmcStatus::SessionBusy(format!("ETW session '{name}' already exists and cannot be stopped")));
                }
                ERROR_NO_SYSTEM_RESOURCES | ERROR_BUSY => {
                    return Err(PmcStatus::SessionBusy(format!(
                        "StartTrace failed: {} - too many ETW system-logger sessions?",
                        win_err(rc)
                    )));
                }
                _ => return Err(PmcStatus::Error(format!("StartTrace failed: {}", win_err(rc)))),
            }
        }
    }

    fn set_info(&self, class: TRACE_QUERY_INFO_CLASS, data: *const std::ffi::c_void, len: usize) -> u32 {
        unsafe { TraceSetInformation(self.handle, class, data, len as u32).0 }
    }

    /// Configure the four PMC counters and the events that carry them.
    pub fn configure_pmc(&self) -> Result<(), PmcStatus> {
        let ids = resolve_counter_ids()?;
        let rc = self.set_info(TracePmcCounterListInfo, ids.as_ptr().cast(), size_of_val(&ids));
        if rc != 0 {
            return Err(match rc {
                ERROR_NOT_SUPPORTED => PmcStatus::PmuUnavailable(format!("PMC counters not supported: {}", win_err(rc))),
                _ => PmcStatus::SessionBusy(format!(
                    "Could not set PMC counters ({}). Another tool (WPR, xperf, VTune, ...) may own the PMU.",
                    win_err(rc)
                )),
            });
        }
        let mut ev = [CLASSIC_EVENT_ID::default(); 2];
        ev[0].EventGuid = GUID_THREAD;
        ev[0].Type = 36; // CSwitch
        ev[1].EventGuid = GUID_PERFINFO;
        ev[1].Type = 46; // SampledProfile
        let rc = self.set_info(TracePmcEventListInfo, ev.as_ptr().cast(), size_of_val(&ev));
        if rc != 0 {
            return Err(PmcStatus::SessionBusy(format!("Could not set PMC event list: {}", win_err(rc))));
        }
        Ok(())
    }

    /// Set the timer sampled-profile interval (system wide) and remember the old one.
    fn set_profile_interval(&self) {
        let mut cur = TRACE_PROFILE_INTERVAL { Source: 0, Interval: 0 };
        let rc = unsafe {
            TraceQueryInformation(
                CONTROLTRACE_HANDLE::default(),
                TraceSampledProfileIntervalInfo,
                (&mut cur as *mut TRACE_PROFILE_INTERVAL).cast(),
                size_of::<TRACE_PROFILE_INTERVAL>() as u32,
                None,
            )
            .0
        };
        if rc == 0 && cur.Interval != 0 {
            self.prev_interval.set(Some(cur.Interval));
        }
        let want = TRACE_PROFILE_INTERVAL { Source: 0, Interval: PROFILE_INTERVAL_100NS };
        let rc = self.set_info(
            TraceSampledProfileIntervalInfo,
            (&want as *const TRACE_PROFILE_INTERVAL).cast(),
            size_of::<TRACE_PROFILE_INTERVAL>(),
        );
        if rc != 0 {
            log::warn!("could not set sampled profile interval ({}), keeping the default", win_err(rc));
            self.prev_interval.set(None);
        } else {
            log::debug!("pmc: sampled profile interval set to 10 ms (was {:?} x100ns)", self.prev_interval.get());
        }
    }

    /// Enable process/thread (with rundown), cswitch and profile kernel groups.
    pub fn enable_kernel_groups(&self) -> Result<(), PmcStatus> {
        self.set_profile_interval();
        let mut mask = [0u32; 8]; // PERFINFO_GROUPMASK
        mask[0] = KERNEL_FLAGS;
        let rc = self.set_info(TraceSystemTraceEnableFlagsInfo, mask.as_ptr().cast(), size_of_val(&mask));
        if rc == 0 {
            return Ok(());
        }
        log::warn!("TraceSystemTraceEnableFlagsInfo failed ({}), trying ControlTrace(UPDATE)", win_err(rc));
        let mut p = PropsBuf::new(&self.name);
        p.props.EnableFlags = EVENT_TRACE_FLAG(KERNEL_FLAGS);
        let rc = unsafe { ControlTraceW(self.handle, PCWSTR::null(), &mut p.props, EVENT_TRACE_CONTROL_UPDATE).0 };
        if rc != 0 {
            return Err(PmcStatus::Error(format!("Could not enable kernel trace groups: {}", win_err(rc))));
        }
        Ok(())
    }

    /// Stop the session. Makes `ProcessTrace` return once buffers are drained.
    pub fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        if let Some(prev) = self.prev_interval.take() {
            let old = TRACE_PROFILE_INTERVAL { Source: 0, Interval: prev };
            let _ = self.set_info(
                TraceSampledProfileIntervalInfo,
                (&old as *const TRACE_PROFILE_INTERVAL).cast(),
                size_of::<TRACE_PROFILE_INTERVAL>(),
            );
        }
        let mut p = PropsBuf::new(&self.name);
        let rc = unsafe { ControlTraceW(self.handle, PCWSTR::null(), &mut p.props, EVENT_TRACE_CONTROL_STOP).0 };
        if rc != 0 {
            // Fall back to name-based stop.
            stop_by_name(&self.name);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Resolve the counter IDs by name via `TraceQueryInformation(TraceProfileSourceListInfo)`.
fn resolve_counter_ids() -> Result<[u32; 4], PmcStatus> {
    let sources = match query_profile_sources() {
        Ok(s) => s,
        Err(rc) => {
            log::warn!("TraceProfileSourceListInfo failed ({}), using default IDs", win_err(rc));
            return Ok(DEFAULT_IDS);
        }
    };
    if sources.is_empty() {
        return Err(PmcStatus::PmuUnavailable(
            "no PMC profile sources are exposed (hypervisor/VBS likely hides the PMU)".into(),
        ));
    }
    let find = |n: &str| sources.iter().find(|(name, _)| name.eq_ignore_ascii_case(n)).map(|(_, id)| *id);
    let need = |n: &str| {
        find(n).ok_or_else(|| PmcStatus::PmuUnavailable(format!("profile source '{n}' not available on this CPU/hypervisor")))
    };
    let instr = find(WANTED_COUNTERS[2]).map_or_else(|| need(FALLBACK_INSTR), Ok)?;
    let cycles = find(WANTED_COUNTERS[3]).map_or_else(|| need(FALLBACK_CYCLES), Ok)?;
    Ok([need(WANTED_COUNTERS[0])?, need(WANTED_COUNTERS[1])?, instr, cycles])
}

/// (name, id) of every profile source.
pub fn query_profile_sources() -> Result<Vec<(String, u32)>, u32> {
    let mut buf = vec![0u8; 8192];
    for _ in 0..3 {
        let mut ret = 0u32;
        let rc = unsafe {
            TraceQueryInformation(
                CONTROLTRACE_HANDLE::default(),
                TraceProfileSourceListInfo,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                Some(&mut ret),
            )
            .0
        };
        match rc {
            0 => return Ok(parse_profile_sources(&buf[..(ret as usize).min(buf.len())])),
            ERROR_INSUFFICIENT_BUFFER | ERROR_MORE_DATA => buf.resize((ret as usize).max(buf.len() * 2), 0),
            other => return Err(other),
        }
    }
    Err(ERROR_INSUFFICIENT_BUFFER)
}

/// Walk the PROFILE_SOURCE_INFO chain: {NextEntryOffset, Source, Min, Max, u64, WCHAR[]}.
fn parse_profile_sources(buf: &[u8]) -> Vec<(String, u32)> {
    const HDR: usize = 24;
    let rd = |o: usize| u32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + HDR <= buf.len() {
        let next = rd(off) as usize;
        let id = rd(off + 4);
        let end = if next == 0 { buf.len() } else { (off + next).min(buf.len()) };
        let u: Vec<u16> = buf[off + HDR..end]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        out.push((String::from_utf16_lossy(&u), id));
        if next == 0 {
            break;
        }
        off += next;
    }
    out
}

/// Copyable handle used by the flush thread to query the session (never stops it).
pub struct QueryHandle {
    pub handle: CONTROLTRACE_HANDLE,
    pub name: String,
}

impl QueryHandle {
    pub fn events_lost(&self) -> u64 {
        let mut p = PropsBuf::new(&self.name);
        let rc = unsafe { ControlTraceW(self.handle, PCWSTR::null(), &mut p.props, EVENT_TRACE_CONTROL_QUERY).0 };
        if rc == 0 { p.props.EventsLost as u64 } else { 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_source_chain() {
        let mut buf = Vec::new();
        for (i, (id, name)) in [(0u32, "Timer"), (29, "LLCMisses")].iter().enumerate() {
            let desc: Vec<u8> = name.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect();
            let len = (24 + desc.len() + 7) & !7;
            let next = if i == 1 { 0 } else { len as u32 };
            buf.extend(next.to_le_bytes());
            buf.extend(id.to_le_bytes());
            buf.extend([0u8; 16]);
            buf.extend(&desc);
            buf.resize(buf.len() + (len - 24 - desc.len()), 0);
        }
        let v = parse_profile_sources(&buf);
        assert_eq!(v, vec![("Timer".to_string(), 0), ("LLCMisses".to_string(), 29)]);
    }
}
