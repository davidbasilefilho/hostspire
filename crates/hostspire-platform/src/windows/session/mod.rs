//! Hearing of a logoff or a shutdown, which a program without a console or a visible window is
//! told of only through the messages of a top-level window.

mod ffi;

pub(crate) use ffi::Listener;

use crate::session::{SessionError, Stop};

/// Makes the hidden window and runs its messages until the session has ended, which is after
/// `stop` returned: the window procedure calls it, so that the system waits for it.
pub(crate) fn wait_for_session_end(reason: &str, stop: Stop) -> Result<(), SessionError> {
    let listener = Listener::new(reason, stop).map_err(SessionError::Failed)?;
    listener.wait().map_err(SessionError::Failed)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::session::EndKind;

    /// A window, and how the session ended as its `stop` was told, once it was.
    fn listener() -> (Listener, Rc<RefCell<Option<EndKind>>>) {
        let told = Rc::new(RefCell::new(None));
        let heard = Rc::clone(&told);
        let stop = Box::new(move |kind| *heard.borrow_mut() = Some(kind));
        let listener = Listener::new("Saving the data", stop).expect("a window");
        (listener, told)
    }

    // Mistake caught: a window that answers the query with a refusal, or never registers the
    // reason, or stops on the query before the end is certain, or never ends the wait: each makes
    // the service miss its clean stop or hold the machine back for nothing. Above all, an end
    // message that is answered before the stop is done: the system may end the program from then on.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_end_is_consented_to_and_its_message_is_answered_only_after_the_stop() {
        let (listener, told) = listener();
        assert!(listener.ask_to_end(), "the query is answered with consent");
        assert_eq!(*told.borrow(), None, "the query is not the end");
        assert_eq!(
            listener.block_reason().as_deref(),
            Some("Saving the data"),
            "the system is told why it waits"
        );
        listener.end(true);
        assert_eq!(
            *told.borrow(),
            Some(EndKind::LogOff),
            "the stop was done when the message was answered"
        );
        assert_eq!(listener.wait(), Ok(()), "the wait ends with the session");
    }

    // Mistake caught: an end that another program cancelled taken for an end, which stops the
    // service for a shutdown that does not happen; or a reason left behind that blocks the next one.
    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_cancelled_end_releases_the_reason_and_does_not_end_the_wait() {
        let (listener, told) = listener();
        assert!(listener.ask_to_end());
        listener.cancel_end();
        assert_eq!(*told.borrow(), None, "a cancelled end stops nothing");
        assert_eq!(
            listener.block_reason(),
            None,
            "a cancelled end holds nothing"
        );
        // Only a true end message stops, and without a logoff flag it is a shutdown.
        listener.end(false);
        assert_eq!(*told.borrow(), Some(EndKind::Shutdown));
    }
}
