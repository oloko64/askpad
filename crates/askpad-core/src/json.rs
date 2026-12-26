//! JSON helpers that work on text, so numbers, key order and duplicate keys
//! come out exactly as they went in.

use std::fmt;

use serde::de::IgnoredAny;

const INDENT: &str = "  ";
/// A server can send lists in lists in lists. Without limits, a body of 100 kB would
/// become several GB of spaces.
const MAX_INDENTED_DEPTH: usize = 100;
const MAX_INDENTS: usize = 256 * 1024 * 1024;

/// Why a text is not valid JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// Names the line too.
    pub text: String,
    /// Starts at 1. An empty text has none.
    pub line: Option<usize>,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

pub fn is_valid(text: &str) -> bool {
    serde_json::from_str::<IgnoredAny>(text).is_ok()
}

/// Whether a content type says that a text is one JSON value. The ones for many values,
/// such as `application/x-ndjson`, do not.
pub fn is_content_type(content_type: &str) -> bool {
    let kind = content_type.split(';').next().unwrap_or_default().trim();
    let kind = kind.to_ascii_lowercase();
    matches!(kind.as_str(), "application/json" | "text/json") || kind.ends_with("+json")
}

/// Indents JSON. Returns `None` if the text is not valid JSON.
pub fn format(text: &str) -> Option<String> {
    is_valid(text).then(|| reindent(text))
}

/// Like [`format`], but accepts `{{variables}}` where a value is expected.
pub fn format_template(text: &str) -> Result<String, Problem> {
    let (json, variables) = hide_variables(text);
    check(&json, text)?;
    let mut out = reindent(&json);
    for (placeholder, variable) in variables {
        out = out.replacen(&placeholder, &variable, 1);
    }
    Ok(out)
}

/// Explains why a body is not valid JSON, treating `{{variables}}` as values.
pub fn check_template(text: &str) -> Result<(), Problem> {
    check(&hide_variables(text).0, text)
}

fn check(json: &str, original: &str) -> Result<(), Problem> {
    if original.trim().is_empty() {
        return Err(Problem {
            text: "The body is empty".into(),
            line: None,
        });
    }
    match serde_json::from_str::<IgnoredAny>(json) {
        Ok(_) => Ok(()),
        // The column would point into the text with placeholders.
        Err(error) => {
            let text = error.to_string();
            let reason = text.split(" at line ").next().unwrap_or(&text);
            Err(Problem {
                text: format!("Line {}: {reason}", error.line()),
                line: Some(error.line()),
            })
        }
    }
}

/// Replaces variables outside strings with string placeholders.
fn hide_variables(text: &str) -> (String, Vec<(String, String)>) {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut variables = Vec::new();
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            i = string_end(bytes, i).min(bytes.len());
        } else if text[i..].starts_with("{{")
            && let Some(length) = text[i..].find("}}")
            && !text[i + 2..i + length].contains(['{', '"', '\n'])
        {
            let end = i + length + 2;
            let placeholder = format!("\"\\u0000{}\"", variables.len());
            out.push_str(&text[copied..i]);
            out.push_str(&placeholder);
            variables.push((placeholder, text[i..end].to_owned()));
            copied = end;
            i = end;
        } else {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out.push_str(&text[copied..]);
    (out, variables)
}

/// A value for reading and copying: a string without its quotes, everything else indented.
pub fn plain(value: &str) -> String {
    serde_json::from_str(value).unwrap_or_else(|_| reindent(value))
}

pub(crate) fn reindent(text: &str) -> String {
    reindent_within(text, MAX_INDENTS)
}

/// `indents` is how many levels can be written in total, over all lines.
fn reindent_within(text: &str, mut indents: usize) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() + text.len() / 2);
    let mut depth = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let end = string_end(bytes, i);
                out.push_str(&text[i..end]);
                i = end;
                continue;
            }
            open @ (b'{' | b'[') => {
                let next = skip_whitespace(bytes, i + 1);
                out.push(open as char);
                if matches!(bytes.get(next), Some(b'}' | b']')) {
                    out.push(bytes[next] as char);
                    i = next + 1;
                    continue;
                }
                depth += 1;
                newline(&mut out, depth, &mut indents);
            }
            close @ (b'}' | b']') => {
                depth -= 1;
                newline(&mut out, depth, &mut indents);
                out.push(close as char);
            }
            b',' => {
                out.push(',');
                newline(&mut out, depth, &mut indents);
            }
            b':' => out.push_str(": "),
            b' ' | b'\t' | b'\r' | b'\n' => {}
            // Outside strings, valid JSON is plain ASCII.
            other => out.push(other as char),
        }
        i += 1;
    }
    out
}

