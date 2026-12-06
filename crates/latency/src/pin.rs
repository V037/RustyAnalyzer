//! Thread placement: affinity, priority, EcoQoS opt-out, physical-core discovery.

use core::ffi::c_void;
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, RelationProcessorCore,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetNumaProcessorNode, SetThreadAffinityMask, SetThreadInformation, SetThreadPriority,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY, THREAD_PRIORITY_ABOVE_NORMAL,
    THREAD_PRIORITY_NORMAL, ThreadPowerThrottling,
};

/// One physical core in processor group 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Core {
    /// All logical CPUs (SMT siblings) of this core.
    pub mask: usize,
}

impl Core {
    /// First logical CPU index.
    pub fn first_cpu(&self) -> u32 {
        self.mask.trailing_zeros()
    }
    /// Mask with only the first logical CPU.
    pub fn first_mask(&self) -> usize {
        1usize << self.first_cpu()
    }
    /// Mask of the SMT sibling(s) (everything but the first CPU); 0 if none.
    pub fn sibling_mask(&self) -> usize {
        self.mask & !self.first_mask()
    }
}

/// Physical cores of processor group 0, ordered by CPU index. Falls back to one core per logical CPU.
pub fn physical_cores() -> Vec<Core> {
    let mut cores = query_cores().unwrap_or_default();
    if cores.is_empty() {
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(usize::BITS as usize);
        cores = (0..n).map(|i| Core { mask: 1usize << i }).collect();
    }
    cores.sort_by_key(|c| c.first_cpu());
    cores
}

fn query_cores() -> Option<Vec<Core>> {
    unsafe {
        let mut len = 0u32;
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        let base = buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;
        GetLogicalProcessorInformationEx(RelationProcessorCore, Some(base), &mut len).ok()?;
        let mut out = Vec::new();
        let mut off = 0usize;
        while off < len as usize {
            let p = (buf.as_ptr() as *const u8).add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;
            let size = (*p).Size as usize;
            if size == 0 {
                break;
            }
            if (*p).Relationship == RelationProcessorCore {
                let proc = &(*p).Anonymous.Processor;
                if proc.GroupCount >= 1 {
                    let gm = proc.GroupMask[0];
                    if gm.Group == 0 && gm.Mask != 0 {
                        out.push(Core { mask: gm.Mask });
                    }
                }
            }
            off += size;
        }
        Some(out)
    }
}

/// NUMA node of a logical CPU (0 on failure).
pub fn numa_node_of(cpu: u32) -> u32 {
    let mut node = 0u8;
    unsafe {
        if GetNumaProcessorNode(cpu as u8, &mut node).is_ok() && node != 0xFF {
            return node as u32;
        }
    }
    0
}

/// Pins the calling thread to `mask`. Returns false on failure.
pub fn pin_current(mask: usize) -> bool {
    unsafe { SetThreadAffinityMask(GetCurrentThread(), mask) != 0 }
}

/// Opts the calling thread out of EcoQoS / power throttling.
pub fn disable_power_throttling() -> bool {
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    unsafe {
        SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            &state as *const _ as *const c_void,
            size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        )
        .is_ok()
    }
}

/// RAII: raises the thread priority to ABOVE_NORMAL, restores NORMAL on drop.
pub struct PriorityBoost;
impl PriorityBoost {
    pub fn new() -> PriorityBoost {
        set_priority(THREAD_PRIORITY_ABOVE_NORMAL);
        PriorityBoost
    }
}
impl Default for PriorityBoost {
    fn default() -> Self {
        Self::new()
    }
}
impl Drop for PriorityBoost {
    fn drop(&mut self) {
        set_priority(THREAD_PRIORITY_NORMAL);
    }
}

fn set_priority(p: THREAD_PRIORITY) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cores_are_disjoint() {
        let cores = physical_cores();
        assert!(!cores.is_empty());
        let mut all = 0usize;
        for c in &cores {
            assert_eq!(all & c.mask, 0);
            all |= c.mask;
        }
    }
}
