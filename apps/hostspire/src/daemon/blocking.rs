//! Blocking work off the threads that run async code.
//!
//! Reading the machine, talking to SQLite and running git all block. They run on the blocking
//! pool, and what a job keeps between steps lives in [`Blocking`], so that a step that is ended at
//! its time limit, or that panics, leaves the state behind intact for the next one.

use std::any::Any;
use std::sync::{Arc, Mutex, PoisonError};

use super::job::JobError;

/// State that blocking steps work on, one at a time.
pub(super) struct Blocking<S> {
    state: Arc<Mutex<S>>,
}

impl<S: Send + 'static> Blocking<S> {
    /// Keeps `state` for the steps of a job.
    pub(super) fn new(state: S) -> Blocking<S> {
        Blocking {
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// Runs `work` on the blocking pool with the state. A step that was ended while this still ran
    /// has `work` finish first: the next call waits for the state.
    pub(super) async fn run<R, F>(&self, work: F) -> Result<R, JobError>
    where
        R: Send + 'static,
        F: FnOnce(&mut S) -> R + Send + 'static,
    {
        let state = Arc::clone(&self.state);
        offload(move || {
            // A panic in an earlier step poisons the lock; the state is still the job's best.
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            work(&mut guard)
        })
        .await
    }
}

/// Runs `work` on the blocking pool.
///
/// # Errors
///
/// [`JobError::Panicked`] when `work` panics and [`JobError::Failed`] when the service is shutting
/// down and the pool dropped it.
pub(super) async fn offload<R, F>(work: F) -> Result<R, JobError>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => Ok(value),
        Err(error) if error.is_panic() => Err(JobError::Panicked {
            message: panic_message(error.into_panic().as_ref()),
        }),
        Err(_) => Err(JobError::failed(
            "the work was dropped",
            "the service is shutting down",
        )),
    }
}

/// What a panic said.
pub(super) fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".to_owned())
}
