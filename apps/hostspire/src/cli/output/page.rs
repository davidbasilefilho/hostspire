//! The text of a result, built line by line before it is written.

use super::style::Style;
use super::table::{Cell, Table, clean, text_width};

/// The lines of one result: titles, labelled values, tables and sentences.
#[derive(Debug, Clone)]
pub struct Page {
    style: Style,
    lines: Vec<String>,
}

impl Page {
    /// An empty page for a terminal of this style.
    #[must_use]
    pub fn new(style: Style) -> Page {
        Page {
            style,
            lines: Vec::new(),
        }
    }

    /// A title: bold on a terminal that shows it, always on a line of its own after a blank line.
    pub fn title(&mut self, text: &str) {
        self.blank();
        let line = self.style.bold(&clean(text));
        self.lines.push(line);
    }

    /// A blank line, unless the page is empty or already ends with one.
    pub fn blank(&mut self) {
        if self.lines.last().is_some_and(|line| !line.is_empty()) {
            self.lines.push(String::new());
        }
    }

    /// A sentence or any other line of text.
    pub fn text(&mut self, text: &str) {
        self.lines.push(clean(text));
    }

    /// Labelled values, with the values lined up: `Label:  value`.
    pub fn fields(&mut self, items: &[(&str, Cell)]) {
        let width = items
            .iter()
            .map(|(label, _)| text_width(label))
            .max()
            .unwrap_or(0);
        for (label, value) in items {
            let fill = width.saturating_sub(text_width(label));
            self.lines.push(format!(
                "{label}:{}  {}",
                " ".repeat(fill),
                value.painted(&self.style)
            ));
        }
    }

    /// A table: its header and one line for each row.
    pub fn table(&mut self, table: &Table) {
        let lines = table.render(&self.style);
        self.lines.extend(lines);
    }

    /// The lines of the page.
    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }
}
