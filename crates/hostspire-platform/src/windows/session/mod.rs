//! Hearing of a logoff or a shutdown, which a program without a console or a visible window is
//! told of only through the messages of a top-level window.

mod ffi;

pub(crate) use ffi::Listener;

use crate::session::{SessionEnd, SessionError};

/// Makes the hidden window, waits until the session ends and gives the window to the caller,
/// who holds the system back for as long as it keeps it.
pub(crate) fn wait_for_session_end(reason: &str) -> Result<SessionEnd, SessionError> {
    let listener = Listener::new(reason).map_err(SessionError::Failed)?;
    let kind = listener.wait().map_err(SessionError::Failed)?;
    Ok(SessionEnd::held(kind, listener))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::EndKind;

    // Mistake caught: a window that answers the query with a refusal, or never registers the
    // reason, or returns on the query before the end is certain, or never returns on the end:
    // each makes the service miss its clean stop or hold the machine back for nothing.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_end_is_consented_to_held_with_a_reason_and_returned_on_the_end_message() {
        let listener = Listener::new("Saving the data").expect("a window");
        assert!(listener.ask_to_end(), "the query is answered with consent");
        assert_eq!(
            listener.block_reason().as_deref(),
            Some("Saving the data"),
            "the system is told why it waits"
        );
        listener.post_end(true);
        assert_eq!(listener.wait(), Ok(EndKind::LogOff));
        assert!(
            listener.block_reason().is_some(),
            "the reason stays until the window is dropped"
        );
        drop(listener);
    }

    // Mistake caught: an end that another program cancelled taken for an end, which stops the
    // service for a shutdown that does not happen; or a reason left behind that blocks the next one.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_cancelled_end_releases_the_reason_and_does_not_end_the_wait() {
        let listener = Listener::new("Saving the data").expect("a window");
        assert!(listener.ask_to_end());
        listener.cancel_end();
        assert_eq!(
            listener.block_reason(),
            None,
            "a cancelled end holds nothing"
        );
        // Only a true end message ends the wait, and without a logoff flag it is a shutdown.
        listener.post_end(false);
        assert_eq!(listener.wait(), Ok(EndKind::Shutdown));
    }
}