/// Removes the spaces and line breaks around values. The text must be valid JSON.
pub(crate) fn compact(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        i = match bytes[i] {
            b'"' => string_end(bytes, i).min(bytes.len()),
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
                continue;
            }
            _ => i + 1,
        };
        out.push_str(&text[start..i]);
    }
    out
}

fn newline(out: &mut String, depth: usize, indents: &mut usize) {
    let count = depth.min(MAX_INDENTED_DEPTH).min(*indents);
    *indents -= count;
    out.push('\n');
    for _ in 0..count {
        out.push_str(INDENT);
    }
}

pub(crate) fn skip_whitespace(bytes: &[u8], mut i: usize) -> usize {
    while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        i += 1;
    }
    i
}

/// Index just past the closing quote of the string that opens at `start`, or
/// the end of the input if the string is not closed.
pub(crate) fn string_end(bytes: &[u8], start: usize) -> usize {
    string_rest_end(bytes, start + 1).unwrap_or(bytes.len())
}

/// Like [`string_end`], but starts inside the string. `None` if it is not closed.
fn string_rest_end(bytes: &[u8], mut i: usize) -> Option<usize> {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    Key,
    String,
    Number,
    Literal,
    Punctuation,
    Text,
}

/// Splits one line of JSON into colored parts that cover the whole line.
/// It accepts incomplete JSON. With `in_string`, the line starts inside a string.
pub fn tokens(line: &str, in_string: bool) -> Vec<(Token, std::ops::Range<usize>)> {
    let bytes = line.as_bytes();
    let mut tokens: Vec<(Token, std::ops::Range<usize>)> = Vec::new();
    let mut i = 0;
    if in_string {
        i = string_rest_end(bytes, 0)
            .unwrap_or(bytes.len())
            .min(bytes.len());
        tokens.push((Token::String, 0..i));
    }
    while i < bytes.len() {
        let start = i;
        let token = match bytes[i] {
            b'"' => {
                i = string_end(bytes, i).min(bytes.len());
                if bytes.get(skip_whitespace(bytes, i)) == Some(&b':') {
                    Token::Key
                } else {
                    Token::String
                }
            }
            b'-' | b'0'..=b'9' => {
                while matches!(
                    bytes.get(i),
                    Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                ) {
                    i += 1;
                }
                Token::Number
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                i += 1;
                Token::Punctuation
            }
            _ => {
                while bytes.get(i).is_some_and(|b| {
                    !matches!(
                        b,
                        b'"' | b'-' | b'0'..=b'9' | b'{' | b'}' | b'[' | b']' | b',' | b':'
                    )
                }) {
                    i += 1;
                }
                match line[start..i].trim() {
                    "true" | "false" | "null" => Token::Literal,
                    _ => Token::Text,
                }
            }
        };
        match tokens.last_mut() {
            Some((last, range)) if *last == token && token == Token::Punctuation => range.end = i,
            _ => tokens.push((token, start..i)),
        }
    }
    tokens
}

