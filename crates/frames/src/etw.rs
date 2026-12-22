//! Real-time ETW session for present events + `ProcessTrace` consumer.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TrySendError};
use model::PresentMode;
use windows::Win32::Foundation::{GetLastError, WIN32_ERROR};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::core::{GUID, PCWSTR, PWSTR};

use crate::{FrameConfig, PresentEvent, Runtime};

pub const GUID_DXGI: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
pub const GUID_D3D9: GUID = GUID::from_u128(0x783ACA0A_790E_4D7F_8451_AA850511C6B9);
pub const GUID_DXGKRNL: GUID = GUID::from_u128(0x802EC45A_1E99_4B83_9920_87C98277BA9D);
const SESSION_GUID: GUID = GUID::from_u128(0x3c7b_e4d1_52f0_4a9e_8d36_91ab_f2c0_7e42);

const DXGI_PRESENT_START: u16 = 0x2a;
const DXGI_PRESENT_MPO_START: u16 = 0x37;
const D3D9_PRESENT_START: u16 = 0x1;
const KRNL_PRESENT_INFO: u16 = 0xb8;
const KRNL_IFLIP_TRANSITION: u16 = 0x10b;

/// Keyword masks (any-match) per provider, from the TDH manifest dump (`frames-probe --manifest`,
/// Windows 11 26200). Bit 63/62 are manifest channel/reserved bits and are not needed.
/// * DXGI: Present/Start 0x2a and PresentMultiplaneOverlay/Start 0x37 both carry keyword `..02`.
/// * D3D9: Present/Start 0x1 carries keyword `..02`.
/// * DxgKrnl: Present/Info 0xb8 v1 carries `0x4000000008000001`, IndependentFlipTransition 0x10b
///   carries `0x4000000000000001`; the common bit 0x1 covers both (the EVENT_ID filter then drops
///   every other event that shares bit 0x1 inside the provider).
const KW_DXGI: u64 = 0x2;
const KW_D3D9: u64 = 0x2;
const KW_DXGKRNL: u64 = 0x1;
/// TRACE_LEVEL_INFORMATION. All used manifest events declare level 0 (always logged).
const LEVEL_INFO: u8 = 4;

const FLAG_32BIT: u16 = 0x20;
const FLAG_64BIT: u16 = 0x40;
const ERROR_ALREADY_EXISTS: u32 = 183;
const ERROR_ACCESS_DENIED: u32 = 5;
const FLUSH_MS: u64 = 100;
const CHANNEL_CAP: usize = 64;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn win_err(code: u32) -> String {
    format!(
        "{} (Win32 error {code})",
        windows::core::Error::from(WIN32_ERROR(code).to_hresult())
            .message()
            .trim()
    )
}

#[repr(C)]
struct PropsBuf {
    props: EVENT_TRACE_PROPERTIES,
    name: [u16; 128],
}

impl PropsBuf {
    fn new(name: &str) -> Box<PropsBuf> {
        // SAFETY: plain-old-data, all-zero is valid.
        let mut b: Box<PropsBuf> = Box::new(unsafe { std::mem::zeroed() });
        b.props.Wnode.BufferSize = size_of::<PropsBuf>() as u32;
        b.props.LoggerNameOffset = std::mem::offset_of!(PropsBuf, name) as u32;
        let w = wide(name);
        let n = w.len().min(127);
        b.name[..n].copy_from_slice(&w[..n]);
        b
    }
}

fn stop_by_name(name: &str) -> u32 {
    let mut p = PropsBuf::new(name);
    let w = wide(name);
    unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE::default(),
            PCWSTR(w.as_ptr()),
            &mut p.props,
            EVENT_TRACE_CONTROL_STOP,
        )
        .0
    }
}

struct Shared {
    batch: Mutex<Vec<PresentEvent>>,
    /// Last IndependentFlipTransition state seen (system wide, not attributable to a pid).
    iflip: AtomicBool,
    dropped: AtomicU64,
    /// Events delivered to the callback / kept as present events (debug log every 10 s).
    seen: AtomicU64,
    kept: AtomicU64,
}

