use windows::Win32::System::Threading::{GetActiveProcessorCount, GetNumaHighestNodeNumber};

#[derive(Debug, Clone, Default)]
pub struct SystemInfo {
    pub cpu_name: String,
    pub logical_cpus: u32,
    pub numa_nodes: u32,
}

fn cpu_brand() -> String {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::__cpuid;
        let max = __cpuid(0x8000_0000).eax;
        if max < 0x8000_0004 {
            return "Unknown CPU".into();
        }
        let mut bytes = Vec::with_capacity(48);
        for leaf in 0x8000_0002u32..=0x8000_0004 {
            let r = __cpuid(leaf);
            for v in [r.eax, r.ebx, r.ecx, r.edx] {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        let s = String::from_utf8_lossy(&bytes);
        s.trim_matches(|c: char| c == '\0' || c.is_whitespace()).split_whitespace().collect::<Vec<_>>().join(" ")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        "Unknown CPU".into()
    }
}

pub fn system_info() -> SystemInfo {
    let logical_cpus = unsafe { GetActiveProcessorCount(0xFFFF) };
    let mut highest = 0u32;
    let numa_nodes = match unsafe { GetNumaHighestNodeNumber(&mut highest) } {
        Ok(()) => highest + 1,
        Err(_) => 1,
    };
    SystemInfo { cpu_name: cpu_brand(), logical_cpus, numa_nodes }
}
