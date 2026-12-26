//! The parts of a text that can be folded into one row, and which of them are.
//!
//! The parts come from the text itself. It can be damaged, cut off, or nested deeper than
//! the stack allows.

use crate::document::{Row, Syntax, lines};

const NONE: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Items,
    Lines,
}

/// An object, a list or a text with several lines. Two parts never overlap, unless one is
/// inside the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    first: u32,
    last: u32,
    count: u32,
    /// The index of the part around this one, or [`NONE`].
    parent: u32,
    unit: Unit,
    /// The bracket at the end if it is hidden too, or 0.
    end: u8,
    is_root: bool,
}

impl Part {
    fn new(first: u32, unit: Unit, is_root: bool) -> Self {
        Self {
            first,
            last: 0,
            count: 0,
            parent: NONE,
            unit,
            end: 0,
            is_root,
        }
    }

    /// The row that stays when the part is folded.
    pub fn first_row(&self) -> usize {
        self.first as usize
    }

    pub fn last_row(&self) -> usize {
        self.last as usize
    }

    /// What is shown after the first row when the part is folded, such as ` … ] 128 items`.
    pub fn summary(&self) -> String {
        let end = match self.end {
            0 => String::new(),
            end => format!("{} ", char::from(end)),
        };
        let unit = match (self.unit, self.count) {
            (Unit::Items, 1) => "item",
            (Unit::Items, _) => "items",
            (Unit::Lines, 1) => "line",
            (Unit::Lines, _) => "lines",
        };
        format!(" … {end}{} {unit}", self.count)
    }
}

/// The part that starts in a row.
pub fn part_at(parts: &[Part], row: usize) -> Option<usize> {
    parts.binary_search_by_key(&row, Part::first_row).ok()
}

/// The parts of a text whose rows are its lines, however long they are.
pub fn parts_of_lines(text: &str, syntax: Syntax) -> Vec<Part> {
    parts_of(text, &lines(text), syntax)
}

pub(crate) fn parts_of(text: &str, rows: &[Row], syntax: Syntax) -> Vec<Part> {
    match syntax {
        Syntax::Plain => Vec::new(),
        Syntax::Json => json_parts(text, rows),
        Syntax::Yaml => yaml_parts(text, rows),
    }
}

fn finish(mut parts: Vec<Part>) -> Vec<Part> {
    parts.retain(|part| part.last > part.first);
    parts.shrink_to_fit();
    let mut around: Vec<u32> = Vec::new();
    for index in 0..parts.len() {
        while let Some(parent) = around.last()
            && parts[*parent as usize].last < parts[index].first
        {
            around.pop();
        }
        parts[index].parent = around.last().copied().unwrap_or(NONE);
        around.push(index as u32);
    }
    parts
}

fn json_parts(text: &str, rows: &[Row]) -> Vec<Part> {
    let mut finder = JsonFinder::default();
    for (index, row) in rows.iter().enumerate() {
        finder.row = index as u32;
        if row.line != 0 {
            finder.start_line();
        }
        for byte in &text.as_bytes()[row.start..row.end] {
            finder.read(*byte);
        }
    }
    finder.row = rows.len() as u32;
    finder.start_line();
    finish(finder.parts)
}

struct Bracket {
    /// The place in the list of parts. Only the outermost bracket that is open at the end of
    /// a line has one, because a line has one arrow.
    part: Option<usize>,
    /// The first row of its line.
    line: u32,
    count: u32,
    is_list: bool,
    expects_item: bool,
}

#[derive(Default)]
struct JsonFinder {
    parts: Vec<Part>,
    open: Vec<Bracket>,
    open_lists: usize,
    row: u32,
    line: u32,
    /// The part that starts in this line, while it is open.
    started: Option<usize>,
    /// A part that ends in this line. The line is only hidden if nothing else is in it.
    ended: Option<(usize, u8)>,
    in_string: bool,
    is_escaped: bool,
}

