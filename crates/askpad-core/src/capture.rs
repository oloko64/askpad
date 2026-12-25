//! Takes values out of a response, so that later requests can use them.

use std::collections::BTreeMap;

use serde_json::{Value, value::RawValue};
use serde_json_path::{JsonPath, NormalizedPath, PathElement};

use crate::{
    http::Response,
    json,
    model::{Capture, CaptureSource},
};

/// The variables and their new values, or why there is none.
pub fn run(captures: &[Capture], response: &Response) -> Vec<(String, Result<String, String>)> {
    let mut json = None;
    captures
        .iter()
        .filter(|capture| capture.enabled && !capture.variable.trim().is_empty())
        .map(|capture| {
            let value = match &capture.source {
                CaptureSource::Header(name) => response
                    .header(name.trim())
                    .map(str::to_owned)
                    .ok_or_else(|| format!("The response has no header {name}")),
                CaptureSource::Body(_) if response.is_event_stream() => {
                    Err("The response is a stream of events. Only its headers can be used".into())
                }
                CaptureSource::Body(path) => json
                    .get_or_insert_with(|| {
                        serde_json::from_slice(&response.body.bytes)
                            .map_err(|error| format!("The body is not JSON: {error}"))
                    })
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|json| find(json, &response.body.bytes, path)),
            };
            (capture.variable.trim().to_owned(), value)
        })
        .collect()
}

/// `text` is what `json` was read from.
fn find(json: &Value, text: &[u8], path: &str) -> Result<String, String> {
    let path = path.trim();
    let full = if path.starts_with('$') {
        path.to_owned()
    } else if path.starts_with('[') {
        format!("${path}")
    } else {
        format!("$.{path}")
    };
    let parsed = JsonPath::parse(&full).map_err(|error| format!("{path}: {error}"))?;
    let found = parsed.query_located(json);
    let Some(found) = found.first() else {
        return Err(format!("The body has nothing at {full}"));
    };
    match found.node() {
        Value::Null => Err(format!("The value at {full} is null")),
        Value::String(text) => Ok(text.clone()),
        Value::Bool(value) => Ok(value.to_string()),
        // `Value` rounds large and exact numbers.
        Value::Number(_) | Value::Array(_) | Value::Object(_) => original(text, found.location())
            .map(json::compact)
            .map_err(|error| format!("The value at {full} cannot be read: {error}")),
    }
}

/// The value at a place, as it is written in the text.
fn original<'a>(text: &'a [u8], place: &NormalizedPath) -> serde_json::Result<&'a str> {
    let mut value: &RawValue = serde_json::from_slice(text)?;
    for element in place.iter() {
        let inner = match element {
            PathElement::Name(name) => {
                let mut fields: BTreeMap<String, &RawValue> = serde_json::from_str(value.get())?;
                fields.remove(*name)
            }
            PathElement::Index(index) => {
                let items: Vec<&RawValue> = serde_json::from_str(value.get())?;
                items.get(*index).copied()
            }
        };
        value = inner.ok_or_else(|| serde::de::Error::custom("it is not there"))?;
    }
    Ok(value.get())
}

#[cfg(test)]
mod tests {
    fn find(text: &str, path: &str) -> Result<String, String> {
        super::find(&serde_json::from_str(text).unwrap(), text.as_bytes(), path)
    }

    #[test]
    fn finds_values_by_path() {
        let json = r#"{
            "token": "a\"b",
            "data": { "items": [{ "id": 1 }, { "id": 2, "ok": true }], "none": null },
            "with-dash": 1.50
        }"#;
        for (path, expected) in [
            ("$.token", Some("a\"b")),
            ("token", Some("a\"b")),
            (" data.items[1].id ", Some("2")),
            ("data.items[-1].ok", Some("true")),
            ("$.data.items[?@.ok].id", Some("2")),
            ("$..id", Some("1")),
            ("['with-dash']", Some("1.50")),
            ("data.items[0]", Some("{\"id\":1}")),
            ("data.none", None),
            ("data.nope", None),
            ("$.[", None),
        ] {
            assert_eq!(find(json, path).ok().as_deref(), expected, "{path}");
        }
        assert_eq!(find(r#"["x"]"#, "[0]").unwrap(), "x");
    }

    #[test]
    fn numbers_stay_as_they_are_written() {
        for number in [
            "0",
            "18446744073709551615",
            "18446744073709551616",
            "123456789012345678901",
            "-9223372036854775809",
            "0.12345678901234567890",
            "1.50",
            "1e3",
        ] {
            let json = format!("{{ \"a\": [ {{ \"n\": {number} }} ] }}");
            assert_eq!(find(&json, "a[0].n").unwrap(), number);
            assert_eq!(find(&json, "a").unwrap(), format!("[{{\"n\":{number}}}]"));
            assert_eq!(find(number, "$").unwrap(), number);
        }
    }

    #[test]
    fn unusual_names_are_found() {
        let json = r#"{ "a/~b": 1e3, "": 2e3, "\u00e9 '": 3e3, "n": 4e3, "n": 5e3 }"#;
        for (path, expected) in [
            ("['a/~b']", "1e3"),
            ("['']", "2e3"),
            ("[\"é '\"]", "3e3"),
            // The last one wins, as in most programs.
            ("n", "5e3"),
        ] {
            assert_eq!(find(json, path).unwrap(), expected, "{path}");
        }
    }
}
