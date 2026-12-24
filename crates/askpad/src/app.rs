//! Ties the panels, the collections, the HTTP engine and the dialogs together.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use askpad_core::{
    http::{Engine, Event},
    local::{LocalStore, default_collections_dir},
    model::{Body, Collection, PartValue, Request},
    state,
    storage::{Error, Store},
};
use eframe::egui::{
    self, Align, CentralPanel, ComboBox, Context, Frame, Key, Layout, Margin, Modifiers, Panel, Ui,
};
use serde::{Deserialize, Serialize};

use crate::{
    dialogs::Dialogs,
    fields,
    modals::{self, Modal, Outcome},
    request_panel, response_panel,
    response_panel::Shown,
    settings::{self, Settings},
    sidebar,
    tab::{self, ResponseState, Source, Tab},
    tab_bar, theme,
    toasts::{Toasts, Undo},
    workspace::{Entry, Workspace},
};

/// Below this width, the response goes under the request.
const SIDE_BY_SIDE_WIDTH: f32 = 820.0;
const SESSION_FILE: &str = "session.json";

/// What is remembered between two starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Session {
    collections: Vec<PathBuf>,
    /// The folder that is suggested for a new collection.
    collections_dir: PathBuf,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            collections: Vec::new(),
            collections_dir: default_collections_dir(),
        }
    }
}

enum Purpose {
    BodyFile { tab: u64 },
    PartFile { tab: u64, part: usize },
    SaveBody { tab: u64 },
    Download { tab: u64 },
    OpenCollection,
    NewCollectionParent,
}

pub struct App {
    engine: Engine,
    local: LocalStore,
    session: Session,
    dialogs: Dialogs<Purpose>,
    toasts: Toasts,
    modal: Option<Modal>,
    settings: Option<Settings>,
    workspace: Workspace,
    /// Never empty.
    tabs: Vec<Tab>,
    active: usize,
    next_tab: u64,
}

