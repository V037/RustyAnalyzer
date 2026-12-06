//! Pointer-chase buffers: a single random cycle (Sattolo) over 128 B-strided nodes.

use crate::timer::{rdtsc_end, rdtsc_start};
use core::ffi::c_void;
use std::hint::black_box;
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualLock,
};

/// One node per 128 B so the adjacent-line prefetcher never helps.
pub const NODE_STRIDE: usize = 128;

/// Page-aligned VirtualAlloc'd region (4 KiB pages), freed on drop.
pub struct Buf {
    ptr: *mut u8,
    bytes: usize,
}
unsafe impl Send for Buf {}
unsafe impl Sync for Buf {}

impl Buf {
    pub fn new(bytes: usize) -> Result<Buf, String> {
        let p = unsafe { VirtualAlloc(None, bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        if p.is_null() {
            return Err(format!("VirtualAlloc({} MiB) failed", bytes >> 20));
        }
        Ok(Buf { ptr: p as *mut u8, bytes })
    }
    pub fn ptr(&self) -> *mut u8 {
        self.ptr
    }
    pub fn len(&self) -> usize {
        self.bytes
    }
    pub fn is_empty(&self) -> bool {
        self.bytes == 0
    }
    /// Best effort; failure (working-set quota) is not fatal.
    pub fn try_lock(&self) -> bool {
        unsafe { VirtualLock(self.ptr as *const c_void, self.bytes).is_ok() }
    }
}

impl Drop for Buf {
    fn drop(&mut self) {
        unsafe {
            let _ = VirtualFree(self.ptr as *mut c_void, 0, MEM_RELEASE);
        }
    }
}

pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed | 1)
    }
    pub fn next_u64(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// Sattolo's algorithm: a uniformly random permutation that is ONE cycle of length n.
/// `next[i]` is the successor of node i.
pub fn sattolo(n: usize, rng: &mut Rng) -> Vec<u32> {
    let mut a: Vec<u32> = (0..n as u32).collect();
    for i in (1..n).rev() {
        let j = (rng.next_u64() % i as u64) as usize; // 0..i-1, never i
        a.swap(i, j);
    }
    a
}

/// Writes the cycle into memory: node i at `base + i*128` holds the absolute address of its successor.
/// Touches every node (and so every page).
///
/// # Safety
/// `base` must be valid for `next.len() * NODE_STRIDE` writable bytes.
pub unsafe fn link(base: *mut u8, next: &[u32]) {
    for (i, &nx) in next.iter().enumerate() {
        unsafe {
            let slot = base.add(i * NODE_STRIDE) as *mut usize;
            slot.write(base.add(nx as usize * NODE_STRIDE) as usize);
        }
    }
}

/// Builds a single-cycle chase in the first `nodes` slots of `base`; returns the start address.
///
/// # Safety
/// `base` must be valid for `nodes * NODE_STRIDE` writable bytes.
pub unsafe fn build(base: *mut u8, nodes: usize, rng: &mut Rng) -> usize {
    let next = sattolo(nodes, rng);
    unsafe { link(base, &next) };
    base as usize
}

/// Follows `iters` (rounded down to a multiple of 8) dependent loads. Returns the final address.
///
/// # Safety
/// `start` must be a node address of a linked cycle.
#[inline(never)]
pub unsafe fn chase(start: usize, iters: u64) -> usize {
    let mut p = start;
    let mut n = iters / 8;
    while n > 0 {
        unsafe {
            p = (p as *const usize).read_volatile();
            p = (p as *const usize).read_volatile();
            p = (p as *const usize).read_volatile();
            p = (p as *const usize).read_volatile();
            p = (p as *const usize).read_volatile();
            p = (p as *const usize).read_volatile();
            p = (p as *const usize).read_volatile();
            p = (p as *const usize).read_volatile();
        }
        n -= 1;
    }
    black_box(p)
}

/// Times a chase; returns (tsc cycles, hops actually performed, end address).
///
/// # Safety
/// See [`chase`].
pub unsafe fn timed_chase(start: usize, iters: u64) -> (u64, u64, usize) {
    let hops = iters / 8 * 8;
    let t0 = rdtsc_start();
    let end = unsafe { chase(start, hops) };
    let t1 = rdtsc_end();
    (t1 - t0, hops, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sattolo_is_single_cycle() {
        for &n in &[2usize, 3, 7, 128, 1000, 4097] {
            let mut rng = Rng::new(12345 + n as u64);
            let next = sattolo(n, &mut rng);
            let mut seen = vec![false; n];
            let mut cur = 0usize;
            for _ in 0..n {
                assert!(!seen[cur], "revisited node before full cycle (n={n})");
                seen[cur] = true;
                cur = next[cur] as usize;
            }
            assert_eq!(cur, 0, "cycle did not close (n={n})");
            assert!(seen.iter().all(|&s| s));
            assert!(next.iter().enumerate().all(|(i, &x)| x as usize != i), "fixed point (n={n})");
        }
    }

    #[test]
    fn linked_memory_is_single_cycle() {
        let nodes = 2048;
        let buf = Buf::new(nodes * NODE_STRIDE).unwrap();
        let mut rng = Rng::new(99);
        let start = unsafe { build(buf.ptr(), nodes, &mut rng) };
        let mut seen = std::collections::HashSet::new();
        let mut p = start;
        for _ in 0..nodes {
            assert!(seen.insert(p));
            assert_eq!((p - start) % NODE_STRIDE, 0);
            p = unsafe { (p as *const usize).read() };
        }
        assert_eq!(p, start);
        // chase of exactly one full lap lands back at the start
        assert_eq!(unsafe { chase(start, nodes as u64) }, start);
    }
}
