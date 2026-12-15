//! Aligned columns, measured in the cells that text takes on a terminal.
//!
//! Text from the system or from logs is untrusted: it never reaches the terminal with a control
//! character, so it cannot change colours or move the cursor. Width is measured in cells and not in
//! bytes or characters, so names in other scripts keep the columns straight.

use super::style::{Style, Tone};

/// Text with every control character replaced by a space.
#[must_use]
pub fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// How many cells a character takes: none for combining marks, two for wide scripts and emoji.
fn cell_width(c: char) -> usize {
    match u32::from(c) {
        0x0300..=0x036F | 0x200B..=0x200F | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F => {
            0
        }
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F900..=0x1F9FF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// Each character with its width. A character joined to the one before it by a zero width joiner
/// takes no cells of its own, so an emoji sequence counts once.
fn cells(text: &str) -> impl Iterator<Item = (char, usize)> + '_ {
    let mut joined = false;
    text.chars().map(move |c| {
        let width = if joined { 0 } else { cell_width(c) };
        joined = c == '\u{200d}';
        (c, width)
    })
}

/// The cells `text` takes on a terminal.
#[must_use]
pub fn text_width(text: &str) -> usize {
    cells(text).map(|(_, width)| width).sum()
}

/// `text` with spaces before it up to `width` cells, for the numbers of a stream whose lines are
/// written one at a time and so cannot be measured together.
#[must_use]
pub fn pad_left(text: &str, width: usize) -> String {
    format!(
        "{}{text}",
        " ".repeat(width.saturating_sub(text_width(text)))
    )
}

/// `text` cut to `width` cells, ending in `ellipsis` when something was cut off.
#[must_use]
pub fn truncate(text: &str, width: usize, ellipsis: &str) -> String {
    if text_width(text) <= width {
        return text.to_owned();
    }
    let room = width.saturating_sub(text_width(ellipsis));
    let mut out = String::new();
    let mut used = 0;
    for (c, cell) in cells(text) {
        if used + cell > room {
            break;
        }
        used += cell;
        out.push(c);
    }
    out.push_str(ellipsis);
    out
}

/// How the text of a column sits in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    /// Against the left edge, as words are.
    Left,
    /// Against the right edge, as numbers are.
    Right,
}

/// One column of a table.
#[derive(Debug, Clone)]
pub struct Column {
    header: String,
    align: Align,
    flexible: bool,
}

impl Column {
    /// A column of words.
    #[must_use]
    pub fn left(header: impl Into<String>) -> Column {
        Column {
            header: header.into(),
            align: Align::Left,
            flexible: false,
        }
    }

    /// A column of numbers.
    #[must_use]
    pub fn right(header: impl Into<String>) -> Column {
        Column {
            header: header.into(),
            align: Align::Right,
            flexible: false,
        }
    }

    /// Lets the column be cut short when the terminal is too narrow for the table.
    #[must_use]
    pub fn flexible(mut self) -> Column {
        self.flexible = true;
        self
    }
}

/// One value of a table, with the tone of the word when it has one.
#[derive(Debug, Clone)]
pub struct Cell {
    text: String,
    tone: Option<Tone>,
}

impl Cell {
    /// A value without a tone.
    #[must_use]
    pub fn plain(text: impl AsRef<str>) -> Cell {
        Cell {
            text: clean(text.as_ref()),
            tone: None,
        }
    }

    /// A value whose word is coloured by `tone` where the terminal shows colour.
    #[must_use]
    pub fn tone(text: impl AsRef<str>, tone: Tone) -> Cell {
        Cell {
            text: clean(text.as_ref()),
            tone: Some(tone),
        }
    }

    /// The text with its colour, for a terminal that shows it.
    #[must_use]
    pub fn painted(&self, style: &Style) -> String {
        match self.tone {
            Some(tone) => style.paint(&self.text, tone),
            None => self.text.clone(),
        }
    }
}

/// The narrowest a flexible column is made.
const LEAST_WIDTH: usize = 10;

/// Columns of values with a header, aligned for a terminal.
#[derive(Debug, Clone)]
pub struct Table {
    columns: Vec<Column>,
    rows: Vec<Vec<Cell>>,
}

impl Table {
    /// An empty table with these columns.
    #[must_use]
    pub fn new(columns: Vec<Column>) -> Table {
        Table {
            columns,
            rows: Vec::new(),
        }
    }

    /// Adds a row. A row with fewer cells than columns leaves the last ones empty.
    pub fn push(&mut self, row: Vec<Cell>) {
        self.rows.push(row);
    }

    /// The lines of the table: a header and one line for each row. On a terminal that is too narrow
    /// the flexible columns are cut short; in a pipe nothing is cut.
    #[must_use]
    pub fn render(&self, style: &Style) -> Vec<String> {
        let count = self.columns.len();
        let mut widths: Vec<usize> = self
            .columns
            .iter()
            .map(|column| text_width(&column.header))
            .collect();
        for row in &self.rows {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(text_width(&cell.text));
            }
        }
        if let Some(limit) = style.width() {
            let mut total = widths.iter().sum::<usize>() + 2 * count.saturating_sub(1);
            while total > limit {
                let widest = (0..count)
                    .filter(|&index| self.columns[index].flexible && widths[index] > LEAST_WIDTH)
                    .max_by_key(|&index| widths[index]);
                match widest {
                    Some(index) => {
                        widths[index] -= 1;
                        total -= 1;
                    }
                    None => break,
                }
            }
        }

        let mut lines = Vec::with_capacity(self.rows.len() + 1);
        let header: Vec<(String, Option<Tone>)> = self
            .columns
            .iter()
            .map(|column| (column.header.clone(), None))
            .collect();
        lines.push(self.line(style, &widths, &header, true));
        for row in &self.rows {
            let cells: Vec<(String, Option<Tone>)> = (0..count)
                .map(|index| match row.get(index) {
                    Some(cell) => (cell.text.clone(), cell.tone),
                    None => (String::new(), None),
                })
                .collect();
            lines.push(self.line(style, &widths, &cells, false));
        }
        lines
    }

    /// One line: each value cut to its column, padded by its alignment and joined by two spaces.
    fn line(
        &self,
        style: &Style,
        widths: &[usize],
        cells: &[(String, Option<Tone>)],
        header: bool,
    ) -> String {
        let last = self.columns.len().saturating_sub(1);
        let mut parts = Vec::with_capacity(cells.len());
        for (index, ((text, tone), column)) in cells.iter().zip(&self.columns).enumerate() {
            let shown = truncate(text, widths[index], style.ellipsis());
            let fill = widths[index].saturating_sub(text_width(&shown));
            let marked = if header {
                style.bold(&shown)
            } else {
                match tone {
                    Some(tone) => style.paint(&shown, *tone),
                    None => shown,
                }
            };
            parts.push(match column.align {
                Align::Left if index == last => marked,
                Align::Left => format!("{marked}{}", " ".repeat(fill)),
                Align::Right => format!("{}{marked}", " ".repeat(fill)),
            });
        }
        parts.join("  ").trim_end().to_owned()
    }
}