/// Whether a line that starts in the given state ends inside a string.
pub(crate) fn ends_in_string(line: &str, in_string: bool) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut inside = in_string;
    loop {
        if inside {
            match string_rest_end(bytes, i) {
                Some(end) => i = end,
                None => return true,
            }
        }
        match bytes[i.min(bytes.len())..].iter().position(|b| *b == b'"') {
            Some(offset) => i += offset + 1,
            None => return false,
        }
        inside = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_nested_values() {
        assert_eq!(
            format(r#"{"a":[1,{"b":null}],"c":{},"d":[ ]}"#).unwrap(),
            "{\n  \"a\": [\n    1,\n    {\n      \"b\": null\n    }\n  ],\n  \"c\": {},\n  \"d\": []\n}"
        );
    }

    #[test]
    fn keeps_numbers_duplicates_and_escapes() {
        let text =
            r#"{"n":1.0000000000000000001,"n":12345678901234567890123,"s":"\"{,}: é 日本\\"}"#;
        let formatted = format(text).unwrap();
        assert!(formatted.contains("1.0000000000000000001"));
        assert!(formatted.contains("12345678901234567890123"));
        assert!(formatted.contains(r#""\"{,}: é 日本\\""#));
        assert_eq!(formatted.matches("\"n\"").count(), 2);
    }

    #[test]
    fn compact_keeps_the_text_of_values() {
        let text = "{ \"a b\" : [ 1.50 ,\r\n\t1e3 ],\n \"s\": \" \\\" é \" }";
        let expected = r#"{"a b":[1.50,1e3],"s":" \" é "}"#;
        assert_eq!(compact(text), expected);
        assert_eq!(compact(&format(text).unwrap()), expected);
    }

    #[test]
    fn formatting_twice_changes_nothing() {
        let once = format(r#"[{"a" : "b"} , true,-1e5]"#).unwrap();
        assert_eq!(format(&once).unwrap(), once);
    }

    #[test]
    fn deep_nesting_stays_small() {
        let nested = |depth: usize| format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
        let deep = nested(200_000);
        let formatted = super::format(&deep).unwrap();
        assert!(formatted.len() < 210 * deep.len(), "{}", formatted.len());
        assert_eq!(compact(&formatted), deep);

        // Up to the limit, every level is indented.
        let formatted = super::format(&nested(MAX_INDENTED_DEPTH)).unwrap();
        let widest = format!("\n{}1\n", INDENT.repeat(MAX_INDENTED_DEPTH));
        assert!(formatted.contains(&widest));
    }

    #[test]
    fn indentation_ends_when_there_is_too_much() {
        let text = "[[1,2,3]]";
        assert_eq!(reindent_within(text, 100), super::format(text).unwrap());
        let formatted = reindent_within(text, 4);
        assert_eq!(formatted, "[\n  [\n    1,\n  2,\n3\n]\n]");
        assert_eq!(compact(&formatted), text);
    }

    #[test]
    fn copied_strings_have_no_quotes() {
        assert_eq!(plain(r#""a\"\u00e9""#), "a\"é");
        assert_eq!(plain("1.50"), "1.50");
        assert_eq!(plain("[1]"), "[\n  1\n]");
    }

    #[test]
    fn rejects_invalid_json() {
        assert_eq!(format("{\"a\":}"), None);
        assert_eq!(format(""), None);
    }

    #[test]
    fn formats_around_variables() {
        assert_eq!(
            format_template(r#"{"id":{{id}},"n":"{{ name }}","l":[{{a}},{{b}}],"o":{"x":{{y}}}}"#)
                .unwrap(),
            "{\n  \"id\": {{id}},\n  \"n\": \"{{ name }}\",\n  \"l\": [\n    {{a}},\n    {{b}}\n  ],\n  \"o\": {\n    \"x\": {{y}}\n  }\n}"
        );
        assert!(format_template("{{body}}").is_ok());
        let problem = format_template("{\n  \"a\": \n}").unwrap_err();
        assert_eq!(problem.to_string(), "Line 3: expected value");
        assert_eq!(problem.line, Some(3));
        assert_eq!(check_template(" \n").unwrap_err().line, None);
        assert_eq!(
            check_template("{\"é\": {{x}},\n").unwrap_err().line,
            Some(2)
        );
        assert!(check_template("{\"é\": {{x}} }").is_ok());
        assert!(check_template("{{x").is_err());
    }

    #[test]
    fn tokens_cover_the_line() {
        let line = r#"  "key": [-1.5, true, "é\"x"], oops"#;
        let tokens = tokens(line, false);
        let joined: String = tokens.iter().map(|(_, r)| &line[r.clone()]).collect();
        assert_eq!(joined, line);
        let kinds: Vec<_> = tokens.iter().map(|(t, _)| *t).collect();
        assert!(kinds.contains(&Token::Key));
        assert!(kinds.contains(&Token::Number));
        assert!(kinds.contains(&Token::Literal));
        assert!(kinds.contains(&Token::String));
    }

    #[test]
    fn tokens_accept_broken_input() {
        for line in ["\"open", "\"end\\", "{{var}}", "\\", "é"] {
            for in_string in [false, true] {
                let joined: String = tokens(line, in_string)
                    .iter()
                    .map(|(_, r)| &line[r.clone()])
                    .collect();
                assert_eq!(joined, line);
            }
        }
    }

    #[test]
    fn tracks_strings_across_split_lines() {
        assert!(ends_in_string("{\"a\": \"long", false));
        assert!(ends_in_string("still long", true));
        assert!(!ends_in_string("end\", \"b\": 1", true));
        assert!(!ends_in_string("end\"", true));
    }
}
