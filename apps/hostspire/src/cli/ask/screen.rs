//! Questions drawn by the `demand` library: the one place of hostspire that uses it.
//!
//! The library draws on a terminal that shows colour and Unicode and reads single keys, so this
//! drawing is chosen only there (see [`super::drawing_for`]); every other terminal gets plain lines.
//! Escape, and Ctrl+C on Linux and macOS, end a question with an interrupted-input error, which is a
//! cancellation here and never a failure. On Windows the system ends the process on Ctrl+C and the
//! library leaves the cursor hidden, so [`interrupt`] ends it instead, with the cursor back.

use std::io::{self, Write as _};

use demand::{Confirm, DemandOption, Input, Select};

use super::{Asked, Check, Prompter, wrapped};

/// The questions of the `demand` library, in its own theme.
pub struct Screen;

/// A cancelled question and a failing terminal, told apart.
fn asked(error: io::Error) -> Asked {
    if error.kind() == io::ErrorKind::Interrupted {
        // The library takes the question away and leaves the reason that a text was refused.
        let _ = io::stderr().write_all(b"\x1b[J");
        Asked::Cancelled
    } else {
        Asked::Io(error)
    }
}

impl Prompter for Screen {
    fn confirm(&mut self, title: &str, help: &str, default: bool) -> Result<bool, Asked> {
        let question = Confirm::new(title)
            .description(&wrapped(help))
            .affirmative("Yes")
            .negative("No")
            .selected(default);
        interrupt::while_asking(|| question.run()).map_err(asked)
    }

    fn select(
        &mut self,
        title: &str,
        help: &str,
        options: &[String],
        default: usize,
    ) -> Result<usize, Asked> {
        let mut select = Select::new(title).description(&wrapped(help));
        for (index, option) in options.iter().enumerate() {
            select = select.option(
                DemandOption::new(index)
                    .label(option)
                    .selected(index == default),
            );
        }
        interrupt::while_asking(|| select.run()).map_err(asked)
    }

    fn text(&mut self, title: &str, help: &str, check: Check) -> Result<String, Asked> {
        let question = Input::new(title)
            .description(&wrapped(help))
            .validation(check);
        interrupt::while_asking(|| question.run()).map_err(asked)
    }
}

/// Ctrl+C while a question is drawn, on a system that ends the process for it.
#[cfg(windows)]
mod interrupt {
    use std::io::{self, Write as _};
    use std::process;
    use std::sync::Once;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use crate::cli::error::CliError;
    use crate::cli::output;

    /// The code of a program that Windows ended for Ctrl+C.
    const ENDED_BY_CTRL_C: i32 = 0xC000_013A_u32.cast_signed();

    /// Whether a question is on the screen now.
    static ASKING: AtomicBool = AtomicBool::new(false);

    /// Runs `ask`, which draws a question, so that Ctrl+C meanwhile is a cancellation.
    ///
    /// From the first question on, this module ends the process on Ctrl+C for as long as it lives,
    /// between questions and after the last one too. So a command that stops in its own way on
    /// Ctrl+C, as `hostspire run` does to close its sessions, must not ask anything before.
    pub(super) fn while_asking<T>(ask: impl FnOnce() -> T) -> T {
        static LISTEN: Once = Once::new();
        LISTEN.call_once(listen);
        ASKING.store(true, Ordering::SeqCst);
        let answer = ask();
        ASKING.store(false, Ordering::SeqCst);
        answer
    }

    /// Hears Ctrl+C from here on. Where that cannot start, the system ends the process as before.
    fn listen() {
        let _ = thread::Builder::new()
            .name("hostspire-interrupt".to_owned())
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let Ok(runtime) = runtime else { return };
                runtime.block_on(async {
                    if let Ok(mut pressed) = tokio::signal::windows::ctrl_c()
                        && pressed.recv().await.is_some()
                    {
                        end(ASKING.load(Ordering::SeqCst));
                    }
                });
            });
    }

    /// Ends the process: as a cancelled command while a question is asked, when nothing has been
    /// changed, and afterwards as the system does.
    fn end(asking: bool) -> ! {
        if !asking {
            process::exit(ENDED_BY_CTRL_C);
        }
        // Below the question, with the cursor that the library hid.
        let _ = io::stderr().write_all(b"\x1b[J\x1b[?25h\r\n");
        output::error(&CliError::Cancelled, 0);
        process::exit(i32::from(CliError::Cancelled.exit().code()));
    }
}

/// Elsewhere Ctrl+C reaches the library, which ends the question.
#[cfg(not(windows))]
mod interrupt {
    /// Runs `ask`.
    pub(super) fn while_asking<T>(ask: impl FnOnce() -> T) -> T {
        ask()
    }
}
