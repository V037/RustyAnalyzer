//! No-admin system memory collection. See docs/ARCHITECTURE.md for the contract.

pub mod locator;
pub mod smbios;

#[cfg(windows)]
mod elevation;
#[cfg(windows)]
mod gpu;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
mod pdh;
#[cfg(windows)]
mod pressure;
#[cfg(windows)]
mod process;
#[cfg(windows)]
mod sysinfo;
#[cfg(windows)]
mod topwin;

#[cfg(windows)]
pub use elevation::{is_elevated, relaunch_as_admin};
#[cfg(windows)]
pub use memory::MemSampler;
#[cfg(windows)]
pub use process::ProcessSampler;
#[cfg(windows)]
pub use smbios::read_dimms;
#[cfg(windows)]
pub use sysinfo::{SystemInfo, system_info};
#[cfg(windows)]
pub use gpu::{GpuSampler, hags_enabled};
#[cfg(windows)]
pub use pressure::PressureSampler;
#[cfg(windows)]
pub use topwin::top_level_windows;