impl JsonFinder {
    fn start_line(&mut self) {
        if let Some((part, end)) = self.ended.take() {
            self.parts[part].last = self.row - 1;
            self.parts[part].end = end;
        }
        self.line = self.row;
        self.started = None;
        // A string cannot have a line break, so a damaged one ends here.
        self.in_string = false;
        self.is_escaped = false;
    }

    fn read(&mut self, byte: u8) {
        if self.in_string {
            match byte {
                _ if self.is_escaped => self.is_escaped = false,
                b'\\' => self.is_escaped = true,
                b'"' => self.in_string = false,
                _ => {}
            }
            return;
        }
        match byte {
            b' ' | b'\t' | b'\r' => return,
            b',' => {
                if let Some(around) = self.open.last_mut() {
                    around.expects_item = true;
                }
                return;
            }
            _ => {}
        }
        if let Some((part, _)) = self.ended.take() {
            self.parts[part].last = self.line - 1;
        }
        match byte {
            b'}' | b']' => self.close(byte),
            b':' => {}
            _ => {
                if let Some(around) = self.open.last_mut()
                    && std::mem::take(&mut around.expects_item)
                {
                    around.count += 1;
                }
                match byte {
                    b'{' | b'[' => self.open(byte == b'['),
                    b'"' => self.in_string = true,
                    _ => {}
                }
            }
        }
    }

    fn open(&mut self, is_list: bool) {
        let part = self.started.is_none().then_some(self.parts.len());
        if part.is_some() {
            let is_root = self.open.is_empty();
            self.parts.push(Part::new(self.row, Unit::Items, is_root));
            self.started = part;
        }
        self.open_lists += usize::from(is_list);
        self.open.push(Bracket {
            part,
            line: self.line,
            count: 0,
            is_list,
            expects_item: true,
        });
    }

    fn close(&mut self, byte: u8) {
        let is_list = byte == b']';
        let open_objects = self.open.len() - self.open_lists;
        if (if is_list {
            self.open_lists
        } else {
            open_objects
        }) == 0
        {
            return;
        }
        while let Some(bracket) = self.open.pop() {
            self.open_lists -= usize::from(bracket.is_list);
            let is_same_line = bracket.line == self.line;
            if is_same_line && let Some(part) = bracket.part {
                self.parts.truncate(part);
                self.started = None;
            }
            // Others in between were never closed.
            if bracket.is_list == is_list {
                if let Some(part) = bracket.part
                    && !is_same_line
                    && bracket.count > 0
                {
                    self.parts[part].count = bracket.count;
                    self.ended = Some((part, byte));
                }
                return;
            }
        }
    }
}

/// Goes by the indentation, without understanding everything that YAML allows.
fn yaml_parts(text: &str, rows: &[Row]) -> Vec<Part> {
    let mut finder = YamlFinder::default();
    let mut row = 0;
    while row < rows.len() {
        let after = rows[row + 1..].iter().take_while(|row| row.line == 0);
        let last = row + after.count();
        finder.read(
            &text[rows[row].start..rows[last].end],
            Place {
                row: row as u32,
                last_row: last as u32,
                line: rows[row].line,
            },
        );
        row = last + 1;
    }
    finder.close_all();
    finish(finder.parts)
}

#[derive(Clone, Copy)]
struct Place {
    row: u32,
    last_row: u32,
    line: u32,
}

/// A key or an item of a list, with everything that belongs to it.
struct Node {
    part: usize,
    indent: usize,
    line: u32,
    /// The last row and line that belong to it.
    last: (u32, u32),
    count: u32,
    /// Where its entries start, and whether they are items of a list.
    entries: Option<(usize, bool)>,
    is_text: bool,
    /// The items of a list can be as far to the left as the key.
    takes_items: bool,
}

#[derive(Default)]
struct YamlFinder {
    parts: Vec<Part>,
    open: Vec<Node>,
    /// The smallest indentation of a text after `|` or `>`, while it lasts.
    block: Option<usize>,
}

