//! Text split into rows, prepared once so a viewer only touches visible rows.

use std::ops::Range;

use regex::RegexBuilder;

use crate::{
    folding::{self, Part},
    json,
};

/// Longer lines are split into several rows, because laying out one row takes
/// time proportional to its length.
pub const MAX_ROW_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syntax {
    Plain,
    Json,
    /// Only for folding. It has no colors.
    Yaml,
}

impl Syntax {
    /// The syntax of a text that is not JSON.
    pub fn of_content_type(content_type: &str) -> Self {
        let kind = content_type.split(';').next().unwrap_or_default().trim();
        let name = kind.rsplit(['/', '+', '-', '.']).next().unwrap_or_default();
        let is_yaml = ["yaml", "yml"].iter().any(|y| name.eq_ignore_ascii_case(y));
        if is_yaml { Self::Yaml } else { Self::Plain }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Row {
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// Line number, or 0 if the row continues the line above.
    pub(crate) line: u32,
    in_string: bool,
}

#[derive(Debug)]
pub struct Document {
    text: String,
    syntax: Syntax,
    rows: Vec<Row>,
    widest: usize,
    lines: u32,
    parts: Vec<Part>,
}

impl Document {
    /// A text that cannot be folded.
    pub fn new(text: String, syntax: Syntax) -> Self {
        let mut document = Self {
            rows: Vec::with_capacity(text.len() / 32 + 1),
            text,
            syntax,
            widest: 0,
            lines: 0,
            parts: Vec::new(),
        };
        document.split_rows();
        document
    }

    /// Also finds the parts that can be folded.
    pub fn foldable(text: String, syntax: Syntax) -> Self {
        let mut document = Self::new(text, syntax);
        document.parts = folding::parts_of(&document.text, &document.rows, syntax);
        document
    }

    /// Formats the text if it is JSON, and leaves it as it is otherwise.
    pub fn pretty(text: String) -> Self {
        match json::format(&text) {
            Some(formatted) => Self::foldable(formatted, Syntax::Json),
            None => Self::new(text, Syntax::Plain),
        }
    }

    fn split_rows(&mut self) {
        let mut start = 0;
        for line in self.text.split('\n') {
            self.lines += 1;
            let next = start + line.len() + 1;
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut in_string = false;
            let mut rest = line;
            let mut offset = start;
            let mut number = self.lines;
            loop {
                let (row, chars) = split_at_char(rest, MAX_ROW_CHARS);
                self.widest = self.widest.max(chars);
                self.rows.push(Row {
                    start: offset,
                    end: offset + row.len(),
                    line: number,
                    in_string,
                });
                rest = &rest[row.len()..];
                if rest.is_empty() {
                    break;
                }
                if self.syntax == Syntax::Json {
                    in_string = json::ends_in_string(row, in_string);
                }
                offset += row.len();
                number = 0;
            }
            start = next;
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn syntax(&self) -> Syntax {
        self.syntax
    }

    /// The parts that can be folded, in the order of their first rows.
    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// Number of rows. Always at least one.
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn line_count(&self) -> u32 {
        self.lines
    }

    /// Length in characters of the widest row.
    pub fn widest_row(&self) -> usize {
        self.widest
    }

    pub fn row_text(&self, row: usize) -> &str {
        &self.text[self.row_range(row)]
    }

    pub fn row_range(&self, row: usize) -> Range<usize> {
        self.rows[row].start..self.rows[row].end
    }

    /// Line number starting at 1, or `None` if the row continues a long line.
    pub fn line_number(&self, row: usize) -> Option<u32> {
        Some(self.rows[row].line).filter(|line| *line != 0)
    }

    /// Whether the row starts inside a JSON string that was split.
    pub fn starts_in_string(&self, row: usize) -> bool {
        self.rows[row].in_string
    }

    /// The row that contains a byte offset.
    pub fn row_at(&self, offset: usize) -> usize {
        self.rows
            .partition_point(|row| row.start <= offset)
            .saturating_sub(1)
    }
}

/// One row for each line.
pub(crate) fn lines(text: &str) -> Vec<Row> {
    let mut start = 0;
    let lines = text.split('\n').zip(1..);
    let rows = lines.map(|(text, line)| {
        let row = Row {
            start,
            end: start + text.strip_suffix('\r').unwrap_or(text).len(),
            line,
            in_string: false,
        };
        start += text.len() + 1;
        row
    });
    rows.collect()
}

/// The places of `needle` in a text, without regard to upper and lower case. Stops at the
/// limit.
pub fn find(text: &str, needle: &str, limit: usize) -> Vec<Range<usize>> {
    let pattern = RegexBuilder::new(&regex::escape(needle))
        .case_insensitive(true)
        .build();
    match pattern {
        Ok(pattern) if !needle.is_empty() => {
            let matches = pattern.find_iter(text).take(limit);
            matches.map(|found| found.range()).collect()
        }
        _ => Vec::new(),
    }
}

/// Splits after `max` characters. Also returns the length of the first part.
fn split_at_char(text: &str, max: usize) -> (&str, usize) {
    if text.len() <= max && text.is_ascii() {
        return (text, text.len());
    }
    match text.char_indices().nth(max) {
        Some((index, _)) => (&text[..index], max),
        None => (text, text.chars().count()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_text_in_any_case() {
        let text = "Äpfel a.b\nAXB äpfel";
        let find = |needle: &str| -> Vec<_> {
            let found = super::find(text, needle, 10);
            found.into_iter().map(|r| &text[r]).collect()
        };
        assert_eq!(find("äPFEL"), ["Äpfel", "äpfel"]);
        assert_eq!(find("a.b"), ["a.b"]);
        assert_eq!(find("b\na"), ["b\nA"]);
        assert!(find("").is_empty() && find("(").is_empty());
        assert_eq!(super::find(text, "a", 1).len(), 1);
    }

    #[test]
    fn splits_lines_and_drops_carriage_returns() {
        let document = Document::new("one\r\n\ntwo\n".into(), Syntax::Plain);
        let rows: Vec<_> = (0..document.row_count())
            .map(|r| document.row_text(r))
            .collect();
        assert_eq!(rows, ["one", "", "two", ""]);
        assert_eq!(document.line_count(), 4);
    }

    #[test]
    fn empty_text_has_one_row() {
        let document = Document::new(String::new(), Syntax::Plain);
        assert_eq!(document.row_count(), 1);
        assert_eq!(document.row_text(0), "");
        assert_eq!(document.row_at(0), 0);
    }

    #[test]
    fn long_lines_continue_on_unnumbered_rows() {
        let text = format!("{}\nend", "é".repeat(MAX_ROW_CHARS * 2 + 5));
        let document = Document::new(text.clone(), Syntax::Plain);
        assert_eq!(document.row_count(), 4);
        assert_eq!(document.widest_row(), MAX_ROW_CHARS);
        let numbers: Vec<_> = (0..4).map(|r| document.line_number(r)).collect();
        assert_eq!(numbers, [Some(1), None, None, Some(2)]);
        let joined: String = (0..3).map(|r| document.row_text(r)).collect();
        assert_eq!(joined, text.lines().next().unwrap());
    }

    #[test]
    fn split_json_strings_stay_strings() {
        let text = format!(r#"{{"key":"{}","n":1}}"#, "x".repeat(MAX_ROW_CHARS * 2));
        let document = Document::pretty(text);
        let row = (0..document.row_count())
            .find(|r| document.line_number(*r).is_none())
            .unwrap();
        assert!(document.starts_in_string(row));
        assert!(!document.starts_in_string(document.row_count() - 1));
    }

    #[test]
    fn finds_the_row_of_an_offset() {
        let document = Document::new("ab\ncd\nef".into(), Syntax::Plain);
        assert_eq!(document.row_at(0), 0);
        assert_eq!(document.row_at(2), 0);
        assert_eq!(document.row_at(3), 1);
        assert_eq!(document.row_at(8), 2);
    }

    #[test]
    fn yaml_is_recognized_by_its_content_type() {
        for (content_type, syntax) in [
            ("application/yaml", Syntax::Yaml),
            ("text/x-yaml; charset=utf-8", Syntax::Yaml),
            ("Application/vnd.oai.openapi+YAML;version=3.1", Syntax::Yaml),
            ("text/vnd.yaml", Syntax::Yaml),
            ("application/x-yml", Syntax::Yaml),
            ("text/plain", Syntax::Plain),
            ("text/plain; name=a.yaml", Syntax::Plain),
            ("application/notyaml", Syntax::Plain),
            ("", Syntax::Plain),
        ] {
            assert_eq!(
                Syntax::of_content_type(content_type),
                syntax,
                "{content_type}"
            );
        }
    }

    #[test]
    fn text_that_is_not_json_is_unchanged() {
        let document = Document::pretty("<html>".into());
        assert_eq!(document.syntax(), Syntax::Plain);
        assert_eq!(document.text(), "<html>");
    }
}
