//! Questions drawn by the `demand` library: the one place of hostspire that uses it.
//!
//! The library draws on a terminal that shows colour and Unicode and reads single keys, so this
//! drawing is chosen only there (see [`super::drawing_for`]); every other terminal gets plain lines.
//! Escape, and Ctrl+C on Linux and macOS, end a question with an interrupted-input error, which is a
//! cancellation here and never a failure. On Windows the system ends the process on Ctrl+C, which is
//! as clean, because nothing is changed while questions are asked.

use std::io;

use demand::{Confirm, DemandOption, Input, Select};

use super::{Asked, Check, Prompter};

/// The questions of the `demand` library, in its own theme.
pub struct Screen;

/// A cancelled question and a failing terminal, told apart.
fn asked(error: io::Error) -> Asked {
    if error.kind() == io::ErrorKind::Interrupted {
        Asked::Cancelled
    } else {
        Asked::Io(error)
    }
}

impl Prompter for Screen {
    fn confirm(&mut self, title: &str, help: &str, default: bool) -> Result<bool, Asked> {
        Confirm::new(title)
            .description(help)
            .affirmative("Yes")
            .negative("No")
            .selected(default)
            .run()
            .map_err(asked)
    }

    fn select(
        &mut self,
        title: &str,
        help: &str,
        options: &[String],
        default: usize,
    ) -> Result<usize, Asked> {
        let mut select = Select::new(title).description(help);
        for (index, option) in options.iter().enumerate() {
            select = select.option(
                DemandOption::new(index)
                    .label(option)
                    .selected(index == default),
            );
        }
        select.run().map_err(asked)
    }

    fn text(&mut self, title: &str, help: &str, check: Check) -> Result<String, Asked> {
        Input::new(title)
            .description(help)
            .validation(check)
            .run()
            .map_err(asked)
    }
}
