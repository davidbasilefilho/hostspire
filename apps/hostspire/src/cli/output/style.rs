//! Colour, bold text and glyphs: what the terminal can show and what the person allows.
//!
//! Colour never carries meaning alone: every coloured word is also a word that says the same.
//! The choice follows the rules of terminals in this order: the `--color` flag, then `NO_COLOR`
//! (which removes colour and keeps bold), then `FORCE_COLOR`, then whether standard output is a
//! terminal that understands escape sequences.

use std::io::IsTerminal;

use crate::cli::args::ColorChoice;

/// What a coloured word says. Each tone always comes with a word that says the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Something is as it should be.
    Good,
    /// Something needs a look.
    Warn,
    /// Something is wrong.
    Bad,
    /// Something is missing or secondary.
    Quiet,
}

/// What the terminal shows: escape sequences, colour, Unicode glyphs and a width to fit.
#[derive(Debug, Clone, Copy)]
pub struct Style {
    ansi: bool,
    color: bool,
    unicode: bool,
    width: Option<usize>,
}

/// A variable of the environment that is set and not empty.
fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Whether the locale says UTF-8: the first of `LC_ALL`, `LC_CTYPE` and `LANG` that is set decides.
/// Without any of them only Windows is trusted, because its terminals show Unicode.
fn utf8_locale() -> bool {
    for name in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Some(value) = variable(name) {
            let value = value.to_ascii_lowercase();
            return value.contains("utf-8") || value.contains("utf8");
        }
    }
    cfg!(windows)
}

/// The width of the terminal, from `COLUMNS` when the shell exports it, and 80 otherwise.
fn columns() -> usize {
    variable("COLUMNS")
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|width| *width >= 20)
        .unwrap_or(80)
}

impl Style {
    /// The style for this terminal. `ascii` limits the glyphs to ASCII whatever the locale says.
    #[must_use]
    pub fn detect(choice: ColorChoice, ascii: bool) -> Style {
        Style::detect_on(choice, ascii, std::io::stdout().is_terminal())
    }

    /// The style for a stream that is a terminal or not, as `terminal` says: the questions go to
    /// standard error, which can be a terminal while standard output is a pipe.
    #[must_use]
    pub fn detect_on(choice: ColorChoice, ascii: bool, terminal: bool) -> Style {
        let dumb = variable("TERM").is_some_and(|term| term == "dumb");
        // The consoles of Windows show escape sequences only when they say so.
        let understands = !cfg!(windows)
            || [
                "WT_SESSION",
                "TERM",
                "COLORTERM",
                "ANSICON",
                "ConEmuANSI",
                "TERM_PROGRAM",
            ]
            .iter()
            .any(|name| variable(name).is_some());
        let forced = variable("FORCE_COLOR").is_some_and(|value| value != "0");
        let no_color = variable("NO_COLOR").is_some();
        let by_default = (terminal && !dumb && understands) || forced;
        let (ansi, color) = match choice {
            ColorChoice::Always => (true, true),
            ColorChoice::Never => (false, false),
            ColorChoice::Auto => (by_default, by_default && !no_color),
        };
        Style {
            ansi,
            color,
            unicode: !ascii && utf8_locale(),
            width: terminal.then(columns),
        }
    }

    /// A style with no escape sequences, ASCII only and no width limit, as piped output has.
    #[must_use]
    pub fn plain() -> Style {
        Style {
            ansi: false,
            color: false,
            unicode: false,
            width: None,
        }
    }

    /// Whether colour is shown.
    #[must_use]
    pub fn colored(&self) -> bool {
        self.color
    }

    /// Whether Unicode glyphs are shown.
    #[must_use]
    pub fn unicode(&self) -> bool {
        self.unicode
    }

    /// The width that text has to fit, which a terminal has and a pipe does not.
    #[must_use]
    pub fn width(&self) -> Option<usize> {
        self.width
    }

    /// `text` in the colour of `tone`, or unchanged where there is no colour.
    #[must_use]
    pub fn paint(&self, text: &str, tone: Tone) -> String {
        if !self.color {
            return text.to_owned();
        }
        let code = match tone {
            Tone::Good => "32",
            Tone::Warn => "33",
            Tone::Bad => "31",
            Tone::Quiet => "2",
        };
        format!("\u{1b}[{code}m{text}\u{1b}[0m")
    }

    /// `text` in bold, or unchanged where escape sequences are not shown.
    #[must_use]
    pub fn bold(&self, text: &str) -> String {
        if self.ansi {
            format!("\u{1b}[1m{text}\u{1b}[0m")
        } else {
            text.to_owned()
        }
    }

    /// The unit of a temperature.
    #[must_use]
    pub fn celsius(&self) -> &'static str {
        if self.unicode { "\u{b0}C" } else { "C" }
    }

    /// What marks a text that was cut short.
    #[must_use]
    pub fn ellipsis(&self) -> &'static str {
        if self.unicode { "\u{2026}" } else { "..." }
    }
}
