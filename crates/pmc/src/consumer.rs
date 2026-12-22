//! `ProcessTrace` consumer: callback, event parsing and OS-backed resolver.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use model::{PmcStatus, ProcKey};
use windows::Win32::Foundation::{CloseHandle, GetLastError};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::Win32::System::Threading::{
    GetProcessIdOfThread, GetProcessTimes, OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION,
    THREAD_QUERY_LIMITED_INFORMATION,
};
use windows::core::PWSTR;

use crate::attrib::{Attributor, COUNTER_COUNT, RawCounters, Resolver, TargetThreads};
use crate::snapshot::ProcSnapshot;
use crate::session::wide;
use crate::{GUID_PERFINFO, GUID_PROCESS, GUID_THREAD};

const EVENT_HEADER_FLAG_32_BIT_HEADER: u16 = 0x20;
const EVENT_HEADER_FLAG_64_BIT_HEADER: u16 = 0x40;

/// State shared between the ETW callback thread, the flusher and the self-test.
pub struct Shared {
    pub state: Mutex<State>,
    /// Target pid for per-thread attribution (0 = none). Written by the API, read per event.
    pub target: AtomicU32,
    /// Event timestamps are raw QPC ticks (true) or FILETIME 100 ns units (false).
    pub raw_ts: AtomicBool,
    /// Latest flush results for the target.
    pub out: Mutex<Out>,
}

#[derive(Default)]
pub struct Out {
    pub target_threads: Option<TargetThreads>,
    pub total_busy: Option<f32>,
}

pub struct State {
    pub attr: Attributor,
    pub resolver: OsResolver,
    /// CSwitch / SampledProfile events seen (with or without PMC data).
    pub sched_events: u64,
    /// ... of which carried the PMC extended data item.
    pub pmc_events: u64,
    /// Every event delivered to the callback (process/thread/rundown included); debug log only.
    pub total_events: u64,
}

impl Shared {
    pub fn new() -> Arc<Shared> {
        Arc::new(Shared {
            state: Mutex::new(State {
                attr: Attributor::new(),
                resolver: OsResolver::default(),
                sched_events: 0,
                pmc_events: 0,
                total_events: 0,
            }),
            target: AtomicU32::new(0),
            raw_ts: AtomicBool::new(false),
            out: Mutex::new(Out::default()),
        })
    }
}

/// Resolves unknown threads and process create times.
///
/// Primary source is a throttled `SYSTEM_PROCESS_INFORMATION` snapshot (no handles). Only if that
/// does not know the id (very young process/thread) or is unavailable do we open a handle, and
/// then never with more than `*_QUERY_LIMITED_INFORMATION`.
#[derive(Default)]
pub struct OsResolver {
    snap: ProcSnapshot,
}

/// Minimum age before the snapshot is refreshed for a thread / process lookup miss.
const TID_REFRESH: Duration = Duration::from_secs(1);
const PROC_REFRESH: Duration = Duration::from_millis(250);

impl OsResolver {
    /// A process (re)started: its cached create time is stale.
    pub fn forget_pid(&mut self, pid: u32) {
        self.snap.create.remove(&pid);
    }
}

impl Resolver for OsResolver {
    fn pid_of_tid(&mut self, tid: u32) -> Option<u32> {
        if let Some(p) = self.snap.tid_pid.get(&tid) {
            return Some(*p);
        }
        self.snap.refresh(TID_REFRESH);
        if let Some(p) = self.snap.tid_pid.get(&tid) {
            return Some(*p);
        }
        if self.snap.ever_ok {
            // Snapshot works and does not list it: the thread is gone (or younger than the
            // throttle; its Thread Start event will register it).
            return None;
        }
        unsafe {
            let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, tid).ok()?;
            let pid = GetProcessIdOfThread(h);
            let _ = CloseHandle(h);
            (pid != 0).then_some(pid)
        }
    }

    fn proc_key(&mut self, pid: u32) -> ProcKey {
        let mut key = ProcKey { pid, create_time: 0 };
        if pid == 0 {
            return key;
        }
        if !self.snap.create.contains_key(&pid) {
            self.snap.refresh(PROC_REFRESH);
        }
        if let Some(c) = self.snap.create.get(&pid) {
            key.create_time = *c;
            return key;
        }
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let (mut c, mut e, mut k, mut u) = Default::default();
                if GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok() {
                    key.create_time = ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64;
                }
                let _ = CloseHandle(h);
            }
        }
        key
    }
}

/// UTF-16LE NUL-terminated string at `off`; None if empty, unterminated within `data` or implausible.
pub(crate) fn rd_wstr(data: &[u8], off: usize) -> Option<String> {
    let bytes = data.get(off..)?;
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    // Must have hit the terminator (not run off the end) to be trusted.
    if units.is_empty() || (units.len() + 1) * 2 > bytes.len() {
        return None;
    }
    let s = String::from_utf16(&units).ok()?;
    (!s.chars().any(|c| c.is_control()) && s.chars().count() <= 64).then_some(s)
}

