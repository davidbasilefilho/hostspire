//! What asks the service to stop, from outside and from a command.
//!
//! Every reason ends in the same stop, but the systems do not all deliver it the same way:
//!
//! - a signal (`SIGTERM`, `SIGINT`, `SIGHUP`, Ctrl+C) on every system that has one;
//! - the end of the user's session on Windows, which a program without a window hears only as
//!   messages to a window of its own (see [`hostspire_platform::wait_for_end`]); Linux and macOS
//!   send a signal instead;
//! - a request written by `hostspire service stop` and its kin, because Windows ends a program
//!   without a window by force and so makes every stop look like a crash. The request is a small
//!   file in the data folder that names the instance to stop, so that one left behind by an
//!   instance that has ended never stops the next one. The same way works on every system, and
//!   the command then waits for the instance to end before the system's own way of stopping a
//!   service ends what is left ([`stop_instance`]).

use std::fs;
use std::io;
use std::path::Path;
use std::sync::mpsc as std_mpsc;
use std::thread;
use std::time::{Duration, Instant};

use hostspire_platform::{EndKind, SessionError, wait_for_end};
use tokio::sync::mpsc;

use super::lock;
use super::signals::Signals;
use super::supervisor::Sanitizer;
use crate::paths::{Paths, replace_private};

/// The longest a stop takes, from the first reason to stop to the exit.
const STOP_LIMIT: Duration = Duration::from_secs(10);

/// How much of that the jobs get to finish; the rest is for saving the last state and exiting.
const STOP_BUDGET: Duration = Duration::from_secs(8);

/// The longest a stop takes when the user's session ends. Windows ends a program without a window
/// about five seconds after it hears of the end, whatever it is doing, so the stop has to be done
/// within less: sessions, samples and the clean mark first.
const SESSION_LIMIT: Duration = Duration::from_secs(4);

/// What of [`SESSION_LIMIT`] the jobs get.
const SESSION_BUDGET: Duration = Duration::from_secs(3);

/// How often a request to stop is looked for; a request is obeyed within about this time.
const POLL: Duration = Duration::from_millis(500);

/// How long a command waits for an instance to end after asking it to: the stop limit and a
/// moment for the system to release the lock.
const WAIT: Duration = Duration::from_secs(12);

/// How long a command waits for an instance that is starting to say who it is.
const NAME_WAIT: Duration = Duration::from_secs(2);

/// How often a command looks at the lock while it waits.
const LOOK: Duration = Duration::from_millis(100);

/// Why the service stops, when something outside it asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cause {
    /// A signal or console event, by name.
    Signal(&'static str),
    /// A request that `service stop`, `restart`, `install` or `uninstall` wrote.
    Request,
    /// The session of the user ends.
    SessionEnd(EndKind),
}

/// How long stopping may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Limits {
    /// From the reason to the exit: the jobs, the last save and the end of the runtime.
    pub(super) total: Duration,
    /// The part of it that the jobs get to finish what they hold.
    pub(super) jobs: Duration,
}

impl Limits {
    /// The limits of a stop that nothing presses.
    pub(super) const NORMAL: Limits = Limits {
        total: STOP_LIMIT,
        jobs: STOP_BUDGET,
    };

    /// The limits of a stop for the end of the user's session.
    pub(super) const SESSION_END: Limits = Limits {
        total: SESSION_LIMIT,
        jobs: SESSION_BUDGET,
    };
}

impl Cause {
    /// How long stopping for this reason may take.
    pub(super) fn limits(self) -> Limits {
        match self {
            Cause::SessionEnd(_) => Limits::SESSION_END,
            Cause::Signal(_) | Cause::Request => Limits::NORMAL,
        }
    }

    /// What to say in the log: the reason, without anything about the machine.
    pub(super) fn describe(self) -> &'static str {
        match self {
            Cause::Signal(name) => name,
            Cause::Request => "a request to stop",
            Cause::SessionEnd(EndKind::LogOff) => "the user logs off",
            Cause::SessionEnd(EndKind::Shutdown) => "the machine shuts down",
        }
    }
}

/// Everything that can ask the instance to stop, listened to together.
pub(super) struct Stops {
    signals: Signals,
    requests: mpsc::UnboundedReceiver<()>,
    ends: mpsc::UnboundedReceiver<EndKind>,
    /// Dropping it tells the thread that holds the end of the session that the stop is done.
    _held: std_mpsc::Sender<()>,
}