impl YamlFinder {
    fn read(&mut self, line: &str, place: Place) {
        let content = line.trim_start_matches(' ');
        let indent = line.len() - content.len();
        let content = content.trim();
        if content.is_empty() {
            return;
        }
        let after_marker = (indent == 0)
            .then_some(content)
            .and_then(|text| text.strip_prefix("---").or(text.strip_prefix("...")))
            .filter(|rest| rest.is_empty() || rest.starts_with([' ', '\t']));
        if let Some(rest) = after_marker {
            self.close_all();
            self.block = is_block_start(bare(rest)).then_some(0);
            return;
        }
        if self.block.is_some_and(|least| indent >= least) {
            self.extend(self.open.len(), place);
            return;
        }
        self.block = None;
        if content.starts_with('#') {
            let around = self.open.partition_point(|node| node.indent < indent);
            self.extend(around, place);
            return;
        }

        let is_item = after_dash(content).is_some();
        while let Some(node) = self.open.last() {
            if node.indent < indent || node.indent == indent && is_item && node.takes_items {
                break;
            }
            self.close();
        }
        self.extend(self.open.len(), place);
        let has_key = after_key(content).is_some();
        if let Some(around) = self.open.last_mut() {
            if around.entries.is_none() && !is_item && !has_key {
                around.is_text = true;
            }
            if around.is_text {
                return;
            }
            let entries = around.entries.get_or_insert((indent, is_item));
            if *entries == (indent, is_item) {
                around.count += 1;
            }
        }
        if is_item || has_key {
            self.open(content, indent, place);
        }
    }

    fn open(&mut self, content: &str, indent: usize, place: Place) {
        let mut rest = content;
        let mut column = indent;
        let mut last_dash = indent;
        let mut entries = None;
        while let Some(after) = after_dash(rest) {
            if rest.len() < content.len() {
                entries.get_or_insert((column, true));
            }
            last_dash = column;
            column += rest.len() - after.len();
            rest = after;
        }
        let is_item = rest.len() < content.len();
        let value = after_key(rest);
        if is_item && value.is_some() {
            entries.get_or_insert((column, false));
        }
        let bare = bare(value.unwrap_or(rest));
        if is_block_start(bare) {
            self.block = Some(1 + if value.is_some() { column } else { last_dash });
        }
        let part = self.parts.len();
        self.parts.push(Part::new(place.row, Unit::Items, false));
        self.open.push(Node {
            part,
            indent,
            line: place.line,
            last: (place.last_row, place.line),
            count: u32::from(entries.is_some()),
            entries,
            is_text: entries.is_none() && !bare.is_empty(),
            takes_items: !is_item && bare.is_empty(),
        });
    }

    /// Adds a line to the innermost of the first nodes. The ones around it get it when it
    /// is closed.
    fn extend(&mut self, nodes: usize, place: Place) {
        if let Some(node) = self.open[..nodes].last_mut() {
            node.last = node.last.max((place.last_row, place.line));
        }
    }

    fn close(&mut self) {
        let Some(node) = self.open.pop() else {
            return;
        };
        if let Some(around) = self.open.last_mut() {
            around.last = around.last.max(node.last);
        }
        let (last_row, last_line) = node.last;
        let part = &mut self.parts[node.part];
        if node.is_text {
            part.unit = Unit::Lines;
            part.count = last_line - node.line;
        } else {
            part.count = node.count;
        }
        if last_line > node.line && part.count > 0 {
            part.last = last_row;
        } else if node.part + 1 == self.parts.len() {
            self.parts.pop();
        }
    }

    fn close_all(&mut self) {
        while !self.open.is_empty() {
            self.close();
        }
    }
}

/// The rest of an item of a list.
fn after_dash(content: &str) -> Option<&str> {
    let rest = content.strip_prefix('-')?;
    let is_item = rest.is_empty() || rest.starts_with([' ', '\t']);
    is_item.then(|| rest.trim_start())
}

