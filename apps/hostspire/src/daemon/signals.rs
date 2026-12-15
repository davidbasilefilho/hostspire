//! The signals and console events that ask the service to stop: Ctrl+C, `SIGTERM`, `SIGINT` and
//! `SIGHUP`. A Windows program without a console never receives the console events, so the end of
//! the session and the request of `service stop` come through [`stop`](super::stop).

use std::io;

#[cfg(unix)]
mod os {
    use std::io;

    use tokio::signal::unix::{Signal, SignalKind, signal};

    /// The signals that ask the service to stop.
    pub(in crate::daemon) struct Signals {
        terminate: Signal,
        interrupt: Signal,
        hangup: Signal,
    }

    impl Signals {
        pub(in crate::daemon) fn new() -> io::Result<Signals> {
            Ok(Signals {
                terminate: signal(SignalKind::terminate())?,
                interrupt: signal(SignalKind::interrupt())?,
                hangup: signal(SignalKind::hangup())?,
            })
        }

        pub(in crate::daemon) async fn recv(&mut self) -> &'static str {
            tokio::select! {
                _ = self.terminate.recv() => "SIGTERM",
                _ = self.interrupt.recv() => "SIGINT",
                _ = self.hangup.recv() => "SIGHUP",
            }
        }
    }
}

#[cfg(windows)]
mod os {
    use std::io;

    use tokio::signal::windows::{
        CtrlBreak, CtrlC, CtrlClose, CtrlLogoff, CtrlShutdown, ctrl_break, ctrl_c, ctrl_close,
        ctrl_logoff, ctrl_shutdown,
    };

    /// The console events that ask the service to stop.
    pub(in crate::daemon) struct Signals {
        ctrl_c: CtrlC,
        ctrl_break: CtrlBreak,
        close: CtrlClose,
        logoff: CtrlLogoff,
        shutdown: CtrlShutdown,
    }

    impl Signals {
        pub(in crate::daemon) fn new() -> io::Result<Signals> {
            Ok(Signals {
                ctrl_c: ctrl_c()?,
                ctrl_break: ctrl_break()?,
                close: ctrl_close()?,
                logoff: ctrl_logoff()?,
                shutdown: ctrl_shutdown()?,
            })
        }

        pub(in crate::daemon) async fn recv(&mut self) -> &'static str {
            tokio::select! {
                _ = self.ctrl_c.recv() => "Ctrl+C",
                _ = self.ctrl_break.recv() => "Ctrl+Break",
                _ = self.close.recv() => "console closed",
                _ = self.logoff.recv() => "logoff",
                _ = self.shutdown.recv() => "shutdown",
            }
        }
    }
}

/// Waits for a reason to stop.
pub(super) struct Signals(os::Signals);

impl Signals {
    /// Starts listening. It must be called inside a Tokio runtime, and before anything that a stop
    /// must not interrupt.
    pub(super) fn new() -> io::Result<Signals> {
        os::Signals::new().map(Signals)
    }

    /// Resolves with the name of the first reason to stop that arrives.
    pub(super) async fn recv(&mut self) -> &'static str {
        self.0.recv().await
    }
}
