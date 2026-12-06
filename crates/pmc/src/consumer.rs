//! `ProcessTrace` consumer: callback, event parsing and OS-backed resolver.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use model::{PmcStatus, ProcKey};
use windows::Win32::Foundation::{CloseHandle, GetLastError};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::Win32::System::Threading::{
    GetProcessIdOfThread, GetProcessTimes, OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION,
    THREAD_QUERY_LIMITED_INFORMATION,
};
use windows::core::PWSTR;

use crate::attrib::{Attributor, COUNTER_COUNT, RawCounters, Resolver};
use crate::session::wide;
use crate::{GUID_PERFINFO, GUID_PROCESS, GUID_THREAD};

const EVENT_HEADER_FLAG_32_BIT_HEADER: u16 = 0x20;
const EVENT_HEADER_FLAG_64_BIT_HEADER: u16 = 0x40;

/// State shared between the ETW callback thread, the flusher and the self-test.
pub struct Shared {
    pub state: Mutex<State>,
}

pub struct State {
    pub attr: Attributor,
    pub resolver: OsResolver,
    /// CSwitch / SampledProfile events seen (with or without PMC data).
    pub sched_events: u64,
    /// ... of which carried the PMC extended data item.
    pub pmc_events: u64,
}

impl Shared {
    pub fn new() -> Arc<Shared> {
        Arc::new(Shared {
            state: Mutex::new(State {
                attr: Attributor::new(),
                resolver: OsResolver,
                sched_events: 0,
                pmc_events: 0,
            }),
        })
    }
}

/// Resolves unknown threads and process create times through the Win32 API.
pub struct OsResolver;

impl Resolver for OsResolver {
    fn pid_of_tid(&mut self, tid: u32) -> Option<u32> {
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
    if guid == GUID_THREAD {
        match op {
            // Thread Start / End / DCStart / DCEnd: ProcessId u32 @0, TThreadId u32 @4.
            1 | 3 => {
                if let (Some(pid), Some(tid)) = (rd_u32(data, 0), rd_u32(data, 4)) {
                    st.attr.thread_start(tid, pid);
                }
            }
            2 | 4 => {
                if let Some(tid) = rd_u32(data, 4) {
                    st.attr.thread_end(tid);
                }
            }
            // CSwitch: NewThreadId u32 @0, OldThreadId u32 @4.
            36 => {
                st.sched_events += 1;
                if let (Some(old), Some(raw)) = (rd_u32(data, 4), unsafe { pmc_counters(rec) }) {
                    st.pmc_events += 1;
                    st.attr.on_cswitch(cpu, old, &raw, &mut st.resolver);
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
        if trace.Value == u64::MAX {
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