impl App {
    pub fn new(ctx: &Context, local: LocalStore) -> std::io::Result<Self> {
        theme::install(ctx);
        let wake = ctx.clone();
        let session: Session = local.load(SESSION_FILE).unwrap_or_default();
        let roots = session.collections.iter().cloned();
        let entries: Vec<_> = roots.map(|root| Entry::load(root, &local)).collect();
        Ok(Self {
            engine: Engine::new(move || wake.request_repaint())?,
            local,
            dialogs: Dialogs::default(),
            toasts: Toasts::default(),
            modal: None,
            settings: None,
            workspace: Workspace { entries },
            session,
            tabs: vec![Tab::new(0, Request::default())],
            active: 0,
            next_tab: 1,
        })
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        self.receive_responses();
        self.receive_paths(ui);
        if self.modal.is_none() && self.settings.is_none() {
            self.shortcuts(ui);
        }
        let context = self.context(self.active);
        fields::set_scopes(ui.ctx(), context.scopes.clone());

        let frame = Frame::side_top_panel(ui.style()).inner_margin(Margin::same(10));
        Panel::left("sidebar")
            .resizable(true)
            .default_size(230.0)
            .size_range(150.0..=480.0)
            .frame(frame)
            .show(ui, |ui| {
                let source = self.tabs[self.active].source.as_ref();
                let active = source.map(|source| (source.root.as_path(), source.path.as_path()));
                if let Some(action) = sidebar::ui(ui, &mut self.workspace, active) {
                    self.sidebar_action(ui, action);
                }
            });

        let frame = Frame::central_panel(ui.style()).inner_margin(Margin::same(10));
        CentralPanel::default().frame(frame).show(ui, |ui| {
            let row = egui::vec2(ui.available_width(), 28.0);
            ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                self.environment_menu(ui);
                ui.with_layout(
                    Layout::left_to_right(Align::Center),
                    |ui| match tab_bar::ui(ui, &self.tabs, self.tab().id) {
                        Some(tab_bar::Action::Select(id)) => self.select(id),
                        Some(tab_bar::Action::Close(id)) => self.ask_to_close(id),
                        Some(tab_bar::Action::New) => self.new_tab(),
                        None => {}
                    },
                );
            });
            ui.add_space(2.0);
            let id = self.tab().id;
            ui.push_id(id, |ui| self.request_and_response(ui, &context));
        });

        if settings::show(ui.ctx(), &mut self.settings) {
            self.save_settings();
        }

        if let Some(outcome) = modals::show(ui.ctx(), &mut self.modal, &self.workspace) {
            self.answered(ui, outcome);
        }
        if let Some(undo) = self.toasts.show(ui.ctx()) {
            self.undo_delete(&undo);
        }
    }

    fn shortcuts(&mut self, ui: &Ui) {
        let pressed = |key| {
            ui.input_mut(|input: &mut egui::InputState| input.consume_key(Modifiers::COMMAND, key))
        };
        if pressed(Key::Enter) {
            self.send(false);
        }
        if pressed(Key::S) {
            self.save(self.tab().id, false);
        }
        if pressed(Key::T) {
            self.new_tab();
        }
        if pressed(Key::W) {
            self.ask_to_close(self.tab().id);
        }
    }

    fn request_and_response(&mut self, ui: &mut Ui, context: &tab::Context) {
        let active = self.active;
        let action = request_panel::url_bar(ui, &mut self.tabs[active], context);
        self.request_action(ui, action);
        ui.add_space(4.0);

        let frame = Frame::new();
        if ui.available_width() >= SIDE_BY_SIDE_WIDTH {
            let width = ui.available_width();
            Panel::right("response")
                .resizable(true)
                .default_size(width * 0.5)
                .size_range(260.0..=(width - 300.0))
                .frame(frame.inner_margin(Margin {
                    left: 10,
                    ..Margin::ZERO
                }))
                .show(ui, |ui| self.response(ui));
        } else {
            let height = ui.available_height();
            Panel::bottom("response-below")
                .resizable(true)
                .default_size(height * 0.55)
                .size_range(100.0..=(height - 100.0).max(101.0))
                .frame(frame.inner_margin(Margin {
                    top: 10,
                    ..Margin::ZERO
                }))
                .show(ui, |ui| self.response(ui));
        }
        CentralPanel::default()
            .frame(frame.inner_margin(Margin {
                right: 10,
                ..Margin::ZERO
            }))
            .show(ui, |ui| {
                let active = self.active;
                let action = request_panel::sections(ui, &mut self.tabs[active]);
                self.request_action(ui, action);
            });
    }

    fn response(&mut self, ui: &mut Ui) {
        let active = self.active;
        let tab = self.tab().id;
        match response_panel::ui(ui, &mut self.tabs[active]) {
            Some(response_panel::Action::Save) => {
                self.choose_target(ui, Purpose::SaveBody { tab });
            }
            Some(response_panel::Action::Download) => {
                self.choose_target(ui, Purpose::Download { tab });
            }
            Some(response_panel::Action::SendAnyway) => self.send(true),
            None => {}
        }
    }

    fn choose_target(&mut self, ui: &Ui, purpose: Purpose) {
        if let ResponseState::Done(shown) = &self.tab().response {
            let name = shown.response.suggested_file_name();
            self.dialogs.save_file(ui.ctx(), purpose, &name);
        }
    }

    fn request_action(&mut self, ui: &Ui, action: Option<request_panel::Action>) {
        let tab = self.tab().id;
        match action {
            Some(request_panel::Action::Send) => self.send(false),
            Some(request_panel::Action::Cancel) => self.tabs[self.active].cancel(&mut self.engine),
            Some(request_panel::Action::Save) => self.save(tab, false),
            Some(request_panel::Action::ChooseBodyFile) => {
                self.dialogs.pick_file(ui.ctx(), Purpose::BodyFile { tab });
            }
            Some(request_panel::Action::ChoosePartFile(part)) => {
                self.dialogs
                    .pick_file(ui.ctx(), Purpose::PartFile { tab, part });
            }
            None => {}
        }
    }

    fn send(&mut self, force: bool) {
        let context = self.context(self.active);
        self.tabs[self.active].send(&mut self.engine, &context, force);
    }

    fn context(&self, index: usize) -> tab::Context {
        let tab = &self.tabs[index];
        let entry = tab
            .source
            .as_ref()
            .and_then(|source| self.workspace.entry(&source.root));
        let store = entry.and_then(|entry| entry.store.as_ref().ok());
        let state = entry.map(|entry| entry.state.clone()).unwrap_or_default();
        tab::Context {
            collection: store.map(|store| store.collection().clone()),
            scopes: Arc::new(state.scopes(&tab.request, store)),
        }
    }

    /// Selects the environment of the collection of the open request.
    fn environment_menu(&mut self, ui: &mut Ui) {
        let Some(root) = self.tab().source.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        let Some(entry) = self.workspace.entry(&root) else {
            return;
        };
        let Ok(store) = &entry.store else { return };
        let old = entry.state.environment.clone();
        let mut selected = old.clone();
        let name = old
            .as_ref()
            .and_then(|file| store.environment(file))
            .map_or("No environment", |environment| &environment.name);
        let mut edit = false;
        ComboBox::from_id_salt("environment")
            .width(130.0)
            .selected_text(name)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut selected, None, "No environment");
                for environment in store.environments() {
                    if let Ok(stored) = &environment.environment {
                        let file = Some(environment.file.clone());
                        ui.selectable_value(&mut selected, file, &stored.value.name);
                    }
                }
                ui.separator();
                edit = ui.button("Edit environments…").clicked();
            })
            .response
            .accessible_name("Environment");
        if edit {
            self.settings =
                Settings::new(entry).map(|settings| settings.show_environment(old.as_deref()));
        }
        if selected != old {
            if let Some(entry) = self.workspace.entry_mut(&root) {
                entry.state.environment = selected;
            }
            self.save_state(&root);
        }
    }

    fn save_state(&mut self, root: &Path) {
        let Some(entry) = self.workspace.entry(root) else {
            return;
        };
        let Ok(store) = &entry.store else { return };
        let saved = self.local.save(&state::file_name(store.id()), &entry.state);
        if let Err(error) = saved {
            self.toasts
                .error(format!("Could not save the values: {error}"));
        }
    }

    fn save_settings(&mut self) {
        let Some(settings) = self.settings.take() else {
            return;
        };
        let trash = self.local.trash();
        let Some(entry) = self.workspace.entry_mut(&settings.root) else {
            return;
        };
        let Ok(store) = &mut entry.store else { return };
        match settings.save(store, &mut entry.state, &trash) {
            Ok(()) => self.save_state(&settings.root),
            Err(error) => {
                self.toasts.error(error.to_string());
                self.settings = Some(settings);
            }
        }
    }

    fn sidebar_action(&mut self, ui: &Ui, action: sidebar::Action) {
        use sidebar::Action;
        match action {
            Action::NewCollection => {
                self.modal = Some(Modal::NewCollection {
                    name: "My collection".into(),
                    parent: self.session.collections_dir.display().to_string(),
                });
            }
            Action::OpenCollection => {
                self.dialogs.pick_folder(ui.ctx(), Purpose::OpenCollection);
            }
            Action::CloseCollection(root) => {
                self.workspace.entries.retain(|entry| entry.root != root);
                self.detach(&root, Path::new(""));
                self.save_session();
            }
            Action::RenameCollection(root) => {
                let name = self
                    .workspace
                    .entry_mut(&root)
                    .map_or_else(String::new, |entry| entry.name());
                self.modal = Some(Modal::RenameCollection { root, name });
            }
            Action::Settings(root) => {
                self.settings = self.workspace.entry(&root).and_then(Settings::new);
            }
            Action::Open { root, path } => self.open(root, path),
            Action::NewRequest { root, folder } => {
                self.modal = Some(Modal::NewRequest {
                    root,
                    folder,
                    name: "New request".into(),
                });
            }
            Action::NewFolder { root, folder } => {
                self.modal = Some(Modal::NewFolder {
                    root,
                    folder,
                    name: "New folder".into(),
                });
            }
            Action::Rename { root, path } => {
                let store = self.workspace.store(&root);
                if let Some(node) = store.and_then(|store| store.node(&path)) {
                    let name = node.name().to_owned();
                    self.modal = Some(Modal::Rename { root, path, name });
                }
            }
            Action::Duplicate { root, path } => {
                let copy = self.change(&root, |store| store.duplicate(&path));
                if let Some(copy) = copy {
                    self.open(root, copy);
                }
            }
            Action::Delete { root, path } => self.delete(root, &path),
            Action::Move {
                root,
                path,
                folder,
                index,
            } => {
                let new = self.change(&root, |store| store.move_to(&path, &folder, index));
                if let Some(new) = new {
                    self.moved(&root, &path, &new);
                }
            }
        }
    }

    fn answered(&mut self, ui: &Ui, outcome: Outcome) {
        match outcome {
            Outcome::Confirmed(modal) => self.confirmed(modal),
            Outcome::Discarded(Modal::CloseChanged { tab, .. }) => self.close(tab),
            Outcome::Discarded(_) => {}
            Outcome::ChooseParent => {
                self.dialogs
                    .pick_folder(ui.ctx(), Purpose::NewCollectionParent);
            }
        }
    }

    fn confirmed(&mut self, modal: Modal) {
        match modal {
            Modal::NewCollection { name, parent } => {
                let parent = PathBuf::from(parent.trim());
                match Store::create(&parent, &Collection::new(name.trim())) {
                    Ok(store) => {
                        self.session.collections_dir = parent;
                        self.open_collection(store.root());
                    }
                    Err(error) => self.toasts.error(error.to_string()),
                }
            }
            Modal::RenameCollection { root, name } => {
                self.change(&root, |store| {
                    store.update_collection(|collection| {
                        name.trim().clone_into(&mut collection.name);
                    })
                });
            }
            Modal::NewRequest { root, folder, name } => {
                let request = Request {
                    name: name.trim().into(),
                    ..Request::default()
                };
                let path = self.change(&root, |store| store.create_request(&folder, &request));
                if let Some(path) = path {
                    self.workspace.reveal(&root, &path);
                    self.open(root, path);
                }
            }
            Modal::NewFolder { root, folder, name } => {
                let path = self.change(&root, |store| store.create_folder(&folder, name.trim()));
                if let Some(path) = path {
                    self.workspace.reveal(&root, &path.join("content"));
                }
            }
            Modal::Rename { root, path, name } => {
                let name = name.trim();
                let new = self.change(&root, |store| store.rename(&path, name));
                if let Some(new) = new {
                    for tab in &mut self.tabs {
                        if tab.source.as_ref().is_some_and(|s| s.is(&root, &path)) {
                            name.clone_into(&mut tab.request.name);
                            name.clone_into(&mut tab.saved.name);
                        }
                    }
                    self.moved(&root, &path, &new);
                }
            }
            Modal::SaveAs {
                tab,
                name,
                target,
                close,
            } => {
                let Some((root, folder)) = target else { return };
                let Some(index) = self.index_of(tab) else {
                    return;
                };
                let mut request = self.tabs[index].request.clone();
                name.trim().clone_into(&mut request.name);
                let path = self.change(&root, |store| store.create_request(&folder, &request));
                if let Some(path) = path {
                    self.workspace.reveal(&root, &path);
                    let tab = &mut self.tabs[index];
                    tab.request = request.clone();
                    tab.saved = request;
                    tab.source = Some(Source { root, path });
                    if close {
                        let id = tab.id;
                        self.close(id);
                    }
                }
            }
            Modal::CloseChanged { tab, .. } => self.save(tab, true),
        }
    }

    /// Changes a collection and shows the error if that fails.
    fn change<T>(
        &mut self,
        root: &Path,
        change: impl FnOnce(&mut Store) -> Result<T, Error>,
    ) -> Option<T> {
        match self.workspace.store_mut(root).and_then(change) {
            Ok(value) => Some(value),
            Err(error) => {
                self.toasts.error(error.to_string());
                None
            }
        }
    }

    /// Saves a tab, or asks for a place if it has none.
    fn save(&mut self, id: u64, close: bool) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        let tab = &mut self.tabs[index];
        tab.move_query_to_params();
        let Some(source) = tab.source.clone() else {
            let mut stores = self.workspace.entries.iter().filter(|e| e.store.is_ok());
            let first = stores
                .next()
                .map(|entry| (entry.root.clone(), PathBuf::new()));
            if first.is_none() {
                self.toasts.error("Create a collection first");
                return;
            }
            self.modal = Some(Modal::SaveAs {
                tab: id,
                name: tab.request.name.clone(),
                target: first,
                close,
            });
            return;
        };
        let request = tab.request.clone();
        let saved = tab.saved.clone();
        let result = self.change(&source.root, |store| {
            store.reload()?;
            let current = store.request(&source.path).map(|stored| &stored.value);
            if current != Some(&saved) {
                return Err(Error::Conflict);
            }
            store.save_request(&source.path, &request, false)
        });
        if result.is_some() {
            self.tabs[index].saved = request;
            if close {
                self.close(id);
            }
        }
    }

    fn delete(&mut self, root: PathBuf, path: &Path) {
        let trash = self.local.trash();
        let store = self.workspace.store(&root);
        let name = store
            .and_then(|store| store.node(path))
            .map_or_else(String::new, |node| node.name().to_owned());
        if let Some(deleted) = self.change(&root, |store| store.delete(path, &trash)) {
            self.detach(&root, path);
            self.toasts
                .undoable(format!("Deleted \"{name}\""), Undo { root, deleted });
        }
    }

    fn undo_delete(&mut self, undo: &Undo) {
        let restored = self.change(&undo.root, |store| store.restore(&undo.deleted));
        if let Some(path) = restored {
            self.workspace.reveal(&undo.root, &path);
        }
    }

    /// Handles tabs whose file is gone: changes stay open as a new request.
    fn detach(&mut self, root: &Path, path: &Path) {
        let mut gone = Vec::new();
        for tab in &mut self.tabs {
            let is_inside = tab
                .source
                .as_ref()
                .is_some_and(|source| source.root == root && source.path.starts_with(path));
            if !is_inside {
                continue;
            }
            if tab.is_changed() {
                tab.source = None;
                tab.saved = Request::default();
            } else {
                gone.push(tab.id);
            }
        }
        for id in gone {
            self.close(id);
        }
    }

    /// Makes tabs follow a request or folder to its new path.
    fn moved(&mut self, root: &Path, old: &Path, new: &Path) {
        for source in self.tabs.iter_mut().filter_map(|tab| tab.source.as_mut()) {
            if source.root == root
                && let Ok(rest) = source.path.strip_prefix(old)
            {
                source.path = if rest.as_os_str().is_empty() {
                    new.to_owned()
                } else {
                    new.join(rest)
                };
            }
        }
        if let Some(entry) = self.workspace.entry_mut(root) {
            entry.open_folders = entry
                .open_folders
                .drain()
                .map(|folder| match folder.strip_prefix(old) {
                    Ok(rest) if rest.as_os_str().is_empty() => new.to_owned(),
                    Ok(rest) => new.join(rest),
                    Err(_) => folder,
                })
                .collect();
        }
    }

    fn open(&mut self, root: PathBuf, path: PathBuf) {
        let is_open = |tab: &Tab| tab.source.as_ref().is_some_and(|s| s.is(&root, &path));
        if let Some(index) = self.tabs.iter().position(is_open) {
            self.active = index;
            return;
        }
        let store = self.workspace.store(&root);
        let Some(stored) = store.and_then(|store| store.request(&path)) else {
            return;
        };
        let request = stored.value.clone();
        let tab = Tab::open(self.next_tab, Source { root, path }, request);
        self.next_tab += 1;
        if self.tab().is_blank() {
            self.tabs[self.active] = tab;
        } else {
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
        }
    }

    fn open_collection(&mut self, root: &Path) {
        match self.workspace.open(root, &self.local) {
            Ok(()) => self.save_session(),
            Err(error) => self.toasts.error(error.to_string()),
        }
    }

    fn save_session(&mut self) {
        self.session.collections = self
            .workspace
            .entries
            .iter()
            .map(|entry| entry.root.clone())
            .collect();
        if let Err(error) = self.local.save(SESSION_FILE, &self.session) {
            self.toasts
                .error(format!("Could not save the session: {error}"));
        }
    }

    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    fn select(&mut self, id: u64) {
        if let Some(index) = self.index_of(id) {
            self.active = index;
        }
    }

    fn new_tab(&mut self) {
        self.tabs.push(Tab::new(self.next_tab, Request::default()));
        self.next_tab += 1;
        self.active = self.tabs.len() - 1;
    }

    fn ask_to_close(&mut self, id: u64) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        let tab = &self.tabs[index];
        if tab.is_changed() {
            self.modal = Some(Modal::CloseChanged {
                tab: id,
                name: tab.request.name.clone(),
            });
        } else {
            self.close(id);
        }
    }

    fn close(&mut self, id: u64) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        let mut tab = self.tabs.remove(index);
        tab.cancel(&mut self.engine);
        if self.active > index {
            self.active -= 1;
        }
        if self.tabs.is_empty() {
            self.new_tab();
        }
        self.active = self.active.min(self.tabs.len() - 1);
    }

    fn receive_responses(&mut self) {
        while let Some(event) = self.engine.poll() {
            match event {
                Event::Finished { id, result } => {
                    let is_waiting = |tab: &&mut Tab| matches!(tab.response, ResponseState::Loading { id: current, .. } if current == id);
                    if let Some(tab) = self.tabs.iter_mut().find(is_waiting) {
                        tab.response = match result {
                            Ok(response) => ResponseState::Done(Box::new(Shown::new(*response))),
                            Err(error) => ResponseState::Failed(error),
                        };
                    }
                }
                Event::Downloaded { id, result } => {
                    for tab in &mut self.tabs {
                        if tab.download == Some(id) {
                            tab.download = None;
                        }
                    }
                    match result {
                        Ok(bytes) => self
                            .toasts
                            .info(format!("Saved {}", response_panel::size(bytes))),
                        Err(error) => self.toasts.error(error),
                    }
                }
            }
        }
    }

    fn receive_paths(&mut self, ui: &Ui) {
        for (purpose, path) in self.dialogs.poll() {
            match purpose {
                Purpose::OpenCollection => self.open_collection(&path),
                Purpose::NewCollectionParent => {
                    if let Some(Modal::NewCollection { parent, .. }) = &mut self.modal {
                        *parent = path.display().to_string();
                    }
                }
                Purpose::BodyFile { tab }
                | Purpose::PartFile { tab, .. }
                | Purpose::SaveBody { tab }
                | Purpose::Download { tab } => {
                    // The tab may be closed by now.
                    if let Some(index) = self.index_of(tab) {
                        self.use_path(index, &purpose, path);
                    }
                }
            }
            ui.ctx().request_repaint();
        }
    }

    fn use_path(&mut self, index: usize, purpose: &Purpose, path: PathBuf) {
        let context = self.context(index);
        let tab = &mut self.tabs[index];
        match (purpose, &mut tab.request.body) {
            (Purpose::BodyFile { .. }, Body::File { path: target, .. }) => {
                *target = path.display().to_string();
            }
            (Purpose::PartFile { part, .. }, Body::Multipart { parts }) => {
                if let Some(part) = parts.get_mut(*part) {
                    part.value = PartValue::File(path.display().to_string());
                }
            }
            (Purpose::SaveBody { .. }, _) => self.save_body(index, &path),
            (Purpose::Download { .. }, _) => match tab.prepare(&context, true) {
                Ok(request) => tab.download = Some(self.engine.download(request, path)),
                Err(state) => tab.response = state,
            },
            _ => {}
        }
    }

    fn save_body(&mut self, index: usize, path: &Path) {
        let ResponseState::Done(shown) = &self.tabs[index].response else {
            return;
        };
        match std::fs::write(path, shown.response.body.bytes.as_slice()) {
            Ok(()) => self.toasts.info(format!("Saved to {}", path.display())),
            Err(error) => self
                .toasts
                .error(format!("Could not write {}: {error}", path.display())),
        }
    }

    pub fn request_mut(&mut self) -> &mut Request {
        &mut self.tabs[self.active].request
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        App::ui(self, ui);
    }
}
