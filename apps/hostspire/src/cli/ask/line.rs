//! Questions as plain lines: the question is printed, the person types the answer and presses
//! Enter. Nothing is redrawn and no key is read raw, so whatever was answered stays in the
//! scrollback and the terminal is never left in another mode.
//!
//! The end of the input (Ctrl+D, or Ctrl+Z on Windows) cancels. Ctrl+C ends the process at the
//! system's own hands, which is clean here because nothing has been changed yet.

use std::io::{self, BufRead, Stderr, StdinLock, Write};

use super::{Asked, Prompter};

/// Plain lines read from `input` and written to `output`.
pub struct Lines<R, W> {
    input: R,
    output: W,
}

impl Lines<StdinLock<'static>, Stderr> {
    /// Questions on standard error, answers from standard input.
    #[must_use]
    pub fn terminal() -> Self {
        Lines {
            input: io::stdin().lock(),
            output: io::stderr(),
        }
    }
}

/// What a typed answer to a yes or no question means: `Some(None)` for an empty answer, which
/// takes the default, and `None` for an answer that is neither.
fn parse_yes_no(answer: &str) -> Option<Option<bool>> {
    match answer.trim().to_lowercase().as_str() {
        "" => Some(None),
        "y" | "yes" => Some(Some(true)),
        "n" | "no" => Some(Some(false)),
        _ => None,
    }
}

impl<R: BufRead, W: Write> Lines<R, W> {
    /// Prints `text` and a line break.
    fn say(&mut self, text: &str) -> Result<(), Asked> {
        writeln!(self.output, "{text}").map_err(Asked::Io)
    }

    /// Prints the prompt and reads one line, without its line break.
    fn read(&mut self, prompt: &str) -> Result<String, Asked> {
        write!(self.output, "{prompt}").map_err(Asked::Io)?;
        self.output.flush().map_err(Asked::Io)?;
        let mut line = String::new();
        if self.input.read_line(&mut line).map_err(Asked::Io)? == 0 {
            return Err(Asked::Cancelled);
        }
        Ok(line.trim().to_owned())
    }

    /// Prints the title, then the help when there is one.
    fn heading(&mut self, title: &str, help: &str) -> Result<(), Asked> {
        self.say("")?;
        self.say(title)?;
        if help.is_empty() {
            Ok(())
        } else {
            self.say(help)
        }
    }
}

impl<R: BufRead, W: Write> Prompter for Lines<R, W> {
    fn confirm(&mut self, title: &str, help: &str, default: bool) -> Result<bool, Asked> {
        self.heading(title, help)?;
        let hint = if default { "[Y/n]" } else { "[y/N]" };
        loop {
            let answer = self.read(&format!("Answer yes or no {hint}: "))?;
            match parse_yes_no(&answer) {
                Some(Some(yes)) => return Ok(yes),
                Some(None) => return Ok(default),
                None => self.say("Type y or n.")?,
            }
        }
    }

    fn select(
        &mut self,
        title: &str,
        help: &str,
        options: &[String],
        default: usize,
    ) -> Result<usize, Asked> {
        self.heading(title, help)?;
        for (index, option) in options.iter().enumerate() {
            self.say(&format!("  {}) {option}", index + 1))?;
        }
        loop {
            let answer = self.read(&format!(
                "Choose 1 to {} [{}]: ",
                options.len(),
                default + 1
            ))?;
            if answer.is_empty() {
                return Ok(default);
            }
            match answer.parse::<usize>() {
                Ok(number) if (1..=options.len()).contains(&number) => return Ok(number - 1),
                _ => self.say(&format!("Type a number from 1 to {}.", options.len()))?,
            }
        }
    }

    fn text(
        &mut self,
        title: &str,
        help: &str,
        check: &dyn Fn(&str) -> Result<(), &'static str>,
    ) -> Result<String, Asked> {
        self.heading(title, help)?;
        loop {
            let answer = self.read("> ")?;
            match check(&answer) {
                Ok(()) => return Ok(answer),
                Err(reason) => self.say(&format!("{reason}; try again."))?,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn lines(typed: &str) -> Lines<Cursor<Vec<u8>>, Vec<u8>> {
        Lines {
            input: Cursor::new(typed.as_bytes().to_vec()),
            output: Vec::new(),
        }
    }

    // Mistake caught: a closed input (a pipe that ended, Ctrl+D) being taken as "press Enter", which
    // would apply every default to a person who is no longer there.
    #[test]
    fn the_end_of_the_input_cancels_instead_of_taking_the_default() {
        assert!(matches!(
            lines("").confirm("Install?", "", true),
            Err(Asked::Cancelled)
        ));
        assert!(matches!(
            lines("").select("Which?", "", &["a".to_owned()], 0),
            Err(Asked::Cancelled)
        ));
    }

    // Mistake caught: an empty answer ignoring the default that the screen announced, or a wrong
    // answer being accepted as one of the two instead of asked again.
    #[test]
    fn an_empty_answer_takes_the_default_and_a_wrong_one_is_asked_again() {
        assert!(!lines("\n").confirm("Share?", "", false).unwrap());
        assert!(lines("maybe\ny\n").confirm("Share?", "", false).unwrap());
        let options = ["no".to_owned(), "gh".to_owned(), "address".to_owned()];
        assert_eq!(lines("\n").select("How?", "", &options, 1).unwrap(), 1);
        assert_eq!(
            lines("0\n4\n3\n").select("How?", "", &options, 0).unwrap(),
            2
        );
    }

    // Mistake caught: a text that the check refuses being returned, so that a mistyped address
    // would reach the synchronisation instead of being asked again.
    #[test]
    fn a_text_that_the_check_refuses_is_asked_again_with_the_reason() {
        let mut asking = lines("bad\ngood\n");
        let text = asking
            .text("Name?", "", &|text: &str| {
                if text == "good" {
                    Ok(())
                } else {
                    Err("it is not good")
                }
            })
            .unwrap();
        assert_eq!(text, "good");
        let printed = String::from_utf8(asking.output).unwrap();
        assert!(printed.contains("it is not good"), "{printed}");
    }
}