/// Offset of `ThreadName` in Thread Start/DCStart (v4) events: ProcessId, TThreadId, 7 pointers
/// (stack base/limit x2, start addr, Win32 start addr, TEB), SubProcessTag u32, 4 x u8.
pub(crate) fn thread_name_offset(ptr_size: usize) -> usize {
    8 + 7 * ptr_size + 4 + 4
}

fn rd_u32(data: &[u8], off: usize) -> Option<u32> {
    data.get(off..off + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}

/// Find the PMC counter extended data item. Returns the counters in configured order.
unsafe fn pmc_counters(rec: &EVENT_RECORD) -> Option<RawCounters> {
    if rec.ExtendedData.is_null() {
        return None;
    }
    let items = unsafe { std::slice::from_raw_parts(rec.ExtendedData, rec.ExtendedDataCount as usize) };
    let item = items.iter().find(|i| i.ExtType as u32 == EVENT_HEADER_EXT_TYPE_PMC_COUNTERS)?;
    if (item.DataSize as usize) < COUNTER_COUNT * 8 || item.DataPtr == 0 {
        return None;
    }
    let p = item.DataPtr as *const u64;
    let mut out = [0u64; COUNTER_COUNT];
    for (i, o) in out.iter_mut().enumerate() {
        *o = unsafe { p.add(i).read_unaligned() };
    }
    Some(out)
}

fn handle_record(shared: &Shared, rec: &EVENT_RECORD) {
    let guid = rec.EventHeader.ProviderId;
    let op = rec.EventHeader.EventDescriptor.Opcode;
    let data: &[u8] = if rec.UserData.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(rec.UserData as *const u8, rec.UserDataLength as usize) }
    };
    let ptr_size = if rec.EventHeader.Flags & EVENT_HEADER_FLAG_32_BIT_HEADER != 0
        && rec.EventHeader.Flags & EVENT_HEADER_FLAG_64_BIT_HEADER == 0
    {
        4
    } else {
        8
    };
    let cpu = unsafe { rec.BufferContext.Anonymous.ProcessorIndex } as usize;

    let mut guard = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    let st = &mut *guard;
    st.total_events += 1;
    let t = shared.target.load(Ordering::Relaxed);
    st.attr.set_target((t != 0).then_some(t));
    if guid == GUID_THREAD {
        match op {
            // Thread Start / End / DCStart / DCEnd: ProcessId u32 @0, TThreadId u32 @4.
            1 | 3 => {
                if let (Some(pid), Some(tid)) = (rd_u32(data, 0), rd_u32(data, 4)) {
                    st.attr.thread_start(tid, pid);
                    if let Some(n) = rd_wstr(data, thread_name_offset(ptr_size)) {
                        st.attr.thread_name(tid, &n);
                    }
                }
            }
            // Thread SetName: ProcessId u32 @0, ThreadId u32 @4, ThreadName (UTF-16) @8.
            72 => {
                if let (Some(pid), Some(tid)) = (rd_u32(data, 0), rd_u32(data, 4)) {
                    st.attr.thread_start(tid, pid);
                    if let Some(n) = rd_wstr(data, 8) {
                        st.attr.thread_name(tid, &n);
                    }
                }
            }
            2 | 4 => {
                if let Some(tid) = rd_u32(data, 4) {
                    st.attr.thread_end(tid);
                }
            }
            // CSwitch (v2+): NewThreadId u32 @0, OldThreadId u32 @4, NewThreadPriority i8 @8,
            // OldThreadPriority i8 @9, PreviousCState u8 @10, SpareByte i8 @11, OldThreadWaitReason i8 @12.
            36 => {
                st.sched_events += 1;
                if let (Some(new), Some(old)) = (rd_u32(data, 0), rd_u32(data, 4)) {
                    let raw = unsafe { pmc_counters(rec) };
                    if raw.is_some() {
                        st.pmc_events += 1;
                    }
                    let ts = rec.EventHeader.TimeStamp.max(0) as u64;
                    let wait = data.get(12).map_or(-1, |b| *b as i8);
                    st.attr.on_cswitch_wait(cpu, new, old, ts, wait, raw.as_ref(), &mut st.resolver);
                }
            }
            _ => {}
        }
    } else if guid == GUID_PERFINFO {
        // SampledProfile: InstructionPointer (pointer sized) then ThreadId u32.
        if op == 46 {
            st.sched_events += 1;
            if let (Some(tid), Some(raw)) = (rd_u32(data, ptr_size), unsafe { pmc_counters(rec) }) {
                st.pmc_events += 1;
                st.attr.on_profile(cpu, tid, &raw, &mut st.resolver);
            }
        }
    } else if guid == GUID_PROCESS {
        // Process_V3: UniqueProcessKey (pointer) then ProcessId u32. The MOF has no create time,
        // so the key is resolved lazily with GetProcessTimes.
        match op {
            1 | 3 => {
                if let Some(pid) = rd_u32(data, ptr_size) {
                    st.attr.process_start(pid);
                    st.resolver.forget_pid(pid);
                }
            }
            2 | 4 => {
                if let Some(pid) = rd_u32(data, ptr_size) {
                    st.attr.process_end(pid);
                }
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn event_callback(rec: *mut EVENT_RECORD) {
    // SAFETY: ETW passes a valid record; UserContext is the `Shared` we registered, kept alive
    // by `Consumer` until after ProcessTrace returned.
    let Some(rec) = (unsafe { rec.as_ref() }) else { return };
    if rec.UserContext.is_null() {
        return;
    }
    let shared = unsafe { &*(rec.UserContext as *const Shared) };
    // Never unwind across the FFI boundary.
    let _ = catch_unwind(AssertUnwindSafe(|| handle_record(shared, rec)));
}

fn qpc_frequency() -> u64 {
    let mut f = 0i64;
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
    }
    if f > 0 { f as u64 } else { 10_000_000 }
}

/// Owns the `ProcessTrace` worker thread.
pub struct Consumer {
    thread: Option<JoinHandle<u32>>,
    trace: PROCESSTRACE_HANDLE,
    _name: Vec<u16>,
    _shared: Arc<Shared>,
}

impl Consumer {
    pub fn open(session_name: &str, shared: Arc<Shared>) -> Result<Consumer, PmcStatus> {
        let mut name = wide(session_name);
        let open = |name: &mut Vec<u16>, mode: u32| {
            let mut lf = EVENT_TRACE_LOGFILEW {
                LoggerName: PWSTR(name.as_mut_ptr()),
                Context: Arc::as_ptr(&shared) as *mut std::ffi::c_void,
                ..Default::default()
            };
            lf.Anonymous1.ProcessTraceMode = mode;
            lf.Anonymous2.EventRecordCallback = Some(event_callback);
            unsafe { OpenTraceW(&mut lf) }
        };
        let base = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        // We never read event timestamps; raw QPC stamps skip the per-event FILETIME conversion.
        // Fall back to the plain mode if the flag is rejected.
        let mut trace = open(&mut name, base | PROCESS_TRACE_MODE_RAW_TIMESTAMP);
        let mut trace_raw = true;
        if trace.Value == u64::MAX {
            trace_raw = false;
            log::debug!("OpenTrace with RAW_TIMESTAMP failed, retrying without");
            trace = open(&mut name, base);
        }
        if trace.Value == u64::MAX {
            let err = unsafe { GetLastError() };
            return Err(if err.0 == 5 {
                PmcStatus::NeedsAdmin
            } else {
                PmcStatus::Error(format!("OpenTrace failed (Win32 error {})", err.0))
            });
        }
        shared.raw_ts.store(trace_raw, Ordering::Relaxed);
        {
            let hz = if trace_raw { qpc_frequency() } else { 10_000_000 };
            shared.state.lock().unwrap_or_else(|e| e.into_inner()).attr.set_tick_freq(hz);
        }
        let t = std::thread::Builder::new()
            .name("pmc-etw-consumer".into())
            .spawn(move || unsafe { ProcessTrace(&[trace], None, None).0 })
            .map_err(|e| {
                unsafe {
                    let _ = CloseTrace(trace);
                }
                PmcStatus::Error(format!("cannot spawn ETW consumer thread: {e}"))
            })?;
        Ok(Consumer { thread: Some(t), trace, _name: name, _shared: shared })
    }

    /// Join the worker (call after the session was stopped) and close the trace handle.
    pub fn close(&mut self) {
        if let Some(t) = self.thread.take() {
            match t.join() {
                Ok(rc) if rc != 0 => log::debug!("ProcessTrace returned {rc}"),
                Err(_) => log::warn!("ETW consumer thread panicked"),
                _ => {}
            }
            unsafe {
                let _ = CloseTrace(self.trace);
            }
        }
    }
}

impl Drop for Consumer {
    fn drop(&mut self) {
        // The session must already be stopped, otherwise join would block; PmcSession guarantees it.
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u8> {
        s.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect()
    }

    #[test]
    fn parses_thread_name() {
        let mut d = vec![0u8; thread_name_offset(8)];
        d.extend(w("RenderThread"));
        assert_eq!(rd_wstr(&d, thread_name_offset(8)).as_deref(), Some("RenderThread"));
        assert_eq!(thread_name_offset(8), 72);
        assert_eq!(thread_name_offset(4), 44);
    }

    #[test]
    fn rejects_missing_or_garbage_name() {
        let d = vec![0u8; 80];
        assert_eq!(rd_wstr(&d, 72), None); // empty
        assert_eq!(rd_wstr(&d, 200), None); // beyond the record
        assert_eq!(rd_wstr(&[b'a', 0, b'b', 0], 0), None); // unterminated
        assert_eq!(rd_wstr(&w("a\u{1}b"), 0), None); // control char
    }
}
