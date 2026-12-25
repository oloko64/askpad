//! Reads requests that come from other programs.

use serde_json::Value;

use crate::{
    bundle::{Bundle, Converted},
    model::FORMAT_VERSION,
};

pub(crate) mod common;
pub mod curl;
mod insomnia;
mod postman;

/// Reads an exported file and finds out which program wrote it.
pub fn read(text: &str) -> Result<Converted, String> {
    let text = text.trim_start_matches('\u{FEFF}');
    let json = match serde_json::from_str::<Value>(text) {
        Ok(json) => json,
        Err(error) if text.trim_start().starts_with(['{', '[']) => {
            return Err(format!("The file is not valid JSON: {error}"));
        }
        Err(_) => yaml(text)?,
    };
    if let Some(version) = json.get("askpad") {
        if version.as_u64() > Some(FORMAT_VERSION.into()) {
            return Err("This file was exported by a newer version of askpad".into());
        }
        let bundle: Bundle = serde_json::from_value(json)
            .map_err(|error| format!("The file cannot be read: {error}"))?;
        return Ok(Converted {
            bundle,
            notes: Vec::new(),
        });
    }
    if insomnia::is_v5(&json) {
        return insomnia::read_v5(&json);
    }
    if insomnia::is_v4(&json) {
        return insomnia::read_v4(&json);
    }
    // The Postman API wraps the collection.
    let wrapped = &json["collection"];
    let json = if wrapped.is_object() { wrapped } else { &json };
    if postman::is_collection(json) {
        return Ok(postman::collection(json));
    }
    if postman::is_environment(json) {
        return Ok(postman::environment(json));
    }
    Err("askpad does not know this kind of file".into())
}

fn yaml(text: &str) -> Result<Value, String> {
    serde_norway::from_str::<serde_norway::Value>(text)
        .map(to_json)
        .map_err(|error| format!("The file is neither JSON nor YAML: {error}"))
}

fn to_json(yaml: serde_norway::Value) -> Value {
    use serde_norway::Value as Yaml;
    match yaml {
        Yaml::Null => Value::Null,
        Yaml::Bool(value) => value.into(),
        Yaml::Number(number) => match (number.as_i64(), number.as_u64(), number.as_f64()) {
            (Some(number), _, _) => number.into(),
            (_, Some(number), _) => number.into(),
            (_, _, number) => number.into(),
        },
        Yaml::String(text) => text.into(),
        Yaml::Sequence(items) => items.into_iter().map(to_json).collect(),
        Yaml::Mapping(fields) => fields
            .into_iter()
            .map(|(key, value)| (common::as_text(&to_json(key)), to_json(value)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        Yaml::Tagged(tagged) => to_json(tagged.value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_files_are_refused() {
        for (text, expected) in [
            ("hello", "does not know"),
            ("{", "not valid JSON"),
            ("a: b: c", "neither JSON nor YAML"),
            ("{}", "does not know"),
            ("[1]", "does not know"),
            (r#"{"askpad": 99}"#, "newer version"),
            (r#"{"askpad": 1, "items": 5}"#, "cannot be read"),
        ] {
            let error = read(text).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
        assert_eq!(
            read("\u{FEFF}{\"askpad\": 1}").unwrap(),
            Converted::default()
        );
    }
}
