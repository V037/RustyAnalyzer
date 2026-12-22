//! Per-process frame timing from ETW present events (docs/GAME_BOTTLENECK.md, WP-A).
//!
//! `FrameSession` owns its own real-time ETW session ("RustyAnalyzer-Frames", separate from the
//! PMC system logger so DxgKrnl bursts cannot poison PMC `events_lost`), `FrameTracker` turns
//! `PresentEvent`s into `model::FrameStats`. Only ETW is consumed: no handle to any other
//! process is opened.
//!
//! ## Confirmed event IDs (TDH manifest dump, `frames-probe --manifest`, Windows 11 26200)
//! * DXGI `{CA11C036-0102-4A2D-A6AD-F03CFED5D3C9}`: `0x2a` Present/Start `{ptr pSwapChain, u32 Flags,
//!   u32 SyncInterval, ..}`, `0x2b` Present/Stop, `0x37` PresentMultiplaneOverlay/Start (same
//!   leading layout), `0x38` Stop. (`0xb2` IDXGISwapChain_Present exists too but is an API-trace
//!   event with a different order; not used.)
//! * D3D9 `{783ACA0A-790E-4D7F-8451-AA850511C6B9}`: `0x1` Present/Start `{ptr pSwapchain, u32 Flags}`,
//!   `0x2` Present/Stop. No sync interval.
//! * DxgKrnl `{802EC45A-1E99-4B83-9920-87C98277BA9D}`: `0xb8` v1 Present/Info `{u32 hContext, ptr hWindow,
//!   u32 VidPnSourceId, u32 FlipInterval, u32 Flags, u32 ReturnStatus, ptr, ptr}`, `0x10b` v1
//!   IndependentFlipTransition `{BOOL Entering, ...}`. `0x74` MMIOFlip and `0xa6` Blit exist but
//!   run in system/DWM context and cannot be attributed to a pid, so they are not enabled.
//!   The `Flags` bit layout (bit0 Blt, bit2 Flip, bit16 RedirectedBlt) is D3DKMT_PRESENTFLAGS
//!   from memory and not verifiable from the manifest.
//!
//! Pointer-size fields follow the event header's 32/64-bit flag, so offsets are computed, not fixed.

#[cfg(windows)]
mod etw;
pub mod present;
#[cfg(windows)]
pub mod tdh;

use model::PresentMode;

pub use present::FrameTracker;

#[cfg(windows)]
pub use etw::{FrameSession, GUID_D3D9, GUID_DXGI, GUID_DXGKRNL};

#[derive(Debug, Clone)]
pub struct FrameConfig {
    /// ETW session name, default "RustyAnalyzer-Frames".
    pub session_name: String,
}

impl Default for FrameConfig {
    fn default() -> Self {
        Self {
            session_name: "RustyAnalyzer-Frames".into(),
        }
    }
}

/// Which provider the present came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Dxgi,
    D3d9,
    /// DxgKrnl (Vulkan, OpenGL, anything without a DXGI/D3D9 provider event).
    Other,
}

/// One present call (start event).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresentEvent {
    pub pid: u32,
    pub tid: u32,
    /// Raw QPC ticks (same clock as `now_qpc`).
    pub qpc: i64,
    pub sync_interval: Option<u32>,
    pub mode: PresentMode,
    pub runtime: Runtime,
}

#[cfg(windows)]
pub fn qpc_frequency() -> i64 {
    let mut f = 0i64;
    // SAFETY: valid out pointer.
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
    }
    f.max(1)
}

#[cfg(windows)]
pub fn now_qpc() -> i64 {
    let mut c = 0i64;
    // SAFETY: valid out pointer.
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut c);
    }
    c
}

#[cfg(not(windows))]
pub fn qpc_frequency() -> i64 {
    1_000_000_000
}

#[cfg(not(windows))]
pub fn now_qpc() -> i64 {
    0
}
