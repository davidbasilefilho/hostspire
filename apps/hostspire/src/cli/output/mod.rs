//! Everything the command line prints. This is the only module that writes to standard output or
//! standard error.
//!
//! Results go to standard output: text for a person, or one JSON envelope with `--json`. Notes,
//! next steps and errors go to standard error, so a pipe or a script receives the result alone.
//! A reader that closes the pipe early ends the command quietly.

pub mod format;
mod page;
mod style;
mod table;

use std::io::{self, BufWriter, Stdout, Write};

use serde::Serialize;
use serde_json::Value;
use time::OffsetDateTime;

pub use self::format::Clock;
pub use self::page::Page;
pub use self::style::{Style, Tone};
pub use self::table::{Cell, Column, Table, pad_left};

use crate::cli::error::CliError;
use crate::exit::Exit;

/// The version of the JSON envelope. It changes only when a field is removed or changes meaning.
const ENVELOPE_VERSION: u32 = 1;

/// The one shape of every `--json` result.
#[derive(Serialize)]
struct Envelope<'a> {
    /// The version of hostspire that printed it.
    hostspire: &'static str,
    /// The version of this envelope.
    schema: u32,
    /// The command that produced it, such as `status` or `sync status`.
    command: &'a str,
    /// When it was produced, in UTC.
    generated_at: String,
    /// What the command found.
    data: &'a Value,
    /// What a person is told besides the result: warnings and the next step.
    notes: &'a [String],
}

/// What the command writes to standard output.
pub struct Output {
    stdout: BufWriter<Stdout>,
    style: Style,
    clock: Clock,
    json: bool,
}

/// An error of writing to standard output: a closed pipe is the reader's choice, and the rest is
/// a failure.
fn written(error: io::Error) -> CliError {
    if error.kind() == io::ErrorKind::BrokenPipe {
        CliError::Closed
    } else {
        CliError::Io {
            action: "the result cannot be written to standard output; check where it goes",
            source: error,
        }
    }
}

impl Output {
    /// Output for a terminal of this style, in JSON when `json` is set.
    #[must_use]
    pub fn new(style: Style, clock: Clock, json: bool) -> Output {
        Output {
            stdout: BufWriter::new(io::stdout()),
            style,
            clock,
            json,
        }
    }

    /// How the terminal shows text.
    #[must_use]
    pub fn style(&self) -> Style {
        self.style
    }

    /// The time zone of the screen.
    #[must_use]
    pub fn clock(&self) -> Clock {
        self.clock
    }

    /// Whether the result is JSON.
    #[must_use]
    pub fn json(&self) -> bool {
        self.json
    }

    /// A new empty page in the style of this terminal.
    #[must_use]
    pub fn page(&self) -> Page {
        Page::new(self.style)
    }

    /// Writes text as it is.
    ///
    /// # Errors
    ///
    /// [`CliError::Closed`] when the reader closed the pipe, and [`CliError::Io`] for any other failure.
    pub fn write(&mut self, text: &str) -> Result<(), CliError> {
        self.stdout.write_all(text.as_bytes()).map_err(written)
    }

    /// Writes text and ends the line.
    ///
    /// # Errors
    ///
    /// As [`Output::write`].
    pub fn line(&mut self, text: &str) -> Result<(), CliError> {
        self.write(text)?;
        self.write("\n")
    }

    /// Hands what is buffered to the system.
    ///
    /// # Errors
    ///
    /// As [`Output::write`].
    pub fn flush(&mut self) -> Result<(), CliError> {
        self.stdout.flush().map_err(written)
    }

    /// Starts the envelope of a command whose `data` is a long array written item by item, so that
    /// the result never has to fit in memory. Follow it with [`Output::array_item`] for each item
    /// and end it with [`Output::end_array`].
    ///
    /// # Errors
    ///
    /// As [`Output::write`], and [`CliError::Json`] when the head cannot be encoded.
    pub fn begin_array(&mut self, command: &str, now: OffsetDateTime) -> Result<(), CliError> {
        let head = format!(
            "{{\"hostspire\":{},\"schema\":{ENVELOPE_VERSION},\"command\":{},\"generated_at\":{},\"data\":[",
            serde_json::to_string(env!("CARGO_PKG_VERSION"))?,
            serde_json::to_string(command)?,
            serde_json::to_string(&format::utc(now))?,
        );
        self.write(&head)
    }

    /// Writes one item of the array that [`Output::begin_array`] started, on a line of its own.
    ///
    /// # Errors
    ///
    /// As [`Output::write`], and [`CliError::Json`] when the item cannot be encoded.
    pub fn array_item<T: Serialize>(&mut self, first: bool, item: &T) -> Result<(), CliError> {
        let text = serde_json::to_string(item)?;
        self.write(if first { "\n" } else { ",\n" })?;
        self.write(&text)
    }

    /// Closes the array and the envelope, with the `notes` that only the end of the walk knew.
    ///
    /// # Errors
    ///
    /// As [`Output::write`], and [`CliError::Json`] when the notes cannot be encoded.
    pub fn end_array(&mut self, items: u64, notes: &[String]) -> Result<(), CliError> {
        self.write(if items == 0 { "]" } else { "\n]" })?;
        self.write(",\"notes\":")?;
        let notes = serde_json::to_string(notes)?;
        self.write(&notes)?;
        self.write("}\n")?;
        self.flush()
    }

    /// Prints the result of a command: the page for a person, or the envelope with `data` for a
    /// script. `notes` go to standard error for a person and into the envelope for a script.
    ///
    /// # Errors
    ///
    /// As [`Output::write`], and [`CliError::Json`] when the envelope cannot be encoded.
    pub fn result(
        &mut self,
        command: &str,
        now: OffsetDateTime,
        data: &Value,
        page: &Page,
        notes: &[String],
    ) -> Result<(), CliError> {
        if self.json {
            let envelope = Envelope {
                hostspire: env!("CARGO_PKG_VERSION"),
                schema: ENVELOPE_VERSION,
                command,
                generated_at: format::utc(now),
                data,
                notes,
            };
            let mut text = serde_json::to_string(&envelope)?;
            text.push('\n');
            self.write(&text)?;
            return self.flush();
        }
        for line in page.lines() {
            self.line(line)?;
        }
        self.flush()?;
        for note in notes {
            note_line(note);
        }
        Ok(())
    }
}

/// Writes one line to standard error. A failure to write there cannot be reported anywhere else.
fn note_line(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

/// Tells the person something that is not the result: a warning or the next step.
pub fn note(text: &str) {
    note_line(text);
}

/// Prints the error of a command to standard error, with what the tools underneath said when the
/// person asked for more detail with `-v`.
pub fn error(error: &CliError, verbosity: u8) {
    note_line(&format!("error: {error}"));
    if verbosity > 0
        && let Some(detail) = error.detail()
    {
        note_line(&format!("detail: {detail}"));
    }
}

/// Prints what the argument parser has to say, which is the help or the version on standard output
/// and a mistake on standard error, and says how the process ends.
#[must_use]
pub fn arguments(error: &clap::Error) -> Exit {
    // A closed pipe while printing the help is the reader's choice.
    let _ = error.print();
    if error.use_stderr() {
        Exit::Usage
    } else {
        Exit::Success
    }
}
