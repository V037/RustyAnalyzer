//! Handle-free tid -> pid and process create-time lookup from `SYSTEM_PROCESS_INFORMATION`
//! (`NtQuerySystemInformation(SystemProcessInformation)`), the same data Task Manager uses.
//! Opening thread/process handles to resolve identities is only a fallback.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{STATUS_BUFFER_OVERFLOW, STATUS_BUFFER_TOO_SMALL, STATUS_INFO_LENGTH_MISMATCH};

const CLASS_PROCESS_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(5);

// x64 layout of SYSTEM_PROCESS_INFORMATION / SYSTEM_THREAD_INFORMATION.
const OFF_NEXT: usize = 0;
const OFF_NTHREADS: usize = 4;
const OFF_CREATE_TIME: usize = 32;
const OFF_PID: usize = 80;
const PROC_HDR: usize = 256;
const THREAD_SIZE: usize = 80;
const THR_OFF_PID: usize = 40;
const THR_OFF_TID: usize = 48;

fn rd_u32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()))
}
fn rd_u64(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap()))
}

/// Parse a SYSTEM_PROCESS_INFORMATION buffer into tid -> pid and pid -> create time (FILETIME).
pub fn parse(buf: &[u8], tid_pid: &mut HashMap<u32, u32>, create: &mut HashMap<u32, u64>) {
    let mut off = 0usize;
    while off + PROC_HDR <= buf.len() {
        let e = &buf[off..];
        let next = rd_u32(e, OFF_NEXT).unwrap_or(0) as usize;
        let n = rd_u32(e, OFF_NTHREADS).unwrap_or(0) as usize;
        let pid = rd_u64(e, OFF_PID).unwrap_or(0) as u32;
        let ct = rd_u64(e, OFF_CREATE_TIME).unwrap_or(0);
        create.insert(pid, ct);
        for i in 0..n {
            let t = PROC_HDR + i * THREAD_SIZE;
            let (Some(p), Some(tid)) = (rd_u64(e, t + THR_OFF_PID), rd_u64(e, t + THR_OFF_TID)) else { break };
            tid_pid.insert(tid as u32, p as u32);
        }
        if next == 0 {
            break;
        }
        off += next;
    }
}

#[derive(Default)]
pub struct ProcSnapshot {
    buf: Vec<u8>,
    pub tid_pid: HashMap<u32, u32>,
    pub create: HashMap<u32, u64>,
    taken: Option<Instant>,
    /// At least one snapshot succeeded (so absence of an id means "not running").
    pub ever_ok: bool,
}

impl ProcSnapshot {
    /// Age of the current snapshot (None if never taken).
    pub fn age(&self) -> Option<Duration> {
        self.taken.map(|t| t.elapsed())
    }

    /// Re-read the process list unless the current snapshot is younger than `min_age`.
    /// Returns true if a new snapshot was taken.
    pub fn refresh(&mut self, min_age: Duration) -> bool {
        if self.age().is_some_and(|a| a < min_age) {
            return false;
        }
        self.taken = Some(Instant::now()); // also throttles failing calls
        if self.buf.is_empty() {
            self.buf = vec![0u8; 1 << 20];
        }
        for _ in 0..6 {
            let mut needed = 0u32;
            let st = unsafe {
                NtQuerySystemInformation(CLASS_PROCESS_INFORMATION, self.buf.as_mut_ptr().cast(), self.buf.len() as u32, &mut needed)
            };
            if st.is_ok() {
                self.tid_pid.clear();
                self.create.clear();
                parse(&self.buf, &mut self.tid_pid, &mut self.create);
                self.ever_ok = true;
                return true;
            }
            if st == STATUS_INFO_LENGTH_MISMATCH || st == STATUS_BUFFER_TOO_SMALL || st == STATUS_BUFFER_OVERFLOW {
                let n = (needed as usize).max(self.buf.len()) + (256 << 10);
                self.buf.resize(n, 0);
            } else {
                log::debug!("pmc: NtQuerySystemInformation failed: {:#x}", st.0);
                return false;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_two_processes() {
        let mut buf = vec![0u8; 2 * (PROC_HDR + 2 * THREAD_SIZE)];
        let mut put = |o: usize, v: u64, n: usize| buf[o..o + n].copy_from_slice(&v.to_le_bytes()[..n]);
        let sz = PROC_HDR + 2 * THREAD_SIZE;
        put(OFF_NEXT, sz as u64, 4);
        put(OFF_NTHREADS, 2, 4);
        put(OFF_CREATE_TIME, 777, 8);
        put(OFF_PID, 100, 8);
        for (i, tid) in [11u64, 12].iter().enumerate() {
            put(PROC_HDR + i * THREAD_SIZE + THR_OFF_PID, 100, 8);
            put(PROC_HDR + i * THREAD_SIZE + THR_OFF_TID, *tid, 8);
        }
        put(sz + OFF_NTHREADS, 1, 4);
        put(sz + OFF_CREATE_TIME, 888, 8);
        put(sz + OFF_PID, 200, 8);
        put(sz + PROC_HDR + THR_OFF_PID, 200, 8);
        put(sz + PROC_HDR + THR_OFF_TID, 21, 8);
        let (mut t, mut c) = (HashMap::new(), HashMap::new());
        parse(&buf, &mut t, &mut c);
        assert_eq!(t.get(&12), Some(&100));
        assert_eq!(t.get(&21), Some(&200));
        assert_eq!(c.get(&200), Some(&888));
        assert_eq!(c.get(&100), Some(&777));
    }
}
