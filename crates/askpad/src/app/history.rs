//! What was sent before: recording it, showing it, and keeping it with its request.

use std::path::Path;

use askpad_core::{history::History, http, storage::Store};
use jiff::{Timestamp, Zoned};

use super::App;
use crate::{
    history_window::{self, Action, HistoryWindow, Scope},
    response_panel::Shown,
    tab::{HistoryCopy, ResponseState, Source, Tab},
};

impl App {
    pub(super) fn show_history(&mut self, scope: Scope) {
        let root = match &scope {
            Scope::Unsaved => None,
            Scope::Collection(root) | Scope::Request { root, .. } => Some(root),
        };
        let store = root.and_then(|root| self.workspace.store(root));
        if root.is_some() && store.is_none() {
            self.toasts.error("The collection cannot be read");
            return;
        }
        let title = match (&scope, store) {
            (Scope::Request { path, .. }, Some(store)) => {
                let name = store.node(path).map_or("", |node| node.name());
                format!("History of \"{name}\"")
            }
            (_, Some(store)) => format!("History of \"{}\"", store.collection().name),
            (_, None) => "History of unsaved requests".to_owned(),
        };
        let collection = store.map(Store::id);
        let mut entries = History::new(&self.local, collection).list();
        if let Scope::Request { path, .. } = &scope {
            entries.retain(|entry| entry.path.as_ref() == Some(path));
        }
        self.history = Some(HistoryWindow {
            scope,
            title,
            collection,
            entries,
            filter: String::new(),
            is_kept: self.session.keep_history,
        });
    }

    pub(super) fn history_action(&mut self, action: &Action) {
        let Some(mut window) = self.history.take() else {
            return;
        };
        let history = History::new(&self.local, window.collection);
        match action {
            Action::Close => {}
            Action::Clear => {
                if let Err(error) = history.clear() {
                    self.toasts
                        .error(format!("Could not clear the history: {error}"));
                }
                window.entries = history.list();
                self.history = Some(window);
            }
            Action::Open(id) => {
                let Some((request, result)) = history.load(*id) else {
                    self.toasts.error("This request was too large to be kept");
                    self.history = Some(window);
                    return;
                };
                let Some(entry) = window.entries.iter().find(|entry| entry.id == *id) else {
                    return;
                };
                let collection = match window.scope {
                    Scope::Unsaved => None,
                    Scope::Collection(root) | Scope::Request { root, .. } => Some(root),
                };
                let original = collection.clone().zip(entry.path.clone());
                let copy = HistoryCopy {
                    id: *id,
                    time: entry.time,
                    original: original.map(|(root, path)| Source { root, path }),
                };
                let is_same = |tab: &Tab| {
                    let is_unused = !tab.is_changed() && tab.sent.is_none();
                    is_unused && tab.history.as_ref().is_some_and(|copy| copy.id == *id)
                };
                if let Some(index) = self.tabs.iter().position(is_same) {
                    self.active = index;
                    // After a restart, the response is not there anymore.
                    if !matches!(self.tabs[index].response, ResponseState::Empty) {
                        return;
                    }
                } else if !self.tab().is_blank() {
                    self.new_tab();
                }
                self.tabs[self.active] = Tab {
                    collection,
                    history: Some(copy),
                    saved: request.clone(),
                    response: match result {
                        // The messages of a connection are not kept.
                        Ok(_) if request.is_websocket() => ResponseState::Empty,
                        Ok(response) => {
                            let mut shown = Shown::new(response, Some(&request));
                            shown.from_history =
                                Some(history_window::when(entry.time, &Zoned::now()));
                            ResponseState::Done(Box::new(shown))
                        }
                        Err(error) => ResponseState::Failed(error),
                    },
                    ..Tab::new(self.tab().id, request)
                };
            }
        }
    }

    /// Remembers what a tab sent.
    pub(super) fn record(&mut self, index: usize, result: Result<&http::Response, &str>) {
        let is_kept = self.session.keep_history && !self.local.is_locked();
        let tab = &self.tabs[index];
        let Some(request) = tab.sent.as_ref().filter(|_| is_kept) else {
            return;
        };
        let history = History::new(&self.local, tab.origin.collection);
        let time = Timestamp::now().as_millisecond();
        let added = history.add(request, tab.origin.path.as_deref(), time, result);
        self.show_history_error(added);
    }

    pub(super) fn move_history(&mut self, root: &Path, old: &Path, new: &Path) {
        self.change_history(root, |history| history.move_path(old, new));
    }

    /// Must be called for deleted requests, and for new ones: a file can also be deleted
    /// outside of askpad, and then its entries are still waiting for its path.
    pub(super) fn forget_history(&mut self, root: &Path, path: &Path) {
        for tab in &mut self.tabs {
            if let Some(copy) = &mut tab.history {
                copy.original
                    .take_if(|original| original.root == root && original.path.starts_with(path));
            }
        }
        self.change_history(root, |history| history.forget_path(path));
    }

    fn change_history(
        &mut self,
        root: &Path,
        change: impl FnOnce(&History) -> std::io::Result<()>,
    ) {
        if let Some(store) = self.workspace.store(root) {
            let changed = change(&History::new(&self.local, Some(store.id())));
            self.show_history_error(changed);
        }
    }

    fn show_history_error(&mut self, result: std::io::Result<()>) {
        if let Err(error) = result {
            self.toasts
                .error(format!("Could not save the history: {error}"));
        }
    }
}
