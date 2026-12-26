//! Keeps the secrets of requests on this computer, while their files move around.

use std::path::{Path, PathBuf};

use askpad_core::{
    model::Request,
    state::{RequestValues, State},
    storage::{Error, Node},
    typed::{hide_in_request, names_around_requests},
};

use super::{App, FileSource};

impl App {
    /// Changes the state of a collection and saves it. If that fails, nothing changes.
    pub(super) fn change_state(&mut self, root: &Path, change: impl FnOnce(&mut State)) -> bool {
        let changed = self.try_change_state(root, change);
        if let Err(error) = &changed {
            self.toasts.error(error.to_string());
        }
        changed.is_ok()
    }

    fn try_change_state(
        &mut self,
        root: &Path,
        change: impl FnOnce(&mut State),
    ) -> Result<(), Error> {
        let Some(entry) = self.workspace.entry_mut(root) else {
            return Ok(());
        };
        let old = entry.state.clone();
        change(&mut entry.state);
        if entry.state == old {
            return Ok(());
        }
        let saved = self.try_save_state(root);
        if saved.is_err()
            && let Some(entry) = self.workspace.entry_mut(root)
        {
            entry.state = old;
        }
        saved
    }

    /// Moves secrets that were typed into the fields of a tab into variables, before the
    /// tab is saved in a collection. Returns false if that is not possible now.
    pub(super) fn hide_typed_secrets(&mut self, index: usize, root: &Path) -> bool {
        if let Some(hidden) = self.move_typed_secrets(index, root) {
            self.show_hidden(&hidden);
            return true;
        }
        !self.needs_password()
    }

    /// Returns the names of the new variables, or `None` if the secrets are locked.
    pub(super) fn move_typed_secrets(&mut self, index: usize, root: &Path) -> Option<Vec<String>> {
        let Some(entry) = self.workspace.entry(root) else {
            return Some(Vec::new());
        };
        let Ok(store) = &entry.store else {
            return Some(Vec::new());
        };
        let others = names_around_requests(store, &entry.state);
        let mut request = self.tabs[index].request.clone();
        let hidden = hide_in_request(&mut request, &others);
        if !hidden.is_empty() {
            if self.local.is_locked() {
                return None;
            }
            self.tabs[index].request = request;
        }
        Some(hidden)
    }

    pub(super) fn show_hidden(&mut self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let names: Vec<_> = names.iter().map(|name| format!("{{{{{name}}}}}")).collect();
        self.toasts.info(format!(
            "Saved as secret, so it is not in the file: {}",
            names.join(", ")
        ));
    }

    /// Writes a request to its file. Returns what was saved.
    pub(super) fn save_with_secrets(
        &mut self,
        source: &FileSource,
        request: &Request,
        force: bool,
    ) -> Result<Request, Error> {
        let FileSource { root, path } = source;
        let public = request.without_secrets();
        let entry = self.workspace.entry(root);
        let old = entry.map_or_else(Vec::new, |entry| entry.state.request_values(path));
        // The values must be safe here before they leave the file.
        let is_locked = self.local.is_locked();
        if !is_locked {
            self.try_change_state(root, |state| {
                state.store_request(path, request);
            })?;
        }
        let saved = self.try_change(root, |store| store.save_request(path, &public, force));
        if saved.is_err() && !is_locked {
            self.put_secrets(root, path, old);
        }
        saved?;
        Ok(if is_locked { public } else { request.clone() })
    }

    /// Creates a request. Returns its path and what was saved.
    pub(super) fn create_with_secrets(
        &mut self,
        root: &Path,
        folder: &Path,
        request: &Request,
    ) -> Option<(PathBuf, Request)> {
        let public = request.without_secrets();
        let path = self.change(root, |store| store.create_request(folder, &public))?;
        self.forget_history(root, &path);
        let is_kept = !self.local.is_locked()
            && self.change_state(root, |state| {
                state.store_request(&path, request);
            });
        Some((path, if is_kept { request.clone() } else { public }))
    }

    pub(super) fn copy_secrets(&mut self, root: &Path, from: &Path, to: &Path) {
        self.change_state(root, |state| {
            let secrets = state.request_values(from);
            state.put_request_values(to, secrets);
        });
    }

    /// The files have moved already, so the values must follow even if they cannot be saved now.
    pub(super) fn move_secrets(&mut self, root: &Path, from: &Path, to: &Path) {
        let Some(entry) = self.workspace.entry_mut(root) else {
            return;
        };
        let secrets = entry.state.take_request_values(from);
        if !secrets.is_empty() {
            entry.state.put_request_values(to, secrets);
            self.save_state(root);
        }
    }

    pub(super) fn take_secrets(&mut self, root: &Path, path: &Path) -> RequestValues {
        let mut secrets = RequestValues::new();
        self.change_state(root, |state| secrets = state.take_request_values(path));
        secrets
    }

    pub(super) fn put_secrets(&mut self, root: &Path, path: &Path, secrets: RequestValues) {
        self.change_state(root, |state| state.put_request_values(path, secrets));
    }

    /// Whether secrets would lose their request, since they cannot follow it while
    /// they are locked. Says so to the user.
    pub(super) fn has_locked_secrets(&mut self, root: &Path, path: &Path) -> bool {
        let node = self
            .workspace
            .store(root)
            .and_then(|store| store.node(path));
        node.is_some_and(Node::has_secrets) && self.needs_password()
    }

    /// Puts the secrets into the open requests after they were unlocked.
    pub(super) fn fill_secrets(&mut self) {
        for tab in &mut self.tabs {
            if let Some(source) = &tab.source
                && let Some(entry) = self.workspace.entry(&source.root)
            {
                tab.request = entry.state.load_request(&source.path, &tab.request);
                tab.saved = entry.state.load_request(&source.path, &tab.saved);
            }
        }
    }
}