fn rd_u32(d: &[u8], off: usize) -> Option<u32> {
    d.get(off..off + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}

fn handle_record(sh: &Shared, rec: &EVENT_RECORD) {
    sh.seen.fetch_add(1, Ordering::Relaxed);
    let h = &rec.EventHeader;
    let id = h.EventDescriptor.Id;
    let data: &[u8] = if rec.UserData.is_null() {
        &[]
    } else {
        unsafe {
            std::slice::from_raw_parts(rec.UserData as *const u8, rec.UserDataLength as usize)
        }
    };
    let p = if h.Flags & FLAG_32BIT != 0 && h.Flags & FLAG_64BIT == 0 {
        4
    } else {
        8
    };
    let mut ev = PresentEvent {
        pid: h.ProcessId,
        tid: h.ThreadId,
        qpc: h.TimeStamp,
        sync_interval: None,
        mode: PresentMode::Unknown,
        runtime: Runtime::Other,
    };
    if h.ProviderId == GUID_DXGI {
        if id != DXGI_PRESENT_START && id != DXGI_PRESENT_MPO_START {
            return;
        }
        ev.runtime = Runtime::Dxgi;
        // pSwapChain(ptr) Flags(u32) SyncInterval(u32)
        ev.sync_interval = rd_u32(data, p + 4);
    } else if h.ProviderId == GUID_D3D9 {
        if id != D3D9_PRESENT_START {
            return;
        }
        ev.runtime = Runtime::D3d9;
    } else if h.ProviderId == GUID_DXGKRNL {
        match id {
            KRNL_IFLIP_TRANSITION => {
                if let Some(entering) = rd_u32(data, 0) {
                    sh.iflip.store(entering != 0, Ordering::Relaxed);
                }
                return;
            }
            KRNL_PRESENT_INFO => {
                // Layout is only known for v1: hContext u32, hWindow ptr, VidPnSourceId u32,
                // FlipInterval u32, Flags u32.
                if h.EventDescriptor.Version == 1 {
                    if let Some(fi) = rd_u32(data, 8 + p).filter(|&v| v <= 4) {
                        ev.sync_interval = Some(fi);
                    }
                    if let Some(flags) = rd_u32(data, 12 + p) {
                        let blt = flags & 1 != 0 || flags & (1 << 16) != 0;
                        let flip = flags & 4 != 0;
                        ev.mode = if blt {
                            PresentMode::Composed
                        } else if flip && sh.iflip.load(Ordering::Relaxed) {
                            PresentMode::IndependentFlip
                        } else {
                            PresentMode::Unknown
                        };
                    }
                }
            }
            _ => return,
        }
    } else {
        return;
    }
    sh.kept.fetch_add(1, Ordering::Relaxed);
    sh.batch.lock().unwrap_or_else(|e| e.into_inner()).push(ev);
}

unsafe extern "system" fn event_callback(rec: *mut EVENT_RECORD) {
    // SAFETY: ETW passes a valid record; UserContext is the `Shared` kept alive by FrameSession
    // until ProcessTrace returned.
    let Some(rec) = (unsafe { rec.as_ref() }) else {
        return;
    };
    if rec.UserContext.is_null() {
        return;
    }
    let sh = unsafe { &*(rec.UserContext as *const Shared) };
    let _ = catch_unwind(AssertUnwindSafe(|| handle_record(sh, rec)));
}

/// Enable one provider with an event-id allow list.
fn enable(handle: CONTROLTRACE_HANDLE, guid: &GUID, keywords: u64, ids: &[u16]) -> u32 {
    // EVENT_FILTER_EVENT_ID: u8 FilterIn, u8 Reserved, u16 Count, u16 Events[Count].
    let mut f: Vec<u16> = vec![1, ids.len() as u16];
    f.extend_from_slice(ids);
    let mut desc = EVENT_FILTER_DESCRIPTOR {
        Ptr: f.as_ptr() as u64,
        Size: (f.len() * 2) as u32,
        Type: EVENT_FILTER_TYPE_EVENT_ID,
    };
    let params = ENABLE_TRACE_PARAMETERS {
        Version: ENABLE_TRACE_PARAMETERS_VERSION_2,
        EnableFilterDesc: &mut desc,
        FilterDescCount: 1,
        ..Default::default()
    };
    unsafe {
        EnableTraceEx2(
            handle,
            guid,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
            LEVEL_INFO,
            keywords,
            0,
            0,
            Some(&params),
        )
        .0
    }
}

pub struct FrameSession {
    handle: CONTROLTRACE_HANDLE,
    name: String,
    trace: PROCESSTRACE_HANDLE,
    shared: Arc<Shared>,
    stop_flag: Arc<AtomicBool>,
    consumer: Option<JoinHandle<u32>>,
    flusher: Option<JoinHandle<()>>,
    _logger_name: Vec<u16>,
}

impl FrameSession {
    /// Starts a real-time ETW session (stops a stale one with the same name first), enables
    /// DXGI, D3D9 and DxgKrnl present-related events, spawns the ProcessTrace thread.
    pub fn start(cfg: FrameConfig) -> Result<(FrameSession, Receiver<Vec<PresentEvent>>), String> {
        let name = cfg.session_name;
        let mut handle = CONTROLTRACE_HANDLE::default();
        let mut attempt = 0;
        loop {
            let mut p = PropsBuf::new(&name);
            p.props.Wnode.Guid = SESSION_GUID;
            p.props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            p.props.Wnode.ClientContext = 1; // QPC timestamps
            p.props.BufferSize = 64; // KB
            p.props.MinimumBuffers = 8;
            p.props.MaximumBuffers = 64;
            p.props.FlushTimer = 1;
            p.props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
            let w = wide(&name);
            let rc = unsafe { StartTraceW(&mut handle, PCWSTR(w.as_ptr()), &mut p.props) }.0;
            match rc {
                0 => break,
                ERROR_ACCESS_DENIED => {
                    return Err("frame capture needs administrator rights (or Performance Log Users membership)".into());
                }
                ERROR_ALREADY_EXISTS if attempt == 0 => {
                    log::warn!("stale ETW session '{name}' found, stopping it");
                    stop_by_name(&name);
                    attempt += 1;
                }
                _ => return Err(format!("StartTrace('{name}') failed: {}", win_err(rc))),
            }
        }
        let fail = |msg: String| {
            stop_by_name(&name);
            msg
        };

        let mut ok = 0;
        let sets: [(&GUID, u64, &[u16], &str); 3] = [
            (
                &GUID_DXGI,
                KW_DXGI,
                &[DXGI_PRESENT_START, DXGI_PRESENT_MPO_START],
                "DXGI",
            ),
            (&GUID_D3D9, KW_D3D9, &[D3D9_PRESENT_START], "D3D9"),
            (
                &GUID_DXGKRNL,
                KW_DXGKRNL,
                &[KRNL_PRESENT_INFO, KRNL_IFLIP_TRANSITION],
                "DxgKrnl",
            ),
        ];
        for (g, kw, ids, label) in sets {
            let rc = enable(handle, g, kw, ids);
            if rc == 0 {
                ok += 1;
            } else {
                log::warn!("enabling {label} provider failed: {}", win_err(rc));
            }
        }
        if ok == 0 {
            return Err(fail("could not enable any present provider".into()));
        }

        let shared = Arc::new(Shared {
            batch: Mutex::new(Vec::with_capacity(1024)),
            iflip: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            seen: AtomicU64::new(0),
            kept: AtomicU64::new(0),
        });
        let mut logger_name = wide(&name);
        let open = |ln: &mut Vec<u16>, mode: u32| {
            let mut lf = EVENT_TRACE_LOGFILEW {
                LoggerName: PWSTR(ln.as_mut_ptr()),
                Context: Arc::as_ptr(&shared) as *mut std::ffi::c_void,
                ..Default::default()
            };
            lf.Anonymous1.ProcessTraceMode = mode;
            lf.Anonymous2.EventRecordCallback = Some(event_callback);
            unsafe { OpenTraceW(&mut lf) }
        };
        let base = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        let mut trace = open(&mut logger_name, base | PROCESS_TRACE_MODE_RAW_TIMESTAMP);
        if trace.Value == u64::MAX {
            return Err(fail(format!(
                "OpenTrace failed (Win32 error {})",
                unsafe { GetLastError() }.0
            )));
        }
        let consumer = std::thread::Builder::new()
            .name("frames-etw-consumer".into())
            .spawn(move || unsafe { ProcessTrace(&[trace], None, None).0 })
            .map_err(|e| {
                unsafe {
                    let _ = CloseTrace(trace);
                }
                fail(format!("cannot spawn ETW consumer thread: {e}"))
            })?;
        let _ = &mut trace;

        let (tx, rx) = crossbeam_channel::bounded::<Vec<PresentEvent>>(CHANNEL_CAP);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let flusher = {
            let (sh, stop) = (shared.clone(), stop_flag.clone());
            std::thread::Builder::new()
                .name("frames-flush".into())
                .spawn(move || flush_loop(sh, tx, stop))
                .map_err(|e| format!("cannot spawn flush thread: {e}"))?
        };
        Ok((
            FrameSession {
                handle,
                name,
                trace,
                shared,
                stop_flag,
                consumer: Some(consumer),
                flusher: Some(flusher),
                _logger_name: logger_name,
            },
            rx,
        ))
    }

    /// ETW-reported lost events (buffers overrun) plus events dropped because the channel was full.
    pub fn events_lost(&self) -> u64 {
        let mut p = PropsBuf::new(&self.name);
        let rc = unsafe {
            ControlTraceW(
                self.handle,
                PCWSTR::null(),
                &mut p.props,
                EVENT_TRACE_CONTROL_QUERY,
            )
            .0
        };
        let etw = if rc == 0 {
            p.props.EventsLost as u64 + p.props.RealTimeBuffersLost as u64
        } else {
            0
        };
        etw + self.shared.dropped.load(Ordering::Relaxed)
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(c) = self.consumer.take() {
            let mut p = PropsBuf::new(&self.name);
            let rc = unsafe {
                ControlTraceW(
                    self.handle,
                    PCWSTR::null(),
                    &mut p.props,
                    EVENT_TRACE_CONTROL_STOP,
                )
                .0
            };
            if rc != 0 {
                stop_by_name(&self.name);
            }
            let _ = c.join();
            unsafe {
                let _ = CloseTrace(self.trace);
            }
        }
        if let Some(f) = self.flusher.take() {
            let _ = f.join();
        }
    }
}

impl Drop for FrameSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn flush_loop(sh: Arc<Shared>, tx: Sender<Vec<PresentEvent>>, stop: Arc<AtomicBool>) {
    let mut last_log = std::time::Instant::now();
    let (mut last_seen, mut last_kept) = (0u64, 0u64);
    loop {
        std::thread::sleep(Duration::from_millis(FLUSH_MS));
        if last_log.elapsed() >= Duration::from_secs(10) {
            let secs = last_log.elapsed().as_secs_f64();
            let (seen, kept) = (
                sh.seen.load(Ordering::Relaxed),
                sh.kept.load(Ordering::Relaxed),
            );
            log::debug!(
                "frames ETW: {:.0} events/s delivered, {:.0}/s kept as presents, {} dropped",
                (seen - last_seen) as f64 / secs,
                (kept - last_kept) as f64 / secs,
                sh.dropped.load(Ordering::Relaxed)
            );
            (last_seen, last_kept, last_log) = (seen, kept, std::time::Instant::now());
        }
        let batch = std::mem::take(&mut *sh.batch.lock().unwrap_or_else(|e| e.into_inner()));
        if !batch.is_empty() {
            let n = batch.len() as u64;
            match tx.try_send(batch) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    sh.dropped.fetch_add(n, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
    }
}
