//! Finds the path of a place in JSON text, and the place of a path. It works on the
//! text, because `serde_json::Value` changes large and exact numbers.

use std::{borrow::Cow, collections::HashMap, fmt, ops::Range};

use serde_json_path::{NormalizedPath, PathElement};

use crate::json::{skip_whitespace, string_end};

/// `serde_json` reads nothing that is nested deeper.
const MAX_DEPTH: usize = 127;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Name(String),
    Index(usize),
}

/// The way to one value. It is shown as a `JSONPath`, such as `$.items[0].id`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Location(Vec<Step>);

impl Location {
    pub fn steps(&self) -> &[Step] {
        &self.0
    }

    /// The last name on the way, such as `id`.
    pub fn name(&self) -> Option<&str> {
        self.0.iter().rev().find_map(|step| match step {
            Step::Name(name) => Some(name.as_str()),
            Step::Index(_) => None,
        })
    }

    pub(crate) fn join(&self, rest: &[Step]) -> Self {
        Self([&self.0, rest].concat())
    }
}

impl From<&NormalizedPath<'_>> for Location {
    fn from(path: &NormalizedPath<'_>) -> Self {
        let step = |element: &PathElement| match element {
            PathElement::Name(name) => Step::Name((*name).to_owned()),
            PathElement::Index(index) => Step::Index(*index),
        };
        Self(path.iter().map(step).collect())
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("$")?;
        for step in &self.0 {
            match step {
                Step::Index(index) => write!(f, "[{index}]")?,
                Step::Name(name) if is_plain(name) => write!(f, ".{name}")?,
                Step::Name(name) => {
                    f.write_str("['")?;
                    for c in name.chars() {
                        match c {
                            '\'' | '\\' => write!(f, "\\{c}")?,
                            '\0'..='\x1f' => write!(f, "\\u{:04x}", u32::from(c))?,
                            c => write!(f, "{c}")?,
                        }
                    }
                    f.write_str("']")?;
                }
            }
        }
        Ok(())
    }
}

fn is_plain(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The innermost value at a byte offset, and its range. The text must be valid JSON.
/// `None` if no path leads there, because a later key has the same name.
pub fn location_at(text: &str, offset: usize) -> Option<(Location, Range<usize>)> {
    let bytes = text.as_bytes();
    let (location, start) = find_value(bytes, nearest_value(bytes, offset))?;
    let range = ranges_of(bytes, std::slice::from_ref(&location)).pop()??;
    (range.start == start).then_some((location, range))
}

/// Before a value, this is its start. After it, this is its last character.
fn nearest_value(text: &[u8], offset: usize) -> usize {
    let mut i = offset.min(text.len());
    while matches!(text.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    while i > 0 && matches!(text.get(i), None | Some(b'\r' | b'\n' | b',')) {
        i -= 1;
    }
    i
}

/// A list or an object that is not closed yet.
struct Open {
    start: usize,
    /// The current name in an object.
    name: Option<Range<usize>>,
    is_object: bool,
    expects_name: bool,
    index: usize,
}

/// The way to the value at an offset, and where the value starts. It does not call
/// itself, because a response can be nested deeper than the stack allows.
fn find_value(text: &[u8], offset: usize) -> Option<(Location, usize)> {
    let mut open: Vec<Open> = Vec::new();
    let mut i = 0;
    loop {
        let byte = *text.get(i)?;
        match byte {
            b'{' | b'[' => {
                if i >= offset {
                    return Some((way(text, &open)?, i));
                }
                open.push(Open {
                    start: i,
                    name: None,
                    is_object: byte == b'{',
                    expects_name: byte == b'{',
                    index: 0,
                });
                i += 1;
            }
            b'}' | b']' => {
                let closed = open.pop()?;
                if i >= offset {
                    return Some((way(text, &open)?, closed.start));
                }
                i += 1;
            }
            b',' => {
                let last = open.last_mut()?;
                last.index += 1;
                last.expects_name = last.is_object;
                i += 1;
            }
            b':' | b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            _ => {
                let end = value_end(text, i);
                match open.last_mut() {
                    Some(last) if last.expects_name => {
                        last.expects_name = false;
                        last.name = Some(i..end);
                        if offset <= end {
                            let colon = skip_whitespace(text, end);
                            let start = skip_whitespace(text, colon + 1);
                            return Some((way(text, &open)?, start));
                        }
                    }
                    _ if offset < end => return Some((way(text, &open)?, i)),
                    _ => {}
                }
                i = end;
            }
        }
    }
}

fn way(text: &[u8], open: &[Open]) -> Option<Location> {
    if open.len() > MAX_DEPTH {
        return None;
    }
    let step = |open: &Open| match (&open.name, open.is_object) {
        (Some(name), true) => Some(Step::Name(read_name(&text[name.clone()])?.into_owned())),
        (None, true) => None,
        (_, false) => Some(Step::Index(open.index)),
    };
    open.iter().map(step).collect::<Option<_>>().map(Location)
}

/// The places that are looked for, as a tree. It has one entry for each step.
#[derive(Default)]
struct Wanted<'a> {
    /// Positions in the list of results.
    results: Vec<usize>,
    names: HashMap<&'a str, Wanted<'a>>,
    items: HashMap<usize, Wanted<'a>>,
}

impl Wanted<'_> {
    fn forget(&self, found: &mut [Option<Range<usize>>]) {
        for result in &self.results {
            found[*result] = None;
        }
        for inner in self.names.values().chain(self.items.values()) {
            inner.forget(found);
        }
    }
}

