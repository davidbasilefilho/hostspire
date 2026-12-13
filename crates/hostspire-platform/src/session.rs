//! Hearing that the user's session ends: a logoff, a shutdown or a restart.
//!
//! A program that has no console and no window is never told. On Linux and macOS the system
//! sends the process a termination signal, which the caller already handles, so nothing here is
//! needed there. On Windows the program hears it only as messages to a top-level window, so the
//! program owns a hidden one, on a thread of its own: see [`wait_for_end`].

use crate::os;

/// How the session ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndKind {
    /// The person logs off.
    LogOff,
    /// The machine shuts down or restarts, or the system forces the program to end.
    Shutdown,
}

/// Why the end of the session could not be awaited.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// This system ends a process with a signal, which the caller handles already, so there is
    /// nothing to wait for here.
    #[error(
        "this system tells the program of the end of the session with a signal; nothing to wait for"
    )]
    NotNeeded,
    /// The window that hears of the end could not be made or its messages could not be read.
    #[error("the end of the session could not be awaited: {0}")]
    Failed(String),
}

/// A session that is ending. The system is asked to wait for the program for as long as this
/// value lives, and shows the reason given to [`wait_for_end`] to the person; dropping it ends
/// the wait, so the caller drops it once the clean stop is done.
///
/// On Windows it owns the window that heard the end and has to be dropped on the thread that made
/// it, so it is not `Send` there.
#[derive(Debug)]
#[must_use = "the system waits for the program only while this value lives"]
pub struct SessionEnd {
    kind: EndKind,
    #[cfg(windows)]
    _hold: crate::windows::session::Listener,
}

impl SessionEnd {
    /// How the session ends.
    #[must_use]
    pub fn kind(&self) -> EndKind {
        self.kind
    }

    #[cfg(windows)]
    pub(crate) fn held(kind: EndKind, hold: crate::windows::session::Listener) -> SessionEnd {
        SessionEnd { kind, _hold: hold }
    }
}

/// Blocks the calling thread until the session ends, and returns a [`SessionEnd`] that holds the
/// system back until it is dropped. `reason` is the short text the system shows to the person
/// while it waits, such as `Saving the data`.
///
/// The thread is the caller's: this function starts none, and it must be a thread of its own,
/// because it runs a message loop and does nothing else. On Windows it makes a hidden top-level
/// window (a message-only window gets no such message), consents to the end at once when asked
/// (`WM_QUERYENDSESSION`, which has to be answered in a moment: the cleanup waits), and returns
/// when the end is certain (`WM_ENDSESSION` with a true end). A program without a visible window
/// can delay the end only for about five seconds before the system ends it, so what the caller
/// does with the value has to be short; the registered reason makes the system say who it waits
/// for. A cancelled end (`WM_ENDSESSION` with a false end) is not an end: the wait goes on.
///
/// # Errors
///
/// [`SessionError::NotNeeded`] on Linux and macOS, at once: the system sends the process a signal
/// there. [`SessionError::Failed`] on Windows when the window cannot be made or its messages
/// cannot be read.
pub fn wait_for_end(reason: &str) -> Result<SessionEnd, SessionError> {
    os::wait_for_session_end(reason)
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    // Mistake caught: a function that blocks on a system that needs no wait, so that the thread of
    // the caller never ends.
    #[test]
    fn a_system_with_signals_says_it_needs_no_wait() {
        assert!(matches!(
            wait_for_end("Saving the data"),
            Err(SessionError::NotNeeded)
        ));
    }
}
