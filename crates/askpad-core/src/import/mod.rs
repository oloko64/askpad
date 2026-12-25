//! Reads requests that come from other programs.

use serde_json::Value;

use crate::{
    bundle::{Bundle, Converted},
    model::FORMAT_VERSION,
};

pub(crate) mod common;
pub mod curl;
mod postman;

/// Reads an exported file and finds out which program wrote it.
pub fn read(text: &str) -> Result<Converted, String> {
    let text = text.trim_start_matches('\u{FEFF}');
    let json = serde_json::from_str::<Value>(text)
        .map_err(|error| format!("The file is not valid JSON: {error}"))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_files_are_refused() {
        for (text, expected) in [
            ("hello", "not valid JSON"),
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