/// The ranges of many values, in one pass over the text. The text must be valid JSON.
/// If a name is there twice, the last one counts, as in `serde_json`.
pub fn ranges_of(text: &[u8], locations: &[Location]) -> Vec<Option<Range<usize>>> {
    let mut wanted = Wanted::default();
    for (result, location) in locations.iter().enumerate() {
        let mut inner = &mut wanted;
        for step in location.steps() {
            inner = match step {
                Step::Name(name) => inner.names.entry(name).or_default(),
                Step::Index(index) => inner.items.entry(*index).or_default(),
            };
        }
        inner.results.push(result);
    }
    let mut found = vec![None; locations.len()];
    let start = skip_whitespace(text, 0);
    if start < text.len() {
        visit(text, start, &wanted, &mut found);
    }
    found
}

/// Returns the end of the value.
fn visit(
    text: &[u8],
    start: usize,
    wanted: &Wanted<'_>,
    found: &mut [Option<Range<usize>>],
) -> usize {
    let end = match text[start] {
        b'{' if !wanted.names.is_empty() => visit_items(text, start, wanted, found),
        b'[' if !wanted.items.is_empty() => visit_items(text, start, wanted, found),
        _ => value_end(text, start),
    };
    for result in &wanted.results {
        found[*result] = Some(start..end);
    }
    end
}

fn visit_items(
    text: &[u8],
    start: usize,
    wanted: &Wanted<'_>,
    found: &mut [Option<Range<usize>>],
) -> usize {
    let is_object = text[start] == b'{';
    let mut index = 0;
    let mut i = skip_whitespace(text, start + 1);
    while let Some(byte) = text.get(i) {
        match byte {
            b'}' | b']' => return i + 1,
            b',' => {
                index += 1;
                i = skip_whitespace(text, i + 1);
                continue;
            }
            _ => {}
        }
        let inner = if is_object {
            let end = string_end(text, i);
            let name = read_name(&text[i..end]);
            let colon = skip_whitespace(text, end);
            i = skip_whitespace(text, colon + 1);
            name.and_then(|name| wanted.names.get(name.as_ref()))
        } else {
            wanted.items.get(&index)
        };
        i = match inner {
            Some(inner) if i < text.len() => {
                inner.forget(found);
                visit(text, i, inner, found)
            }
            _ => value_end(text, i),
        };
        i = skip_whitespace(text, i);
    }
    text.len()
}

