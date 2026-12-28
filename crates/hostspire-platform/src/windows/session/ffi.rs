//! The hidden top-level window that hears of the end of the session, and the reason the system
//! shows while it waits for the program.
//!
//! A message-only window gets neither `WM_QUERYENDSESSION` nor `WM_ENDSESSION`; a top-level
//! window that is never shown does. Everything here runs on the thread that created the window.
#![allow(unsafe_code)]

use std::cell::RefCell;
use std::iter::once;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ENDSESSION_LOGOFF,
    GetMessageW, MAX_STR_BLOCKREASON, MSG, PostQuitMessage, RegisterClassW, TranslateMessage,
    UnregisterClassW, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW, WS_OVERLAPPED,
};

use crate::session::{EndKind, Stop};

/// Gives every window its own class name, so that two of them never collide.
static CLASSES: AtomicU32 = AtomicU32::new(0);

/// What the window procedure shares with the thread that runs the message loop. The procedure
/// is called by the system with no way to pass anything to it, so the state is the thread's.
struct State {
    /// The reason the system shows, in UTF-16 and ended by a zero.
    reason: Vec<u16>,
    /// What to do when the session ends, until it did.
    stop: Option<Stop>,
}

thread_local! {
    static STATE: RefCell<State> = const {
        RefCell::new(State { reason: Vec::new(), stop: None })
    };
}

/// Asks the system to wait for this program and to show the reason registered in the state.
fn block_shutdown(window: HWND) {
    STATE.with(|state| {
        let state = state.borrow();
        // SAFETY: `window` is the window this thread's procedure is running for, and the reason
        // is a string ended by a zero that stays alive through the call.
        unsafe { ShutdownBlockReasonCreate(window, state.reason.as_ptr()) };
    });
}

/// Tells the system that the program no longer holds it back.
fn release_shutdown(window: HWND) {
    // SAFETY: `window` is a window of this thread; a window without a reason is not an error.
    unsafe { ShutdownBlockReasonDestroy(window) };
}

/// Makes the loop of [`Listener::wait`] return.
fn quit() {
    // SAFETY: the call only puts a quit message in the queue of this thread.
    unsafe { PostQuitMessage(0) };
}

fn default_procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the arguments are those the system gave to the procedure that calls this.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// The window procedure. The order of the system is this: `WM_QUERYENDSESSION` asks whether the
/// session may end, and must be answered at once; then `WM_ENDSESSION` says whether it does.
/// Consent is given at once, and the stop waits for the second message. It is done before that
/// message is answered: the session can end at any moment once every program has answered it,
/// and the registered reason does not hold it back any more.
unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_QUERYENDSESSION => {
            block_shutdown(window);
            1
        }
        WM_ENDSESSION if wparam != 0 => {
            // The reason is registered again in case the query was missed.
            block_shutdown(window);
            let kind = if (lparam as u32 & ENDSESSION_LOGOFF) != 0 {
                EndKind::LogOff
            } else {
                EndKind::Shutdown
            };
            // Taken out first, so that the state is free while the stop runs.
            let stop = STATE.with(|state| state.borrow_mut().stop.take());
            if let Some(stop) = stop {
                stop(kind);
            }
            quit();
            0
        }
        WM_ENDSESSION => {
            // Another program cancelled the end: the program holds nothing back any more.
            release_shutdown(window);
            0
        }
        _ => default_procedure(window, message, wparam, lparam),
    }
}

fn last_error(step: &str) -> String {
    format!("{step}: {}", std::io::Error::last_os_error())
}

/// The window that hears of the end of the session. It belongs to the thread that made it and is
/// destroyed, with its class and its reason, when it is dropped.
#[derive(Debug)]
pub(crate) struct Listener {
    window: HWND,
    /// The module the class belongs to, which unregistering it needs again.
    instance: HINSTANCE,
    /// The name of the class, ended by a zero.
    class: Vec<u16>,
}

