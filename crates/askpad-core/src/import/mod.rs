//! Reads requests that come from other programs.

use std::{fs, path::Path};

use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    bundle::{Bundle, Converted, Encrypted},
    bundle::{ENCRYPTED_VERSION, EXTENDED_BUNDLE_VERSION},
    model::FORMAT_VERSION,
    secrets::{SECRETS_VERSION, SecretsFile},
};

mod bruno;
pub(crate) mod common;
pub mod curl;
mod insomnia;
mod openapi;
mod postman;

const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Import {
    Ready(Converted),
    /// Needs the password of the file.
    Encrypted(Encrypted),
    /// Only the secrets of a collection, which belong into one that exists.
    Secrets(SecretsFile),
}

/// Reads an exported file or a folder of Bruno.
pub fn read_path(path: &Path) -> Result<Import, String> {
    if path.is_file() {
        let text = Zeroizing::new(read_text(path)?);
        if let Some(file) = Encrypted::read(&text) {
            return Ok(Import::Encrypted(file));
        }
        if let Some(file) = SecretsFile::read(&text) {
            return Ok(Import::Secrets(file));
        }
    }
    read_plain(path).map(Import::Ready)
}

pub(crate) fn read_plain(path: &Path) -> Result<Converted, String> {
    if path.is_dir() {
        if path.join(bruno::ROOT_FILE).is_file() {
            return bruno::read_folder(path);
        }
        if path.join(bruno::OLD_ROOT_FILE).is_file() {
            return Err(
                "This collection has the older format of Bruno. Convert it in Bruno, or export it \
                 there as a Postman collection."
                    .into(),
            );
        }
        return Err(format!("There is no collection in {}", path.display()));
    }
    let is_bruno = path
        .file_name()
        .is_some_and(|name| name == bruno::ROOT_FILE);
    match path.parent().filter(|_| is_bruno) {
        Some(folder) => bruno::read_folder(folder),
        None => read(&read_text(path)?),
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    let name = path.display();
    let describe = |error: std::io::Error| format!("Could not read {name}: {error}");
    if fs::metadata(path).map_err(describe)?.len() > MAX_FILE_BYTES {
        return Err(format!("{name} is too large to be a collection"));
    }
    let bytes = fs::read(path).map_err(describe)?;
    String::from_utf8(bytes).map_err(|_| format!("{name} is not a text file"))
}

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
        let version = version.as_u64();
        if version == Some(SECRETS_VERSION.into()) {
            return Err("The file has secrets of a collection, but it is damaged".into());
        }
        if version > Some(EXTENDED_BUNDLE_VERSION.into()) {
            return Err("This file was exported by a newer version of askpad".into());
        }
        if version == Some(ENCRYPTED_VERSION.into()) {
            return Err("The file is encrypted, but it is damaged".into());
        }
        let mut bundle: Bundle = serde_json::from_value(json)
            .map_err(|error| format!("The file cannot be read: {error}"))?;
        bundle.askpad = FORMAT_VERSION;
        return Ok(Converted {
            bundle,
            notes: Vec::new(),
        });
    }
    if bruno::is_collection(&json) {
        return Ok(bruno::read(&json));
    }
    if insomnia::is_v5(&json) {
        return insomnia::read_v5(&json);
    }
    if insomnia::is_v4(&json) {
        return insomnia::read_v4(&json);
    }
    if openapi::is_openapi(&json) || openapi::is_swagger(&json) {
        return openapi::read(&json);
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
