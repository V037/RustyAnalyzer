//! Global hotkey Ctrl+Shift+F9: start/stop a recording while the game has the focus.
//!
//! `RegisterHotKey` with a NULL window posts WM_HOTKEY to the registering thread's queue, so a
//! small dedicated thread owns the registration and a plain message loop. The thread keeps no
//! recording state: it sends `ToggleRecording` straight to the source, so it also works while the
//! UI is not repainting (the user is inside a fullscreen game). The source calls [`play`] once it
//! knows the outcome, so the start sound is only heard when a recording really started.

use crossbeam_channel::Sender;

use crate::source::UiCommand;

/// Sound feedback for the hotkey (the user cannot see the window while in a fullscreen game).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cue {
    Started,
    Stopped,
    /// Nothing to record (no game found, paused, or the RAM test is running).
    Failed,
}

#[cfg(windows)]
pub fn play(cue: Cue) {
    use windows::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONASTERISK, MB_ICONERROR, MB_ICONEXCLAMATION};
    let sound = match cue {
        Cue::Started => MB_ICONASTERISK,
        Cue::Stopped => MB_ICONEXCLAMATION,
        Cue::Failed => MB_ICONERROR,
    };
    // SAFETY: queues a system sound, no pointers involved.
    let _ = unsafe { MessageBeep(sound) };
}

#[cfg(not(windows))]
pub fn play(_cue: Cue) {}

/// Keeps the hotkey thread alive; dropping it unregisters the hotkey and ends the thread.
pub struct Handle {
    #[cfg(windows)]
    thread_id: u32,
    #[cfg(windows)]
    join: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
pub fn start(tx: Sender<UiCommand>) -> Option<Handle> {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey, VK_F9};
    use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

    const ID: i32 = 0x5241; // "RA"
    let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Option<u32>>(1);
    let join = std::thread::Builder::new()
        .name("hotkey".into())
        .spawn(move || {
            // SAFETY: plain Win32 calls on this thread only; the message loop ends on WM_QUIT.
            unsafe {
                let tid = GetCurrentThreadId();
                if let Err(e) = RegisterHotKey(None, ID, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, VK_F9.0 as u32) {
                    log::warn!("global hotkey Ctrl+Shift+F9 not registered: {e}");
                    let _ = ready_tx.send(None);
                    return;
                }
                let _ = ready_tx.send(Some(tid));
                let mut msg = MSG::default();
                // GetMessageW returns 0 on WM_QUIT and -1 on error.
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == ID {
                        let _ = tx.send(UiCommand::ToggleRecording);
                    }
                }
                let _ = UnregisterHotKey(None, ID);
            }
        })
        .ok()?;
    match ready_rx.recv().ok().flatten() {
        Some(thread_id) => Some(Handle { thread_id, join: Some(join) }),
        None => {
            let _ = join.join();
            None
        }
    }
}

#[cfg(windows)]
impl Drop for Handle {
    fn drop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        // SAFETY: posting WM_QUIT to our own hotkey thread.
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, Default::default(), Default::default());
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(not(windows))]
pub fn start(_tx: Sender<UiCommand>) -> Option<Handle> {
    None
}
