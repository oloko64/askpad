//! Which files may be shared.

use std::{
    fs,
    io::{self, ErrorKind},
    path::Path,
};

use crate::storage::{COLLECTION_FILE, ENVIRONMENTS, REQUESTS, is_json, write_text};

pub const IGNORE_FILE: &str = ".gitignore";

/// Files that can hold secrets. askpad never shares them anyway, but the rules also
/// protect people who use Git without askpad.
const RULES: [&str; 12] = [
    ".env",
    ".env.*",
    "*.secret.json",
    "*.secrets.json",
    "*.local.json",
    "*.askpad.json",
    "*.postman_collection.json",
    ".askpad-*",
    "*.pem",
    "*.key",
    "*.pfx",
    "*.p12",
];

/// Whether askpad shares a file. Everything that is not known here stays local, so a
/// missing ignore rule cannot leak anything. The path uses `/` on every system.
pub fn is_shared(path: &str) -> bool {
    if path == IGNORE_FILE {
        return true;
    }
    // A line break in a name would mix up the answers of Git.
    if is_private(path) || path.contains(char::is_control) {
        return false;
    }
    let parts: Vec<_> = path.split('/').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || part.starts_with('.'))
    {
        return false;
    }
    match parts[..] {
        [_, file] => file == COLLECTION_FILE,
        [_, ENVIRONMENTS, file] | [_, REQUESTS, .., file] => is_json(file),
        _ => false,
    }
}

/// Whether an ignore rule covers a file.
pub fn is_private(path: &str) -> bool {
    path.split('/').any(|part| {
        RULES.iter().any(|rule| match rule.split_once('*') {
            Some((start, end)) => {
                part.len() >= start.len() + end.len()
                    && part.starts_with(start)
                    && part.ends_with(end)
            }
            None => part == *rule,
        })
    })
}

/// Adds the rules that are missing. Returns whether the file was changed.
pub fn complete_ignore_file(folder: &Path) -> io::Result<bool> {
    let path = folder.join(IGNORE_FILE);
    let mut text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let missing: Vec<_> = RULES
        .into_iter()
        .filter(|rule| text.lines().all(|line| line.trim() != *rule))
        .collect();
    if missing.is_empty() {
        return Ok(false);
    }
    let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if !text.is_empty() {
        if !text.ends_with('\n') {
            text.push_str(end);
        }
        text.push_str(end);
    }
    text.push_str("# Files that can hold secrets, added by askpad");
    text.push_str(end);
    for rule in missing {
        text.push_str(rule);
        text.push_str(end);
    }
    write_text(&path, &text).map_err(io::Error::other)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_of_collections_are_shared() {
        for path in [
            ".gitignore",
            "api/collection.json",
            "api/environments/dev.json",
            "api/requests/a.json",
            "api/requests/users/admin/folder.json",
        ] {
            assert!(is_shared(path), "{path}");
        }
        for path in [
            "",
            ".env",
            "collection.json",
            "notes.md",
            "api/.env",
            "api/.gitignore",
            "api/export.json",
            "api/environments/dev.txt",
            "api/environments/dev.local.json",
            "api/environments/old/dev.json",
            "api/requests/.askpad-x.json",
            "api/requests/.git/a.json",
            "api/requests/my.askpad.json",
            "api/requests/my.postman_collection.json",
            "api/requests/keys.secrets.json",
            "api/requests/a.pem",
            ".hidden/collection.json",
            "api/requests//a.json",
            "api/requests/a\nb.json",
        ] {
            assert!(!is_shared(path), "{path}");
        }
    }

    #[test]
    fn missing_rules_are_added() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(IGNORE_FILE);
        assert!(complete_ignore_file(dir.path()).unwrap());
        assert!(!complete_ignore_file(dir.path()).unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert!(RULES.iter().all(|rule| text.lines().any(|l| l == *rule)));

        fs::write(&path, "target\r\n.env").unwrap();
        assert!(complete_ignore_file(dir.path()).unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("target\r\n.env\r\n\r\n#"), "{text:?}");
        assert_eq!(text.lines().filter(|line| *line == ".env").count(), 1);
        assert_eq!(text.matches('\n').count(), text.matches("\r\n").count());
    }
}