/// The value after a key. It can be empty.
fn after_key(content: &str) -> Option<&str> {
    if content.starts_with(['"', '\'']) {
        let mut ends = content[1..].match_indices([content.as_bytes()[0] as char]);
        return ends.find_map(|(end, _)| {
            let rest = content[end + 2..].trim_start().strip_prefix(':')?;
            let is_key = rest.is_empty() || rest.starts_with([' ', '\t']);
            is_key.then(|| rest.trim_start())
        });
    }
    if content.starts_with(['{', '[', '#']) {
        return None;
    }
    let mut before = ' ';
    for (index, c) in content.char_indices() {
        let rest = &content[index + c.len_utf8()..];
        match c {
            ':' if rest.is_empty() || rest.starts_with([' ', '\t']) => {
                return Some(rest.trim_start());
            }
            '#' if before.is_whitespace() => return None,
            _ => before = c,
        }
    }
    None
}

/// A value without the comment, tag and anchor in front of it.
fn bare(value: &str) -> &str {
    let mut value = value.trim_start();
    while value.starts_with(['&', '!']) {
        let end = value.find([' ', '\t']).unwrap_or(value.len());
        value = value[end..].trim_start();
    }
    if value.starts_with('#') { "" } else { value }
}

/// Whether a value is only the start of a text with several lines, such as `|` or `>-`.
fn is_block_start(value: &str) -> bool {
    value.strip_prefix(['|', '>']).is_some_and(|rest| {
        let rest = rest.trim_start_matches(['+', '-', '1', '2', '3', '4', '5', '6', '7', '8', '9']);
        let comment = rest.trim_start();
        comment.is_empty() || comment.starts_with('#') && comment.len() < rest.len()
    })
}

/// Rows that are not shown, because a part that starts in the row above them is folded.
#[derive(Debug, Clone, Copy)]
struct Gap {
    first: u32,
    last: u32,
    /// How many rows are hidden above it.
    before: u32,
}

/// Which parts are folded, and the way between the rows of the document and the rows on
/// the screen. The ways only search in the gaps, so they are fast in both directions.
#[derive(Debug, Clone, Default)]
pub struct Folds {
    /// One bit for each part. Parts inside a folded part keep theirs.
    folded: Vec<u64>,
    gaps: Vec<Gap>,
    hidden: u32,
}

impl Folds {
    pub fn is_empty(&self) -> bool {
        self.gaps.is_empty()
    }

    pub fn is_folded(&self, part: usize) -> bool {
        let word = self.folded.get(part / 64);
        word.is_some_and(|word| word & (1 << (part % 64)) != 0)
    }

    pub fn new(parts: &[Part], is_folded: impl Fn(&Part) -> bool) -> Self {
        let mut folds = Self::default();
        folds.folded.resize(parts.len().div_ceil(64), 0);
        for (index, part) in parts.iter().enumerate() {
            folds.folded[index / 64] |= u64::from(is_folded(part)) << (index % 64);
        }
        folds.find_gaps(parts);
        folds
    }

    pub fn toggle(&mut self, parts: &[Part], part: usize) {
        self.folded.resize(parts.len().div_ceil(64), 0);
        self.folded[part / 64] ^= 1 << (part % 64);
        self.find_gaps(parts);
    }

    /// Leaves the outermost level open.
    pub fn fold_all(&mut self, parts: &[Part]) {
        *self = Self::new(parts, |part| !part.is_root);
    }

    pub fn unfold_all(&mut self) {
        *self = Self::default();
    }

    /// Opens every part that hides a row.
    pub fn reveal(&mut self, parts: &[Part], row: usize) {
        if self.gap_around(row).is_some() {
            let before = parts.partition_point(|part| part.first_row() < row);
            let mut next = before.checked_sub(1);
            while let Some(index) = next {
                let part = &parts[index];
                if part.last_row() >= row {
                    self.folded[index / 64] &= !(1 << (index % 64));
                }
                next = (part.parent != NONE).then_some(part.parent as usize);
            }
            self.find_gaps(parts);
        }
    }

    fn find_gaps(&mut self, parts: &[Part]) {
        self.gaps.clear();
        self.hidden = 0;
        let mut shown_from = 0;
        for (index, word) in self.folded.iter().enumerate() {
            let mut word = *word;
            while word != 0 {
                let part = &parts[index * 64 + word.trailing_zeros() as usize];
                word &= word - 1;
                if part.first >= shown_from {
                    self.gaps.push(Gap {
                        first: part.first,
                        last: part.last,
                        before: self.hidden,
                    });
                    self.hidden += part.last - part.first;
                    shown_from = part.last + 1;
                }
            }
        }
    }

