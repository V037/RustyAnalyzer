//! No-admin system memory collection. See docs/ARCHITECTURE.md for the contract.

pub mod locator;
pub mod smbios;

#[cfg(windows)]
mod elevation;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
mod process;
#[cfg(windows)]
mod sysinfo;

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
