//! Deleting, and restoring what was deleted.

use std::path::{Path, PathBuf};

use askpad_core::{
    trash::{Content, Item, Trash},
    typed::{hide_in_request, names_around_requests},
};
use eframe::egui::Context;

use super::App;
use crate::{
    deleted_window::{DeletedWindow, Outcome},
    toasts::Undo,
};

impl App {
    pub(super) fn delete(&mut self, root: PathBuf, path: &Path) {
        let trash = Trash::new(&self.local);
        // The trash is encrypted, so nothing could be restored later.
        if self.needs_password() {
            return;
        }
        let store = self.workspace.store(&root);
        let name = store
            .and_then(|store| store.node(path))
            .map_or_else(String::new, |node| node.name().to_owned());
        if let Some(deleted) = self.change(&root, |store| store.delete(path, &trash)) {
            self.detach(&root, path);
            self.forget_history(&root, path);
            let undo = Undo {
                secrets: self.take_secrets(&root, path),
                root,
                deleted,
            };
            self.toasts.undoable(format!("Deleted \"{name}\""), undo);
        }
    }

    pub(super) fn undo_delete(&mut self, undo: &Undo) {
        let restored = self.change(&undo.root, |store| store.restore(&undo.deleted.packed));
        if restored.is_some() {
            Trash::new(&self.local).remove(&undo.deleted.file);
        }
        if let Some(Some(path)) = restored {
            self.forget_history(&undo.root, &path);
            self.put_secrets(&undo.root, &path, undo.secrets.clone());
            self.workspace.reveal(&undo.root, &path);
        }
    }

    pub(super) fn open_deleted_window(&mut self) {
        if !self.needs_password() {
            let items = Trash::new(&self.local).list();
            self.deleted = Some(DeletedWindow::new(items));
        }
    }

    pub(super) fn show_deleted_window(&mut self, ctx: &Context) {
        let Some(outcome) = self.deleted.as_mut().and_then(|window| window.show(ctx)) else {
            return;
        };
        match outcome {
            Outcome::Close => self.deleted = None,
            Outcome::Clear => {
                Trash::new(&self.local).clear();
                self.open_deleted_window();
            }
            Outcome::Restore(item) => {
                if self.restore(&item) {
                    Trash::new(&self.local).remove(&item.file);
                    self.open_deleted_window();
                }
            }
        }
    }

    /// Restores into the collection the item came from, or into the one that is in use.
    fn restore(&mut self, item: &Item) -> bool {
        let entries = self.workspace.entries.iter();
        let mut open = entries.filter_map(|e| Some((e.root.clone(), e.store.as_ref().ok()?)));
        let own = match &item.content {
            Content::Packed(packed) => open.clone().find(|(_, s)| s.id() == packed.collection),
            Content::Request(_) => None,
        };
        let current = self.tab().root();
        let found = own
            .or_else(|| {
                open.clone()
                    .find(|(root, _)| current == Some(root.as_path()))
            })
            .or_else(|| open.next());
        let Some((root, store)) = found else {
            self.toasts.error("Create a collection first");
            return false;
        };
        let name = store.collection().name.clone();
        let path = match &item.content {
            Content::Packed(packed) => {
                let Some(path) = self.change(&root, |store| store.restore(packed)) else {
                    return false;
                };
                if let Some(path) = &path {
                    self.forget_history(&root, path);
                }
                path
            }
            Content::Request(request) => {
                let mut request = request.clone();
                let state = self.workspace.entry(&root).map(|entry| entry.state.clone());
                if let (Some(store), Some(state)) = (self.workspace.store(&root), state) {
                    hide_in_request(&mut request, &names_around_requests(store, &state));
                }
                let created = self.create_with_secrets(&root, Path::new(""), &request);
                let Some((path, _)) = created else {
                    return false;
                };
                Some(path)
            }
        };
        if let Some(path) = path {
            self.workspace.reveal(&root, &path);
        }
        self.toasts
            .info(format!("Restored \"{}\" to \"{name}\"", item.name()));
        true
    }
}