    /// The hidden rows, each group with the row above it that stays.
    pub fn gaps(&self) -> impl Iterator<Item = (usize, usize)> {
        let gaps = self.gaps.iter();
        gaps.map(|gap| (gap.first as usize, gap.last as usize))
    }

    /// The group that hides a row, or `None` if the row is shown.
    pub fn gap_around(&self, row: usize) -> Option<(usize, usize)> {
        let above = self.gaps.partition_point(|gap| (gap.first as usize) < row);
        let gap = self.gaps[above.checked_sub(1)?];
        (row <= gap.last as usize).then_some((gap.first as usize, gap.last as usize))
    }

    pub fn hidden_rows(&self) -> usize {
        self.hidden as usize
    }

    /// The row on the screen for a row of the document. A hidden row is at the row that its
    /// part is folded into.
    pub fn screen_row(&self, row: usize) -> usize {
        let above = self.gaps.partition_point(|gap| (gap.first as usize) < row);
        match above.checked_sub(1).map(|index| self.gaps[index]) {
            None => row,
            Some(gap) if row <= gap.last as usize => (gap.first - gap.before) as usize,
            Some(gap) => row - (gap.before + gap.last - gap.first) as usize,
        }
    }

    pub fn document_row(&self, screen_row: usize) -> usize {
        let above = self
            .gaps
            .partition_point(|gap| ((gap.first - gap.before) as usize) < screen_row);
        match above.checked_sub(1).map(|index| self.gaps[index]) {
            None => screen_row,
            Some(gap) => screen_row + (gap.before + gap.last - gap.first) as usize,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Document;

    /// The rows on the screen.
    fn shown(document: &Document, folds: &Folds) -> String {
        let rows = 0..document.row_count() - folds.hidden_rows();
        let rows = rows.map(|screen_row| {
            let row = folds.document_row(screen_row);
            let part = part_at(document.parts(), row).filter(|part| folds.is_folded(*part));
            let summary = part.map(|part| document.parts()[part].summary());
            format!("{}{}", document.row_text(row), summary.unwrap_or_default())
        });
        rows.collect::<Vec<_>>().join("\n")
    }

    /// Folds one part after the other, each alone, and returns their first rows.
    fn each_folded(text: &str, syntax: Syntax) -> Vec<String> {
        let document = Document::foldable(text.into(), syntax);
        let parts = document.parts();
        let fold = |part| {
            let mut folds = Folds::default();
            folds.toggle(parts, part);
            let screen = shown(&document, &folds);
            let row = folds.screen_row(parts[part].first_row());
            screen.lines().nth(row).unwrap().trim_start().to_owned()
        };
        (0..parts.len()).map(fold).collect()
    }

    fn all_folded(text: &str, syntax: Syntax) -> String {
        let document = Document::foldable(text.into(), syntax);
        let mut folds = Folds::default();
        folds.fold_all(document.parts());
        shown(&document, &folds)
    }

    const ORDERS: &str = r#"{
  "orders": [
    {
      "id": 1,
      "tags": []
    },
    {
      "id": 2
    }
  ],
  "none": {},
  "text": "[ { \" ] ["
}"#;

    #[test]
    fn parts_of_lines_do_not_split_long_lines() {
        let long = "x".repeat(500);
        let text = format!("{{\r\n\"{long}\": [\n1\n]\n}}");
        let parts = parts_of_lines(&text, Syntax::Json);
        let rows: Vec<_> = parts
            .iter()
            .map(|p| (p.first_row(), p.last_row()))
            .collect();
        assert_eq!(rows, [(0, 4), (1, 3)]);
        let yaml = parts_of_lines(&format!("a: {long}\nb:\n  - 1\n"), Syntax::Yaml);
        assert_eq!((yaml[0].first_row(), yaml[0].last_row()), (1, 2));
        assert_eq!(parts_of_lines(&text, Syntax::Plain), []);

        let folds = Folds::new(&parts, |part| part.first_row() == 1);
        assert_eq!(folds.gaps().collect::<Vec<_>>(), [(1, 3)]);
        let around: Vec<_> = (0..5).map(|row| folds.gap_around(row).is_some()).collect();
        assert_eq!(around, [false, false, true, true, false]);
    }

    #[test]
    fn objects_and_lists_are_folded_into_one_row() {
        assert_eq!(
            each_folded(ORDERS, Syntax::Json),
            [
                "{ … } 3 items",
                "\"orders\": [ … ] 2 items",
                "{ … } 2 items",
                "{ … } 1 item",
            ]
        );
        assert_eq!(each_folded("[\n\n]", Syntax::Json), [""; 0]);
        assert_eq!(each_folded("[1, [2], {}]", Syntax::Json), [""; 0]);
        assert_eq!(Document::new(ORDERS.into(), Syntax::Json).parts(), []);
    }

    #[test]
    fn folding_all_leaves_the_outermost_level_open() {
        assert_eq!(
            all_folded(ORDERS, Syntax::Json),
            "{\n  \"orders\": [ … ] 2 items\n  \"none\": {},\n  \"text\": \"[ { \\\" ] [\"\n}"
        );
    }

    #[test]
    fn a_line_with_something_else_is_not_hidden() {
        let text = "[{\n  \"a\": 1\n}, {\n  \"b\": [1,\n    2], \"c\": 3\n}]";
        assert_eq!(
            each_folded(text, Syntax::Json),
            ["[{ … ] 2 items", "}, { … 2 items"]
        );
        let text = "[\n  {\n    \"a\": 1 } ,\n  2, [ 3,\n  4 ]\n]";
        assert_eq!(
            all_folded(text, Syntax::Json),
            "[\n  { … } 1 item\n  2, [ 3, … ] 2 items\n]"
        );
    }

    #[test]
    fn damaged_json_is_folded_where_it_is_complete() {
        for (text, expected) in [
            (
                "{\n  \"a\": [\n    1\n  ],\n  \"b\": [\n    2",
                "\"a\": [ … ] 1 item",
            ),
            ("{\n\"a\": [\n1\n}", "{ … } 1 item"),
            ("]\n}\n[\n\"open\n]", "[ … ] 1 item"),
            ("[\n{{id}},\n{{name}}\n]", "[ … ] 2 items"),
        ] {
            assert_eq!(each_folded(text, Syntax::Json), [expected], "{text}");
        }
    }

    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        const DEPTH: usize = 200_000;
        let text = format!("{}1\n{}", "[\n".repeat(DEPTH), "]\n".repeat(DEPTH));
        let document = Document::foldable(text, Syntax::Json);
        let parts = document.parts();
        assert_eq!(parts.len(), DEPTH);
        let mut folds = Folds::default();
        folds.fold_all(parts);
        assert_eq!(folds.hidden_rows(), document.row_count() - 4);
        folds.reveal(parts, DEPTH);
        assert!(folds.is_empty());
        let open = "{\"a\":[\n".repeat(DEPTH);
        for end in ["", "}", "]", "}\n]\n"] {
            Document::foldable(format!("{open}{}", end.repeat(DEPTH)), Syntax::Json);
        }
    }

