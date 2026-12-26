//! The folder that holds all collections.

use std::path::{Path, PathBuf};

use askpad_core::{
    library::{check_folder, collections_in, move_collection},
    storage::{COLLECTION_FILE, Store},
};
use eframe::egui::Ui;

use super::{App, Purpose};
use crate::{
    folder_window::{Choice, FolderWindow, Outcome},
    workspace::Entry,
};

impl App {
    /// Adds collections that are new in the folder, and removes those that are gone.
    /// A new one is closed if there are others.
    pub(super) fn scan_folder(&mut self) {
        let folder = self.basics.collections_dir.clone();
        let entries = self.workspace.entries.iter();
        let gone: Vec<_> = entries
            .filter(|entry| {
                entry.root.parent() == Some(&folder) && !entry.root.join(COLLECTION_FILE).exists()
            })
            .map(|entry| entry.root.clone())
            .collect();
        for root in gone {
            self.workspace.entries.retain(|entry| entry.root != root);
            self.detach(&root, Path::new(""));
        }
        let found = collections_in(&folder).unwrap_or_else(|error| {
            self.toasts.error(error.to_string());
            Vec::new()
        });
        let had_none = self.workspace.entries.is_empty();
        for root in found {
            if !self.basics.closed.contains(&root) && self.workspace.entry(&root).is_none() {
                self.workspace.entries.push(Entry::load(root, &self.local));
            }
        }
        if had_none && let [only] = &mut self.workspace.entries[..] {
            only.is_open = true;
        }
        self.workspace.sort();
    }

    pub(super) fn close_collection(&mut self, root: PathBuf) {
        self.workspace.entries.retain(|entry| entry.root != root);
        self.detach(&root, Path::new(""));
        if root.parent() == Some(&self.basics.collections_dir) {
            self.basics.closed.insert(root);
        }
        self.save_session();
    }

    pub(super) fn open_folder_window(&mut self) {
        self.folder_window = Some(FolderWindow::new(
            &self.basics.collections_dir,
            &self.workspace,
            self.local.is_locked(),
        ));
    }

    pub(super) fn show_folder_window(&mut self, ui: &Ui) {
        let Some(window) = &mut self.folder_window else {
            return;
        };
        match window.show(ui.ctx()) {
            Some(Outcome::Pick) => {
                self.dialogs
                    .pick_folder(ui.ctx(), Purpose::CollectionsFolder);
            }
            Some(Outcome::Use(choice)) => self.use_folder(choice),
            Some(Outcome::Close) => self.folder_window = None,
            None => {}
        }
    }

    fn use_folder(&mut self, choice: Choice) {
        let Choice { folder, moved } = choice;
        let checked = check_folder(&folder, self.local.root()).and_then(|()| {
            std::fs::create_dir_all(&folder).map_err(|error| {
                askpad_core::storage::Error::Other(format!(
                    "Could not create {}: {error}",
                    folder.display()
                ))
            })
        });
        if let Err(error) = checked {
            if let Some(window) = &mut self.folder_window {
                window.error = Some(error.to_string());
            }
            return;
        }
        self.folder_window = None;
        // Without this, a trailing slash would make every path look different.
        self.basics.collections_dir = folder.components().collect();
        for root in moved {
            match move_collection(&root, &folder) {
                Ok(target) => self.collection_moved(&root, target.components().collect()),
                Err(error) => self.toasts.error(error.to_string()),
            }
        }
        self.scan_folder();
        self.save_session();
    }

    /// Makes everything that is open follow a collection to its new place.
    fn collection_moved(&mut self, old: &Path, new: PathBuf) {
        for tab in &mut self.tabs {
            if let Some(source) = &mut tab.source
                && source.root == old
            {
                source.root.clone_from(&new);
            }
            if tab.collection.as_deref() == Some(old) {
                tab.collection = Some(new.clone());
            }
        }
        if let Some(entry) = self.workspace.entry_mut(old) {
            entry.store = Store::load(&new);
            entry.root = new;
        }
    }
}