impl Stops {
    /// Starts listening. It must be called inside a Tokio runtime, and before anything that a stop
    /// must not wait for. Without a name for the instance (`instance`) no request can name it, and
    /// only the other reasons stop it.
    ///
    /// # Errors
    ///
    /// The error of the system when the signals cannot be listened to.
    pub(super) fn start(
        paths: &Paths,
        instance: Option<String>,
        sanitize: Sanitizer,
    ) -> io::Result<Stops> {
        let signals = Signals::new()?;

        let (found, requests) = mpsc::unbounded_channel();
        if let Some(instance) = instance {
            let file = paths.stop_request();
            let started = thread::Builder::new()
                .name("hostspire-requests".to_owned())
                .spawn(move || watch_requests(&file, &instance, &found));
            if let Err(error) = started {
                tracing::warn!(%error, "requests to stop cannot be heard; only the system can stop the service");
            }
        }

        let (ended, ends) = mpsc::unbounded_channel();
        let (held, release) = std_mpsc::channel();
        let started = thread::Builder::new()
            .name("hostspire-session".to_owned())
            .spawn(move || hear_session_end(&sanitize, ended, release));
        if let Err(error) = started {
            tracing::warn!(%error, "the end of the session cannot be awaited");
        }
        Ok(Stops {
            signals,
            requests,
            ends,
            _held: held,
        })
    }

    /// Resolves with the first reason to stop.
    pub(super) async fn recv(&mut self) -> Cause {
        tokio::select! {
            name = self.signals.recv() => Cause::Signal(name),
            Some(()) = self.requests.recv() => Cause::Request,
            Some(kind) = self.ends.recv() => Cause::SessionEnd(kind),
        }
    }
}

/// Looks for a request that names this instance, removes it and says so. It ends with the
/// instance, or after the request.
fn watch_requests(file: &Path, instance: &str, found: &mpsc::UnboundedSender<()>) {
    loop {
        thread::sleep(POLL);
        if found.is_closed() {
            return;
        }
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        // A request that names another instance was written for one that has ended.
        if text.trim() == instance {
            let _ = fs::remove_file(file);
            let _ = found.send(());
            return;
        }
    }
}

/// Waits on this thread, which only does that, for the end of the session; then holds the system
/// back until the stop is done, which `release` says by being dropped.
fn hear_session_end(
    sanitize: &Sanitizer,
    ended: mpsc::UnboundedSender<EndKind>,
    release: std_mpsc::Receiver<()>,
) {
    let heard = wait_for_end("Saving the data", move |kind| {
        let _ = ended.send(kind);
        // The system may end the program as soon as this returns, so it waits for the stop.
        let _ = release.recv();
    });
    match heard {
        Ok(()) => {}
        // Linux and macOS send a signal, which is heard already.
        Err(SessionError::NotNeeded) => {}
        Err(SessionError::Failed(message)) => {
            tracing::warn!(error = %sanitize(&message), "the end of the session cannot be awaited; a logoff or shutdown is then a crash to the next start");
        }
    }
}

/// Asks the instance of the service that runs in `paths` to stop, and waits until it has, for at
/// most twelve seconds. Returns whether no instance holds the lock afterwards, which is the case
/// at once when none runs; `false` means that the system's own way of stopping a service must end
/// what is left.
///
/// This is what `service stop`, `restart`, `install` and `uninstall` do before they ask the
/// system, so that a stop is a stop that was asked for on every system.
#[must_use]
pub fn stop_instance(paths: &Paths) -> bool {
    match lock::is_held(paths) {
        Ok(false) => return true,
        Ok(true) => {}
        Err(_) => return false,
    }
    let Some(mut instance) = instance_name(paths) else {
        return false;
    };
    if replace_private(&paths.stop_request(), instance.as_bytes()).is_err() {
        return false;
    }
    let deadline = Instant::now() + WAIT;
    loop {
        match lock::is_held(paths) {
            Ok(false) => return true,
            Ok(true) if Instant::now() < deadline => thread::sleep(LOOK),
            _ => return false,
        }
        // An instance that was only starting says who it is after the first look, and drops what was
        // asked before that, so it is asked again by its own name.
        if let Some(name) = announced(paths).filter(|name| *name != instance) {
            if replace_private(&paths.stop_request(), name.as_bytes()).is_err() {
                return false;
            }
            instance = name;
        }
    }
}

/// Waits until an instance of the service runs in `paths` and has said who it is, for at most
/// `patience`, and returns whether one does. An instance says so once it has the lock and a
/// configuration that it can use, before it opens the database.
///
/// The system answers that a service was started when it accepted the request, which says nothing
/// about a program that cannot be found or that ends at once.
#[must_use]
pub fn wait_for_instance(paths: &Paths, patience: Duration) -> bool {
    let deadline = Instant::now() + patience;
    loop {
        // The file alone can be one that an instance left when it was ended by force.
        if paths.instance_file().is_file() && matches!(lock::is_held(paths), Ok(true)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(LOOK);
    }
}

/// Who the instance that holds the lock says it is. An instance that starts says so within a
/// moment of taking the lock.
fn instance_name(paths: &Paths) -> Option<String> {
    let deadline = Instant::now() + NAME_WAIT;
    loop {
        if let Some(name) = announced(paths) {
            return Some(name);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(LOOK);
    }
}

/// The name that an instance has written in the data folder, if any.
fn announced(paths: &Paths) -> Option<String> {
    let text = fs::read_to_string(paths.instance_file()).ok()?;
    let name = text.trim();
    (!name.is_empty()).then(|| name.to_owned())
}