    #[test]
    fn yaml_is_folded_by_its_indentation() {
        let text = "\
# about
name: demo
servers:
- host: a.io # first
  ports:
    - 80

    - 443
  # the end of the first
- host: b.io
labels:
  app: web

  # not a key: here
  \"tier: x\": front
# about the next
empty:
list:
  - - 1
    - 2
  - plain
  -
    a: 1
---
second:
  a: &anchor
    b: http://a.io:80
";
        assert_eq!(
            each_folded(text, Syntax::Yaml),
            [
                "servers: … 2 items",
                "- host: a.io # first … 2 items",
                "ports: … 2 items",
                "labels: … 2 items",
                "list: … 3 items",
                "- - 1 … 2 items",
                "- … 1 item",
                "second: … 1 item",
                "a: &anchor … 1 item",
            ]
        );
        assert_eq!(
            all_folded(text, Syntax::Yaml),
            "# about\nname: demo\nservers: … 2 items\nlabels: … 2 items\n# about the next\n\
             empty:\nlist: … 3 items\n---\nsecond: … 1 item\n"
        );
    }

    #[test]
    fn yaml_texts_belong_to_their_key() {
        let text = "\
script: |
  # a line
  if: [ {

  - done
folded: >-  # comment
    one

pipe: a | b
steps:
  - run: |
      key: 1
      - item
    name: x
  - |2
    text
quoted: \"one
  two: 2
  - three\"
--- |
top: 1
# text
";
        assert_eq!(
            each_folded(text, Syntax::Yaml),
            [
                "script: | … 4 lines",
                "folded: >-  # comment … 1 line",
                "steps: … 2 items",
                "- run: | … 2 items",
                "- |2 … 1 line",
                "quoted: \"one … 2 lines",
            ]
        );
    }

    #[test]
    fn yaml_can_be_strange() {
        for text in [
            "",
            "-",
            ":",
            "\"",
            "''",
            "- - -",
            "\t- a\n\tb:\n",
            "é: é\n é",
            "|\n a",
            "---",
            "- ? a\n  : b",
        ] {
            Document::foldable(text.into(), Syntax::Yaml);
        }
        let deep: Vec<_> = (0..2_000).map(|n| " ".repeat(n) + "a:").collect();
        let deep = deep.join("\n");
        let document = Document::foldable(deep, Syntax::Yaml);
        assert_eq!(document.parts().len(), 1_999);
        let long = format!(
            "a: {}\nb:\n  - {}\n    c",
            "x".repeat(900),
            "y ".repeat(900)
        );
        assert_eq!(each_folded(&long, Syntax::Yaml).len(), 2);
    }

    #[test]
    fn rows_are_found_in_both_directions() {
        let mut seed = 7_u32;
        let mut random = |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) % below
        };
        for round in 0..300 {
            let mut text = String::new();
            for _ in 0..60 {
                let pieces = [
                    "{", "}", "[", "]", ",", "\n", "\n", "\"", "1", "- ", "a: ", "a:\n", "  ",
                    "|\n", "#",
                ];
                text.push_str(pieces[random(pieces.len() as u32) as usize]);
            }
            let syntax = if round % 2 == 0 {
                Syntax::Json
            } else {
                Syntax::Yaml
            };
            let document = Document::foldable(text.clone(), syntax);
            let parts = document.parts();
            for pair in parts.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                assert!(
                    a.first < b.first && (b.first > a.last || b.last <= a.last),
                    "{text}"
                );
            }
            let mut folds = Folds::default();
            for _ in 0..4 {
                if parts.is_empty() {
                    break;
                }
                folds.toggle(parts, random(parts.len() as u32) as usize);
                let is_hidden = |row: usize| {
                    parts.iter().enumerate().any(|(index, part)| {
                        folds.is_folded(index) && part.first_row() < row && row <= part.last_row()
                    })
                };
                let visible: Vec<_> = (0..document.row_count())
                    .filter(|row| !is_hidden(*row))
                    .collect();
                assert_eq!(
                    visible.len(),
                    document.row_count() - folds.hidden_rows(),
                    "{text}"
                );
                for (screen_row, row) in visible.iter().enumerate() {
                    assert_eq!(folds.document_row(screen_row), *row, "{text}");
                    let next = visible
                        .get(screen_row + 1)
                        .copied()
                        .unwrap_or(document.row_count());
                    for row in *row..next {
                        assert_eq!(folds.screen_row(row), screen_row, "{text}");
                    }
                }
                let row = random(document.row_count() as u32) as usize;
                let mut opened = folds.clone();
                opened.reveal(parts, row);
                assert_eq!(opened.document_row(opened.screen_row(row)), row, "{text}");
            }
        }
    }
}