impl Listener {
    /// Makes the hidden window. When the session ends it calls `stop`, and the system shows
    /// `reason` while it waits for that.
    pub(crate) fn new(reason: &str, stop: Stop) -> Result<Listener, String> {
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            state.reason = reason
                .encode_utf16()
                .filter(|unit| *unit != 0)
                .take(MAX_STR_BLOCKREASON as usize - 1)
                .chain(once(0))
                .collect();
            state.stop = Some(stop);
        });
        // SAFETY: a null name asks for the handle of this executable; nothing is read through it.
        let instance = unsafe { GetModuleHandleW(null()) };
        let class: Vec<u16> = format!(
            "hostspire.session.{}.{}",
            std::process::id(),
            CLASSES.fetch_add(1, Ordering::Relaxed)
        )
        .encode_utf16()
        .chain(once(0))
        .collect();
        let description = WNDCLASSW {
            lpfnWndProc: Some(window_procedure),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..WNDCLASSW::default()
        };
        // SAFETY: `description` is complete, and the class name it points to is a string ended by
        // a zero that outlives the call.
        if unsafe { RegisterClassW(&raw const description) } == 0 {
            return Err(last_error("the window class could not be registered"));
        }
        // SAFETY: the class was registered above and its name outlives the call; the window has no
        // parent, no menu and no creation parameter, and is never shown.
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            )
        };
        if window.is_null() {
            let error = last_error("the window could not be created");
            // SAFETY: the class was registered above and has no window.
            unsafe { UnregisterClassW(class.as_ptr(), instance) };
            return Err(error);
        }
        Ok(Listener {
            window,
            instance,
            class,
        })
    }

    /// Runs the messages of the window until the session ended, which is after the stop was done.
    /// A cancelled end does not return.
    pub(crate) fn wait(&self) -> Result<(), String> {
        loop {
            let mut message = MSG::default();
            // SAFETY: `message` is a valid place to write to; a null window takes the messages of
            // every window of this thread.
            let got = unsafe { GetMessageW(&raw mut message, null_mut(), 0, 0) };
            match got {
                // The quit message that the end of the session posts.
                0 => return Ok(()),
                -1 => return Err(last_error("the window messages could not be read")),
                _ => {
                    // SAFETY: `message` was filled in by the call above.
                    unsafe { TranslateMessage(&raw const message) };
                    // SAFETY: as above.
                    unsafe { DispatchMessageW(&raw const message) };
                }
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        release_shutdown(self.window);
        // SAFETY: the window was made by this value, on the thread that drops it (the raw handle
        // keeps the value from leaving the thread), and is destroyed once.
        unsafe { DestroyWindow(self.window) };
        // SAFETY: the window of the class is gone, and the class was registered by this value.
        unsafe { UnregisterClassW(self.class.as_ptr(), self.instance) };
        // What was left of the stop is dropped outside the borrow, because it is the caller's.
        let left = STATE.with(|state| {
            let mut state = state.borrow_mut();
            state.reason.clear();
            state.stop.take()
        });
        drop(left);
    }
}

/// What the tests do to the window: what the system does when a session ends.
#[cfg(test)]
impl Listener {
    /// Asks the window whether the session may end, as the system does first, and says whether
    /// it consented.
    pub(crate) fn ask_to_end(&self) -> bool {
        // SAFETY: the window belongs to this thread, so the call runs its procedure at once.
        let answer = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                self.window,
                WM_QUERYENDSESSION,
                0,
                0,
            )
        };
        answer != 0
    }

    /// Tells the window that the end was cancelled, as the system does when another program
    /// refuses it.
    pub(crate) fn cancel_end(&self) {
        // SAFETY: as in `ask_to_end`.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                self.window,
                WM_ENDSESSION,
                0,
                0,
            )
        };
    }

    /// Tells the window that the session ends, and returns when it answered, as the system does.
    pub(crate) fn end(&self, logoff: bool) {
        let flags = if logoff { ENDSESSION_LOGOFF } else { 0 };
        // SAFETY: as in `ask_to_end`; the message carries no pointer.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                self.window,
                WM_ENDSESSION,
                1,
                flags as LPARAM,
            )
        };
    }

    /// The reason the system holds for the window, if it holds one.
    pub(crate) fn block_reason(&self) -> Option<String> {
        let mut buffer = [0u16; MAX_STR_BLOCKREASON as usize + 1];
        let mut length = buffer.len() as u32;
        // SAFETY: `buffer` is valid for `length` writes and `length` is a valid place to write to.
        let found = unsafe {
            windows_sys::Win32::System::Shutdown::ShutdownBlockReasonQuery(
                self.window,
                buffer.as_mut_ptr(),
                &raw mut length,
            )
        };
        if found == 0 {
            return None;
        }
        let end = buffer
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..end]))
    }
}
