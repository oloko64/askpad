//! Changes the settings of folders, and says when a request gets other ones.

use std::path::{Path, PathBuf};

use askpad_core::{
    model::{Auth, KeyValue, Request},
    state::COLLECTION_SCOPE,
    storage::Node,
    typed::{hide_in_collection, names_inside_collection},
};

use super::App;
use crate::folder_settings::FolderSettings;

impl App {
    pub(super) fn open_folder_settings(&mut self, root: PathBuf, path: PathBuf) {
        let Some(entry) = self.workspace.entry(&root) else {
            return;
        };
        let Ok(store) = &entry.store else { return };
        let mut scopes = entry.state.scopes(&Request::default(), Some(store));
        scopes.is_locked = self.local.is_locked();
        self.folder_settings = FolderSettings::new(root, path, store, scopes);
        if self.folder_settings.is_none() {
            self.toasts
                .error("The settings of this folder cannot be read");
        }
    }

    pub(super) fn save_folder_settings(&mut self) {
        let Some(mut window) = self.folder_settings.take() else {
            return;
        };
        self.reload(&window.root);
        if !self.write_folder_settings(&mut window) {
            self.folder_settings = Some(window);
        }
    }

    /// Returns false if the window must stay open.
    fn write_folder_settings(&mut self, window: &mut FolderSettings) -> bool {
        let Some(entry) = self.workspace.entry(&window.root) else {
            return true;
        };
        let Ok(store) = &entry.store else { return true };
        if !window.is_current(store) {
            self.toasts.error(
                "The folder was changed by another program. Close its settings and open them again",
            );
            return false;
        }
        let scope = &store.collection().variables;
        let (mut variables, captured) = entry.state.load(COLLECTION_SCOPE, scope);
        let mut others = names_inside_collection(store, &entry.state);
        others.extend(captured.keys().cloned());
        let (mut headers, mut auth) = (window.headers.clone(), window.auth.clone());
        let hidden = hide_in_collection(&mut variables, &mut headers, &mut auth, &others);
        if !hidden.is_empty() {
            if self.needs_password() {
                return false;
            }
            // The values must be safe here before the folder uses their names.
            let mut public = Vec::new();
            let is_kept = self.change_state(&window.root, |state| {
                public = state.store(COLLECTION_SCOPE, &variables, &captured);
            });
            let changed = is_kept
                && self
                    .change(&window.root, |store| {
                        store.update_collection(|collection| collection.variables = public)
                    })
                    .is_some();
            if !changed {
                return false;
            }
            window.headers.clone_from(&headers);
            window.auth.clone_from(&auth);
        }
        let changed = self.change(&window.root, |store| {
            store.update_folder(&window.path, |folder| {
                folder.headers = headers;
                folder.auth = auth;
            })
        });
        if changed.is_some() {
            self.show_hidden(&hidden);
        }
        changed.is_some()
    }

    /// Moves a request or folder, which can change what it is sent with.
    pub(super) fn move_item(&mut self, root: &Path, path: &Path, folder: &Path, index: usize) {
        let old = self.credentials(root, path);
        let Some(new) = self.change(root, |store| store.move_to(path, folder, index)) else {
            return;
        };
        self.moved(root, path, &new);
        let (Some(old), Some(new)) = (old, self.credentials(root, &new)) else {
            return;
        };
        let what = match (old.auth == new.auth, old.headers == new.headers) {
            (true, true) => return,
            (false, true) => "auth",
            (true, false) => "headers",
            (false, false) => "auth and headers",
        };
        self.toasts.info(format!(
            "\"{}\" gets other {what} now, because it is in another folder",
            new.name
        ));
    }

    /// `None` if a file on the way cannot be read.
    fn credentials(&self, root: &Path, path: &Path) -> Option<Credentials> {
        let store = self.workspace.store(root)?;
        let inherited = store.settings_for(path).ok()?.collection;
        let node = store.node(path)?;
        let own = match node {
            Node::Folder { folder, .. } => &folder.as_ref().ok()?.value.auth,
            Node::Request { request, .. } => &request.as_ref().ok()?.value.auth,
        };
        let is_inherited = *own == Auth::Inherit;
        Some(Credentials {
            name: node.name().to_owned(),
            auth: is_inherited.then_some(inherited.auth),
            headers: inherited.headers,
        })
    }
}

/// What an item gets from outside.
struct Credentials {
    name: String,
    /// `None` if it has an auth of its own.
    auth: Option<Auth>,
    headers: Vec<KeyValue>,
}
