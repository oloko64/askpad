//! Takes values out of a response, so that later requests can use them.

use serde_json::Value;
use serde_json_path::JsonPath;

use crate::{
    http::Response,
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
                CaptureSource::Body(path) => json
                    .get_or_insert_with(|| {
                        serde_json::from_slice(&response.body.bytes)
                            .map_err(|error| format!("The body is not JSON: {error}"))
                    })
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|json| find(json, path)),
            };
            (capture.variable.trim().to_owned(), value)
        })
        .collect()
}

fn find(json: &Value, path: &str) -> Result<String, String> {
    let path = path.trim();
    let full = if path.starts_with('$') {
        path.to_owned()
    } else if path.starts_with('[') {
        format!("${path}")
    } else {
        format!("$.{path}")
    };
    let parsed = JsonPath::parse(&full).map_err(|error| format!("{path}: {error}"))?;
    match parsed.query(json).first() {
        None => Err(format!("The body has nothing at {full}")),
        Some(Value::Null) => Err(format!("The value at {full} is null")),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(value) => Ok(value.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_values_by_path() {
        let json = serde_json::json!({
            "token": "a\"b",
            "data": { "items": [{ "id": 1 }, { "id": 2, "ok": true }], "none": null },
            "with-dash": 1.50,
        });
        for (path, expected) in [
            ("$.token", Some("a\"b")),
            ("token", Some("a\"b")),
            (" data.items[1].id ", Some("2")),
            ("data.items[-1].ok", Some("true")),
            ("$.data.items[?@.ok].id", Some("2")),
            ("$..id", Some("1")),
            ("['with-dash']", Some("1.5")),
            ("data.items[0]", Some("{\"id\":1}")),
            ("data.none", None),
            ("data.nope", None),
            ("$.[", None),
        ] {
            assert_eq!(find(&json, path).ok().as_deref(), expected, "{path}");
        }
        assert_eq!(find(&serde_json::json!(["x"]), "[0]").unwrap(), "x");
    }
}
