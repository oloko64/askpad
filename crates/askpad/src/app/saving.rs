//! Saving all open requests at once.

use std::{collections::BTreeSet, fmt::Write};

use askpad_core::storage::Error;

use super::App;
use crate::{modals::count, preferences::MODIFIER, tab::Tab};

/// More names than this would fill the screen.
const MAX_NAMES: usize = 3;

#[derive(Default)]
struct Report {
    saved: usize,
    /// Requests without a file.
    new: Vec<String>,
    conflicts: Vec<String>,
    locked: Vec<String>,
    failed: Vec<(String, Error)>,
}

impl Report {
    fn is_complete(&self) -> bool {
        self.new.is_empty()
            && self.conflicts.is_empty()
            && self.locked.is_empty()
            && self.failed.is_empty()
    }

    fn text(&self) -> String {
        if self.saved == 0 && self.is_complete() {
            return "There is nothing to save".into();
        }
        let mut text = match self.saved {
            0 => "Nothing was saved".into(),
            saved => format!("Saved {}", count(saved, "request")),
        };
        if self.is_complete() {
            return text;
        }
        text.push('.');
        for (label, names) in [
            ("Not saved yet", &self.new),
            ("Changed on disk", &self.conflicts),
        ] {
            if !names.is_empty() {
                let _ = write!(text, " {label}: {}.", list(names));
            }
        }
        if !self.new.is_empty() || !self.conflicts.is_empty() {
            let _ = write!(text, " Use {MODIFIER}+S in their tabs.");
        }
        if !self.locked.is_empty() {
            let _ = write!(
                text,
                " Unlock your secrets first to save {}.",
                list(&self.locked)
            );
        }
        for (name, error) in self.failed.iter().take(MAX_NAMES) {
            let _ = write!(text, " Could not save \"{name}\": {error}.");
        }
        if let Some(more) = self.failed.len().checked_sub(MAX_NAMES + 1) {
            let _ = write!(text, " {} more could not be saved.", more + 1);
        }
        text
    }
}

fn list(names: &[String]) -> String {
    let shown: Vec<_> = names.iter().take(MAX_NAMES).collect();
    let shown: Vec<_> = shown.iter().map(|name| format!("\"{name}\"")).collect();
    let text = shown.join(", ");
    match names.len() - shown.len() {
        0 => text,
        more => format!("{text} and {more} more"),
    }
}

impl App {
    /// Saves every changed request that has a file. New requests and files that another
    /// program changed need an answer from the user, so they are only named.
    pub(super) fn save_all(&mut self) {
        let mut roots = BTreeSet::new();
        for tab in self.tabs.iter_mut().filter(|tab| tab.is_changed()) {
            tab.move_query_to_params();
            roots.extend(tab.source.as_ref().map(|source| source.root.clone()));
        }
        // This can close tabs, and take the file from others.
        for root in roots {
            self.reload(&root);
        }
        let changed = self.tabs.iter().filter(|tab| tab.is_changed());
        let changed: Vec<_> = changed.map(|tab| tab.id).collect();
        let mut report = Report::default();
        let mut hidden = Vec::new();
        for id in changed {
            if let Some(index) = self.index_of(id) {
                hidden.extend(self.save_quietly(index, &mut report));
            }
        }
        hidden.sort();
        hidden.dedup();
        self.show_hidden(&hidden);
        if report.is_complete() {
            self.toasts.info(report.text());
        } else {
            self.toasts.long(report.text(), !report.failed.is_empty());
        }
    }

    /// Returns the names of secrets that were moved out of the fields.
    fn save_quietly(&mut self, index: usize, report: &mut Report) -> Vec<String> {
        let tab: &Tab = &self.tabs[index];
        let name = tab.request.name.clone();
        let Some(source) = tab.source.clone() else {
            report.new.push(name);
            return Vec::new();
        };
        if !self.is_current(tab) {
            report.conflicts.push(name);
            return Vec::new();
        }
        let Some(hidden) = self.move_typed_secrets(index, &source.root) else {
            report.locked.push(name);
            return Vec::new();
        };
        match self.write_file(index, &source, false) {
            Ok(()) => report.saved += 1,
            Err(Error::Conflict) => report.conflicts.push(name),
            Err(error) => report.failed.push((name, error)),
        }
        hidden
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lists_are_cut() {
        let names = ["a", "b", "c", "d", "e"].map(str::to_owned);
        assert_eq!(list(&names[..3]), r#""a", "b", "c""#);
        assert_eq!(list(&names), r#""a", "b", "c" and 2 more"#);
    }

    #[test]
    fn failures_do_not_hide_what_was_saved() {
        let error = || Error::Other("The disk is full".into());
        let mut report = Report {
            saved: 2,
            failed: vec![("a".into(), error())],
            ..Report::default()
        };
        let text = "Saved 2 requests. Could not save \"a\": The disk is full.";
        assert_eq!(report.text(), text);
        report.saved = 0;
        report.failed.extend((0..4).map(|_| ("b".into(), error())));
        assert!(report.text().starts_with("Nothing was saved. "));
        assert!(report.text().ends_with(" 2 more could not be saved."));
    }
}