fn value_end(text: &[u8], start: usize) -> usize {
    let mut i = start;
    match text.get(start) {
        Some(b'"') => return string_end(text, start),
        Some(b'{' | b'[') => {
            let mut depth = 0;
            while let Some(byte) = text.get(i) {
                match byte {
                    b'"' => {
                        i = string_end(text, i);
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => depth -= 1,
                    _ => {}
                }
                i += 1;
                if depth == 0 {
                    break;
                }
            }
        }
        _ => {
            i += 1;
            while text.get(i).is_some_and(|byte| {
                !matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
            }) {
                i += 1;
            }
        }
    }
    i.min(text.len())
}

/// Reads a name with its quotes.
fn read_name(text: &[u8]) -> Option<Cow<'_, str>> {
    if text.contains(&b'\\') {
        return serde_json::from_slice(text).ok().map(Cow::Owned);
    }
    let inner = text.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
    std::str::from_utf8(inner).ok().map(Cow::Borrowed)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use serde_json_path::JsonPath;

    use super::*;
    use crate::json;

    const EXAMPLE: &str = r#"{
        "data": { "items": [{ "id": 1.50 }, [], {}, [[true, null]], "a, b "] },
        "with-dash": 1e3, "": { "a.b": "x\"y" }, "it's \\ \u0001 \n": [1],
        "\u00e9 日本": "é", "0": 7, "last": false
    }"#;

    #[test]
    fn places_and_paths_are_opposites() {
        let formatted = json::format(EXAMPLE).unwrap();
        for text in [EXAMPLE.to_owned(), json::compact(EXAMPLE), formatted] {
            let value: Value = serde_json::from_str(&text).unwrap();
            let every = JsonPath::parse("$..*").unwrap().query_located(&value);
            let locations: Vec<_> = every.locations().map(Location::from).collect();
            assert_eq!(locations.len(), 19);
            let ranges = ranges_of(text.as_bytes(), &locations);
            for ((location, range), found) in locations.iter().zip(ranges).zip(every.nodes()) {
                let range = range.unwrap();
                let there: Value = serde_json::from_str(&text[range.clone()]).unwrap();
                assert_eq!(there, *found, "{location}");
                let expected = Some((location.clone(), range.clone()));
                assert_eq!(location_at(&text, range.start), expected, "{location}");
                // The path means the same to a query.
                let path = JsonPath::parse(&location.to_string()).unwrap();
                let queried = path.query_located(&value).exactly_one().unwrap();
                assert_eq!(Location::from(queried.location()), *location);
            }
        }
    }

    #[test]
    fn every_offset_has_a_value() {
        let text = json::format(EXAMPLE).unwrap();
        for offset in 0..=text.len() + 1 {
            assert!(location_at(&text, offset).is_some(), "{offset}");
        }
        assert_eq!(location_at("", 0), None);
    }

    #[test]
    fn places_near_a_value_belong_to_it() {
        let text = "{\n  \"id\": 12,\n  \"list\": [\n    5\n  ],\n  \"b\": 1\n}";
        let at = |part: &str, add: usize| {
            let offset = text.find(part).unwrap() + add;
            location_at(text, offset).unwrap().0.to_string()
        };
        assert_eq!(at("  \"id", 0), "$.id");
        for add in 0..=9 {
            assert_eq!(at("\"id", add), "$.id", "{add}");
        }
        assert_eq!(at("[", 0), "$.list");
        assert_eq!(at("[", 1), "$.list");
        assert_eq!(at("    5", 0), "$.list[0]");
        assert_eq!(at("]", 0), "$.list");
        assert_eq!(at("],", 2), "$.list");
        assert_eq!(at("{", 1), "$");
        assert_eq!(at("\n}", 1), "$");
    }

    #[test]
    fn a_name_that_comes_again_hides_the_first() {
        let text = r#"{"a":{"b":1},"a":{"c":2},"d":3,"d":[4]}"#;
        assert_eq!(location_at(text, text.find('1').unwrap()), None);
        assert_eq!(location_at(text, text.find('3').unwrap()), None);
        let (location, range) = location_at(text, text.find('4').unwrap()).unwrap();
        assert_eq!(
            (location.to_string().as_str(), &text[range]),
            ("$.d[0]", "4")
        );
    }

    #[test]
    fn deep_and_broken_texts_do_no_harm() {
        let depth = 200_000;
        let deep = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert_eq!(location_at(&deep, depth), None);
        let (location, range) = location_at(&deep, 0).unwrap();
        assert_eq!((location, range), (Location::default(), 0..2 * depth));
        for text in [
            "{", "[1", "{\"a", "{\"a\"", "{\"a\":", "}", ",", ":", "{]", "\"\\",
        ] {
            for offset in 0..=text.len() {
                location_at(text, offset);
            }
            let inside = Location(vec![Step::Name("a".into())]);
            ranges_of(text.as_bytes(), &[inside]);
        }
    }
}
