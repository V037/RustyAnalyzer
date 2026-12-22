use model::{ProcKey, ProcessMem};
use std::collections::HashMap;
use std::time::Instant;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{CloseHandle, STATUS_BUFFER_OVERFLOW, STATUS_BUFFER_TOO_SMALL, STATUS_INFO_LENGTH_MISMATCH};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

const SYSTEM_PROCESS_INFORMATION_CLASS: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(5);

// Field offsets inside SYSTEM_PROCESS_INFORMATION (x64).
const OFF_NEXT: usize = 0;
const OFF_CREATE_TIME: usize = 32;
const OFF_USER_TIME: usize = 40;
const OFF_KERNEL_TIME: usize = 48;
const OFF_IMAGE_LEN: usize = 56;
const OFF_IMAGE_PTR: usize = 64;
const OFF_PID: usize = 80;
const OFF_PAGE_FAULTS: usize = 128;
const OFF_HARD_FAULTS: usize = 16;
const OFF_PEAK_WS: usize = 136;
const OFF_WS: usize = 144;
const OFF_PRIVATE: usize = 200;
const OFF_READ_BYTES: usize = 232;
const MIN_ENTRY: usize = 256;

struct Prev {
    cpu_time: u64,
    faults: u32,
    hard_faults: u32,
    read_bytes: u64,
}

pub struct ProcessSampler {
    prev: HashMap<ProcKey, Prev>,
    prev_at: Option<Instant>,
    paths: HashMap<ProcKey, Option<String>>,
    buf: Vec<u8>,
    self_cpu: f32,
    self_pid: u32,
    /// pid -> (hard faults/s, read bytes/s) from the last sample.
    pressure: HashMap<u32, (f64, f64)>,
}

impl Default for ProcessSampler {
    fn default() -> Self {
        Self::new()
    }
}

fn rd<T: Copy>(b: &[u8], off: usize) -> T {
    debug_assert!(off + size_of::<T>() <= b.len());
    unsafe { std::ptr::read_unaligned(b.as_ptr().add(off) as *const T) }
}

fn query_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

impl ProcessSampler {
    pub fn new() -> Self {
        Self {
            prev: HashMap::new(),
            prev_at: None,
            paths: HashMap::new(),
            buf: vec![0u8; 1 << 20],
            self_cpu: 0.0,
            self_pid: std::process::id(),
            pressure: HashMap::new(),
        }
    }

    pub fn self_cpu_percent(&self) -> f32 {
        self.self_cpu
    }

    /// `(hard_faults_per_sec, read_bytes_per_sec)` of `pid` between the last two `sample` calls
    /// (0, 0 if unknown or on the first sample). Both come from SYSTEM_PROCESS_INFORMATION, so no
    /// handle to the process is needed. Hard faults are page faults that needed disk I/O. The read
    /// figure is the process's I/O read transfer count (file reads incl. cached ones, not only disk).
    pub fn pressure_for(&self, pid: u32) -> (f64, f64) {
        self.pressure.get(&pid).copied().unwrap_or((0.0, 0.0))
    }

    fn fetch(&mut self) -> bool {
        for _ in 0..8 {
            let mut needed = 0u32;
            let st = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_PROCESS_INFORMATION_CLASS,
                    self.buf.as_mut_ptr() as *mut _,
                    self.buf.len() as u32,
                    &mut needed,
                )
            };
            if st.is_ok() {
                return true;
            }
            if st == STATUS_INFO_LENGTH_MISMATCH || st == STATUS_BUFFER_TOO_SMALL || st == STATUS_BUFFER_OVERFLOW {
                let newlen = (needed as usize).max(self.buf.len()) + (256 << 10);
                self.buf.resize(newlen, 0);
            } else {
                log::warn!("NtQuerySystemInformation failed: {:#x}", st.0);
                return false;
            }
        }
        false
    }

    pub fn sample(&mut self) -> Vec<ProcessMem> {
        let now = Instant::now();
        if !self.fetch() {
            return Vec::new();
        }
        let fetch_ms = now.elapsed().as_secs_f64() * 1e3;
        let dt = self.prev_at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        let mut out = Vec::with_capacity(512);
        let mut next_prev = HashMap::with_capacity(self.prev.len() + 16);
        self.pressure.clear();
        let buf = &self.buf;
        let base = buf.as_ptr() as usize;
        let mut off = 0usize;
        let mut self_cpu = self.self_cpu;
        loop {
            if off + MIN_ENTRY > buf.len() {
                break;
            }
            let e = &buf[off..];
            let next: u32 = rd(e, OFF_NEXT);
            let pid = rd::<usize>(e, OFF_PID) as u32;
            let create_time: i64 = rd(e, OFF_CREATE_TIME);
            let user: i64 = rd(e, OFF_USER_TIME);
            let kernel: i64 = rd(e, OFF_KERNEL_TIME);
            let faults: u32 = rd(e, OFF_PAGE_FAULTS);
            let hard_faults: u32 = rd(e, OFF_HARD_FAULTS);
            let read_bytes: u64 = rd(e, OFF_READ_BYTES);
            let key = ProcKey { pid, create_time: create_time.max(0) as u64 };
            let cpu_time = (user.max(0) + kernel.max(0)) as u64;

            let name = match pid {
                0 => "Idle".to_string(),
                4 => "System".to_string(),
                _ => {
                    let len: u16 = rd(e, OFF_IMAGE_LEN);
                    let ptr: usize = rd(e, OFF_IMAGE_PTR);
                    if len > 0 && ptr >= base && ptr + len as usize <= base + buf.len() {
                        let units = unsafe { std::slice::from_raw_parts(ptr as *const u16, len as usize / 2) };
                        String::from_utf16_lossy(units)
                    } else {
                        String::new()
                    }
                }
            };

            let (cpu_percent, fps) = match (self.prev.get(&key), dt > 0.0) {
                (Some(p), true) => {
                    let dcpu = cpu_time.saturating_sub(p.cpu_time) as f64 / 1e7;
                    let df = faults.wrapping_sub(p.faults) as f64;
                    self.pressure.insert(
                        pid,
                        (hard_faults.wrapping_sub(p.hard_faults) as f64 / dt, read_bytes.saturating_sub(p.read_bytes) as f64 / dt),
                    );
                    ((dcpu / dt * 100.0) as f32, df / dt)
                }
                _ => (0.0, 0.0),
            };
            if pid == self.self_pid {
                self_cpu = cpu_percent;
            }
            next_prev.insert(key, Prev { cpu_time, faults, hard_faults, read_bytes });

            let exe_path = if pid == 0 || pid == 4 {
                None
            } else {
                self.paths.entry(key).or_insert_with(|| query_path(pid)).clone()
            };

            out.push(ProcessMem {
                key,
                name,
                exe_path,
                working_set: rd::<usize>(e, OFF_WS) as u64,
                private_bytes: rd::<usize>(e, OFF_PRIVATE) as u64,
                peak_working_set: rd::<usize>(e, OFF_PEAK_WS) as u64,
                page_faults_per_sec: fps,
                cpu_percent,
            });

            if next == 0 {
                break;
            }
            off += next as usize;
        }
        self.self_cpu = self_cpu;
        self.paths.retain(|k, _| next_prev.contains_key(k));
        self.prev = next_prev;
        self.prev_at = Some(now);
        log::debug!("process sampler: NtQuerySystemInformation {fetch_ms:.2} ms, total {:.2} ms", now.elapsed().as_secs_f64() * 1e3);
        out
    }
}
