//! Asking a person: whether a question may be asked at all, what a question looks like, and the
//! two ways of drawing it.
//!
//! A question is asked only on a terminal that a person is using: standard input and standard
//! error are both terminals, the terminal is not `dumb` and the result is not JSON. Everywhere else
//! [`Interaction::prompter`] gives nothing, and a command that misses an answer fails with a usage
//! error that names the flag, as it always did.
//!
//! The questions go to standard error, so that standard output holds the result alone. They are
//! drawn by [`screen`] (the `demand` library) only where colour and Unicode are both on; with
//! `--color never`, `NO_COLOR`, `--ascii` or a locale that is not UTF-8 they are plain lines, which
//! are also what a screen reader and a terminal that records its scrollback handle best.

mod line;
mod screen;

use std::io::{self, IsTerminal};

use super::args::ColorChoice;
use super::output::{self, Style};

/// The widest that the help of a question is written, so that it fits a terminal of 80 columns.
const HELP_WIDTH: usize = 76;

/// `text` broken between words into lines of at most [`HELP_WIDTH`] characters: a terminal breaks a
/// longer line in the middle of a word. A word that is longer stays whole.
fn wrapped(text: &str) -> String {
    let mut lines = String::new();
    let mut width = 0;
    for word in text.split_whitespace() {
        let length = word.chars().count();
        if width > 0 && width + 1 + length > HELP_WIDTH {
            lines.push('\n');
            width = 0;
        } else if width > 0 {
            lines.push(' ');
            width += 1;
        }
        lines.push_str(word);
        width += length;
    }
    lines
}

/// Why a question has no answer.
#[derive(Debug)]
pub enum Asked {
    /// The person pressed Ctrl+C or Escape, or closed the input.
    Cancelled,
    /// The terminal cannot be read or written.
    Io(io::Error),
}

/// Says whether a text is an answer, and if not why. It is a plain function because the `demand`
/// library takes nothing else, and it needs nothing but the text.
pub type Check = fn(&str) -> Result<(), &'static str>;

/// What a person can be asked. Every method takes the question, a line that says what the answer
/// changes, and what the answer is when the person only confirms.
pub trait Prompter {
    /// A yes or no question, `default` first.
    ///
    /// # Errors
    ///
    /// [`Asked::Cancelled`] when the person cancels and [`Asked::Io`] when the terminal fails.
    fn confirm(&mut self, title: &str, help: &str, default: bool) -> Result<bool, Asked>;

    /// One of `options`, given as its position; `default` is the position that is preselected.
    ///
    /// # Errors
    ///
    /// As [`Prompter::confirm`].
    fn select(
        &mut self,
        title: &str,
        help: &str,
        options: &[String],
        default: usize,
    ) -> Result<usize, Asked>;

    /// A line of text that `check` accepts; a text that it refuses is asked for again with the
    /// reason it gives.
    ///
    /// # Errors
    ///
    /// As [`Prompter::confirm`].
    fn text(&mut self, title: &str, help: &str, check: Check) -> Result<String, Asked>;
}

/// How the questions are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drawing {
    /// The `demand` library: colour, a moving cursor and keys to choose with.
    Screen,
    /// Plain lines that the person answers by typing.
    Lines,
}

/// What the terminal and the person's choices say about asking.
#[derive(Debug, Clone, Copy)]
pub struct Facts {
    /// Standard input is a terminal.
    pub stdin_terminal: bool,
    /// Standard error is a terminal, which is where the questions are drawn.
    pub stderr_terminal: bool,
    /// The result is JSON, which a script reads.
    pub json: bool,
    /// `TERM` is `dumb`: no cursor movement or colour can be drawn.
    pub dumb: bool,
    /// Colour is on for standard error.
    pub color: bool,
    /// Unicode glyphs are on for standard error.
    pub unicode: bool,
}

/// How to ask, or `None` when nothing may be asked.
#[must_use]
pub fn drawing_for(facts: Facts) -> Option<Drawing> {
    if facts.json || facts.dumb || !facts.stdin_terminal || !facts.stderr_terminal {
        None
    } else if facts.color && facts.unicode {
        Some(Drawing::Screen)
    } else {
        Some(Drawing::Lines)
    }
}

/// Whether and how a command may ask, decided once at the start.
#[derive(Debug, Clone, Copy)]
pub struct Interaction {
    drawing: Option<Drawing>,
}

impl Interaction {
    /// The interaction that this process, its terminal and the flags allow.
    #[must_use]
    pub fn detect(json: bool, choice: ColorChoice, ascii: bool) -> Interaction {
        let stderr_terminal = io::stderr().is_terminal();
        let style = Style::detect_on(choice, ascii, stderr_terminal);
        Interaction {
            drawing: drawing_for(Facts {
                stdin_terminal: io::stdin().is_terminal(),
                stderr_terminal,
                json,
                dumb: std::env::var("TERM").is_ok_and(|term| term == "dumb"),
                color: style.colored(),
                unicode: style.unicode(),
            }),
        }
    }

    /// Whether a question may be asked.
    #[must_use]
    pub fn can_ask(self) -> bool {
        self.drawing.is_some()
    }

    /// The way to ask, or `None` when nothing may be asked.
    #[must_use]
    pub fn prompter(self) -> Option<Box<dyn Prompter>> {
        match self.drawing? {
            Drawing::Screen => Some(Box::new(screen::Screen)),
            Drawing::Lines => Some(Box::new(line::Lines::terminal())),
        }
    }

    /// Says that something that takes seconds has started, where a person watches. A script
    /// receives nothing, so its standard error stays what it was.
    pub fn working(self, what: &str) {
        if self.can_ask() {
            output::note(what);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            stdin_terminal: true,
            stderr_terminal: true,
            json: false,
            dumb: false,
            color: true,
            unicode: true,
        }
    }

    // Mistake caught: a question asked where nobody can answer it or where a script reads the
    // result, which would hang a pipeline or corrupt its input; each missing condition is checked
    // alone so that dropping any one of them fails.
    #[test]
    fn nothing_is_asked_without_a_terminal_on_both_streams_or_with_json_or_a_dumb_terminal() {
        let without = [
            Facts {
                stdin_terminal: false,
                ..facts()
            },
            Facts {
                stderr_terminal: false,
                ..facts()
            },
            Facts {
                json: true,
                ..facts()
            },
            Facts {
                dumb: true,
                ..facts()
            },
        ];
        for facts in without {
            assert_eq!(drawing_for(facts), None, "{facts:?}");
        }
        assert_eq!(drawing_for(facts()), Some(Drawing::Screen));
    }

    // Mistake caught: help that a terminal of 80 columns breaks in the middle of a word, or that
    // loses or joins words where it is broken.
    #[test]
    fn help_is_broken_between_words_and_keeps_all_of_them() {
        let help = "Recording from every login keeps one history of what you play, build and work on. It needs no administrator rights.";
        let broken = wrapped(help);
        assert!(broken.lines().count() > 1);
        assert!(broken.lines().all(|line| line.len() <= HELP_WIDTH));
        assert_eq!(broken.replace('\n', " "), help);
    }

    // Mistake caught: the library drawing colour or glyphs that the person turned off with
    // `--color never`, `NO_COLOR` or `--ascii`, which the flags promise never to happen.
    #[test]
    fn without_colour_or_unicode_the_questions_are_plain_lines() {
        for facts in [
            Facts {
                color: false,
                ..facts()
            },
            Facts {
                unicode: false,
                ..facts()
            },
        ] {
            assert_eq!(drawing_for(facts), Some(Drawing::Lines), "{facts:?}");
        }
    }
}
