//! Deleting, and restoring what was deleted.

use std::path::{Path, PathBuf};

use askpad_core::{
    deletion::{self, Waiting},
    library::collections_in,
    model::Variable,
    storage::{Node, Store},
    trash::{Content, Item, Trash},
    typed::{hide_in_request, names_around_requests},
};
use eframe::egui::Context;

use super::App;
use crate::{
    deleted_window::{DeletedWindow, Outcome},
    modals::{CollectionToDelete, Modal},
    tab::Tab,
    toasts::Undo,
};

fn count_requests(nodes: &[Node]) -> usize {
    let count = |node: &Node| match node {
        Node::Request { .. } => 1,
        Node::Folder { children, .. } => count_requests(children),
    };
    nodes.iter().map(count).sum()
}

pub(super) fn has_secrets(store: &Store) -> bool {
    let is_secret = |variable: &Variable| variable.secret;
    let environments = store.environments().iter();
    store.collection().variables.iter().any(is_secret)
        || store.nodes().iter().any(Node::has_secrets)
        || environments
            .filter_map(|file| file.environment.as_ref().ok())
            .any(|environment| environment.value.variables.iter().any(is_secret))
}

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
            let undo = Undo::Item {
                secrets: self.take_secrets(&root, path),
                root,
                deleted,
            };
            self.toasts.undoable(format!("Deleted \"{name}\""), undo);
        }
    }

    pub(super) fn undo_delete(&mut self, undo: &Undo) {
        let (root, deleted, secrets) = match undo {
            Undo::Item {
                root,
                deleted,
                secrets,
            } => (root, deleted, secrets),
            Undo::Collection(deleted) => {
                if self.restore_collection(&deleted.packed) {
                    Trash::new(&self.local).remove(&deleted.file);
                }
                return;
            }
        };
        let restored = self.change(root, |store| store.restore(&deleted.packed));
        if restored.is_some() {
            Trash::new(&self.local).remove(&deleted.file);
        }
        if let Some(Some(path)) = restored {
            self.forget_history(root, &path);
            self.put_secrets(root, &path, secrets.clone());
            self.workspace.reveal(root, &path);
        }
    }

    pub(super) fn ask_to_delete(&mut self, root: PathBuf) {
        if self.needs_password() {
            return;
        }
        let Some(store) = self.workspace.store(&root) else {
            return;
        };
        let is_changed =
            |tab: &&Tab| tab.is_changed() && tab.source.as_ref().is_some_and(|s| s.root == root);
        self.modal = Some(Modal::DeleteCollection(CollectionToDelete {
            name: store.collection().name.clone(),
            requests: count_requests(store.nodes()),
            environments: store.environments().len(),
            changed: self.tabs.iter().filter(is_changed).count(),
            has_secrets: has_secrets(store),
            is_shared: self.sync.is_shared(&root),
            root,
        }));
    }

    pub(super) fn delete_collection(&mut self, collection: &CollectionToDelete) {
        if self.needs_password() {
            return;
        }
        // "Undo" reads them again.
        self.save_cookies();
        self.save_tokens();
        let root = &collection.root;
        let local = self.local.clone();
        let Some(deleted) = self.change(root, |store| deletion::delete(store, &local)) else {
            return;
        };
        self.workspace.entries.retain(|entry| &entry.root != root);
        self.detach(root, Path::new(""));
        // A request that is still running would otherwise start a new history for it.
        for tab in &mut self.tabs {
            let id = deleted.packed.collection;
            tab.origin.collection.take_if(|other| *other == id);
        }
        self.basics.closed.remove(root);
        self.save_session();
        self.waiting = deletion::waiting(&self.local);
        let name = &deleted.packed.name;
        let text = if deleted.is_folder_left {
            format!(
                "Deleted \"{name}\". Files that do not belong to askpad are still in {}",
                root.display()
            )
        } else {
            format!("Deleted \"{name}\"")
        };
        self.toasts
            .undoable(text, Undo::Collection(Box::new(deleted)));
    }

    fn restore_collection(&mut self, packed: &deletion::PackedCollection) -> bool {
        match packed.restore(&self.basics.collections_dir) {
            Ok(root) => {
                self.toasts.forget_undo(packed.collection);
                self.open_collection(&root);
                true
            }
            Err(error) => {
                self.toasts.error(error.to_string());
                false
            }
        }
    }

    /// Deletes the local data of deleted collections once "Undo" is gone, or `now`.
    pub(super) fn forget_deleted(&mut self, now: bool) {
        if self.waiting.is_empty() || self.local.is_locked() {
            return;
        }
        let toasts = &self.toasts;
        let can_undo = |waiting: &Waiting| !now && toasts.can_undo(waiting.collection);
        let (kept, gone) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition::<Vec<_>, _>(can_undo);
        self.waiting = kept;
        if gone.is_empty() {
            return;
        }
        let entries = self.workspace.entries.iter().map(|entry| &entry.root);
        let mut roots: Vec<_> = entries.chain(&self.basics.closed).cloned().collect();
        roots.extend(collections_in(&self.basics.collections_dir).unwrap_or_default());
        for waiting in gone {
            // The next start tries it again.
            if let Err(error) = deletion::forget(&self.local, &waiting, &roots) {
                self.toasts.error(format!(
                    "Could not delete the secrets and history of a deleted collection: {error}"
                ));
            }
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
        if let Content::Collection(packed) = &item.content {
            let is_restored = self.restore_collection(packed);
            if is_restored {
                self.toasts.info(format!("Restored \"{}\"", item.name()));
            }
            return is_restored;
        }
        let entries = self.workspace.entries.iter();
        let mut open = entries.filter_map(|e| Some((e.root.clone(), e.store.as_ref().ok()?)));
        let own = match &item.content {
            Content::Packed(packed) => open.clone().find(|(_, s)| s.id() == packed.collection),
            Content::Collection(_) | Content::Request(_) => None,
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
            Content::Collection(_) => return false,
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
