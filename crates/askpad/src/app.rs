//! Ties the panels, the collections, the HTTP engine and the dialogs together.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use askpad_core::{
    bundle::files_of,
    certificates::{self, Candidates},
    codegen::Language,
    http::{self, Engine, SendId},
    import::curl,
    local::{LocalStore, PREFERENCES_FILE, default_collections_dir},
    log::State,
    model::{Body, Collection, PartValue, Request},
    oauth::Tokens,
    proxy::Setting as ProxySetting,
    resolve::resolve_message,
    state,
    storage::{Error, Store, moved_path},
    trash::Trash,
    updates::LATEST_RELEASE,
};
use eframe::egui::{
    self, Align, CentralPanel, ComboBox, Context, Event, Frame, Key, Layout, Margin, Modifiers,
    Panel, Ui, ViewportCommand,
};
use serde::{Deserialize, Serialize};

use crate::{
    about_window::AboutWindow,
    certificate_panel::FileKind,
    code_window::{self, CodeWindow},
    cookie_window::{self, CookieWindow},
    deleted_window::DeletedWindow,
    dialogs::Dialogs,
    fields,
    folder_settings::{self, FolderSettings},
    folder_window::FolderWindow,
    history_window::{self, HistoryWindow, Scope},
    modals::{self, ExportOptions, Modal, Outcome},
    password::{Password, PasswordWindow},
    preferences::Preferences,
    proxy_window::ProxyWindow,
    quick_open::{self, QuickOpen},
    request_panel, response_panel,
    response_panel::Shown,
    sent_panel::SentView,
    settings::{self, Settings},
    sidebar,
    stream_panel::StreamView,
    sync_panel::SyncPanel,
    tab::{self, Origin, ResponseState, SavedTab, Source as FileSource, Tab},
    tab_bar, theme,
    toasts::Toasts,
    token_panel::{self, Pending},
    window_size::{self, WindowSize},
    workspace::{Entry, Workspace},
};

/// Below this width, the response goes under the request.
const SIDE_BY_SIDE_WIDTH: f32 = 820.0;
mod about;
mod captures;
mod deleted;
mod folder;
mod folders;
mod history;
mod locking;
mod proxy;
mod saving;
mod secrets;
mod secrets_file;
mod syncing;
mod tokens;
mod transfer;

const SESSION_FILE: &str = "session.json";
/// Changes are written to the session at most this often.
const SESSION_INTERVAL: Duration = Duration::from_secs(2);

/// What is remembered between two starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Session {
    tabs: Vec<SavedTab>,
    active: usize,
    /// Used the last time for showing code.
    language: Language,
    keep_history: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            language: Language::default(),
            keep_history: true,
        }
    }
}

/// What is needed before the password is entered. This is never encrypted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Basics {
    preferences: Preferences,
    window: WindowSize,
    collections: Vec<PathBuf>,
    /// The folder that holds all collections.
    collections_dir: PathBuf,
    /// Collections in the folder that the user does not want to see.
    closed: BTreeSet<PathBuf>,
    proxy: ProxySetting,
}

impl Default for Basics {
    fn default() -> Self {
        Self {
            preferences: Preferences::default(),
            window: WindowSize::default(),
            collections: Vec::new(),
            collections_dir: default_collections_dir(),
            closed: BTreeSet::new(),
            proxy: ProxySetting::default(),
        }
    }
}

enum Purpose {
    BodyFile {
        tab: u64,
    },
    PartFile {
        tab: u64,
        part: usize,
    },
    SaveBody {
        tab: u64,
    },
    Download {
        tab: u64,
    },
    OpenCollection,
    CollectionsFolder,
    Certificate(FileKind),
    Import,
    Export {
        root: PathBuf,
        path: PathBuf,
        name: String,
        options: ExportOptions,
    },
    /// Without a password, the file is readable.
    ExportSecrets {
        root: PathBuf,
        password: Option<Password>,
    },
    ImportSecrets(PathBuf),
}

pub struct App {
    engine: Engine,
    local: LocalStore,
    session: Session,
    /// The session as it is on disk.
    saved_session: Session,
    basics: Basics,
    /// `None` if they are not on disk yet.
    saved_basics: Option<Basics>,
    window: window_size::Watcher,
    dialogs: Dialogs<Purpose>,
    transfers: Vec<transfer::Transfer>,
    toasts: Toasts,
    modal: Option<Modal>,
    settings: Option<Settings>,
    folder_settings: Option<FolderSettings>,
    code: Option<CodeWindow>,
    cookies: Option<CookieWindow>,
    history: Option<HistoryWindow>,
    quick_open: Option<QuickOpen>,
    password: Option<PasswordWindow>,
    folder_window: Option<FolderWindow>,
    deleted: Option<DeletedWindow>,
    about: Option<AboutWindow>,
    proxy: Option<ProxyWindow>,
    /// Where the newest release is described.
    latest_release: String,
    sync: SyncPanel,
    workspace: Workspace,
    /// Never empty.
    tabs: Vec<Tab>,
    active: usize,
    next_tab: u64,
    session_checked: Instant,
    /// False until the secrets are open, or the user continues without them.
    is_started: bool,
    /// The user agreed to lose changes.
    may_quit: bool,
    pending_tokens: Vec<Pending>,
    /// For requests without a collection. They are never written.
    loose_tokens: Arc<Tokens>,
}

impl App {
    pub fn new(ctx: &Context, local: LocalStore) -> std::io::Result<Self> {
        theme::install(ctx);
        let wake = ctx.clone();
        // Until version 0.4, all of this was in the session.
        let basics: Basics = local
            .load_plain(PREFERENCES_FILE)
            .or_else(|| local.load_plain(SESSION_FILE))
            .unwrap_or_default();
        basics.preferences.apply(ctx);
        let password = Some(PasswordWindow::new(&local, true));
        Ok(Self {
            engine: Engine::new(move || wake.request_repaint())?,
            local,
            dialogs: Dialogs::default(),
            transfers: Vec::new(),
            toasts: Toasts::default(),
            modal: None,
            settings: None,
            folder_settings: None,
            code: None,
            cookies: None,
            history: None,
            quick_open: None,
            password,
            folder_window: None,
            deleted: None,
            about: None,
            proxy: None,
            latest_release: LATEST_RELEASE.to_owned(),
            sync: SyncPanel::new(basics.collections_dir.clone()),
            workspace: Workspace::default(),
            active: 0,
            basics,
            saved_basics: None,
            window: window_size::Watcher::default(),
            saved_session: Session::default(),
            session: Session::default(),
            tabs: vec![Self::first_tab()],
            next_tab: 1,
            session_checked: Instant::now(),
            is_started: false,
            may_quit: false,
            pending_tokens: Vec::new(),
            loose_tokens: Arc::default(),
        })
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        self.window.watch(ui.ctx(), &mut self.basics.window);
        if self.is_waiting_for_password(ui) {
            return;
        }
        self.guard_drafts(ui);
        self.receive_responses(ui);
        self.receive_paths(ui);
        self.receive_transfers();
        let dropped = ui.input_mut(|input| std::mem::take(&mut input.raw.dropped_files));
        for file in dropped {
            self.import(file.path());
        }
        if ui.input(|input| input.events.contains(&Event::WindowFocused(true))) {
            self.reload_collections();
            self.sync.focused();
        }
        self.poll_sync(ui.ctx());
        self.keep_session(ui);
        if !self.has_window() {
            self.shortcuts(ui);
        }
        let context = self.context(self.active);
        fields::set_scopes(ui.ctx(), context.scopes.clone());

        self.locked_bar(ui);
        let folder = self.basics.collections_dir.clone();
        let view = sidebar::View {
            is_locked: self.local.is_locked(),
            folder: &folder,
        };
        let frame = Frame::side_top_panel(ui.style()).inner_margin(Margin::same(10));
        Panel::left("sidebar")
            .resizable(true)
            .default_size(230.0)
            .size_range(150.0..=480.0)
            .frame(frame)
            .show(ui, |ui| {
                Panel::bottom("sync")
                    .resizable(false)
                    .frame(Frame::new().inner_margin(Margin::symmetric(0, 8)))
                    .show(ui, |ui| self.show_sync_bar(ui));
                let source = self.tabs[self.active].source.as_ref();
                let active = source.map(|source| (source.root.as_path(), source.path.as_path()));
                if let Some(action) = sidebar::ui(ui, &mut self.workspace, active, view) {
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
                        Some(tab_bar::Action::CloseOthers(id)) => self.close_others(id),
                        Some(tab_bar::Action::SaveAll) => self.save_all(),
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
        if folder_settings::show(ui.ctx(), &mut self.folder_settings) {
            self.save_folder_settings();
        }
        if let Some(settings) = &mut self.settings
            && let Some(kind) = settings.certificates.take_choice()
        {
            self.dialogs.pick_file(ui.ctx(), Purpose::Certificate(kind));
        }

        if let Some(window) = &mut self.code {
            let is_open = code_window::show(ui.ctx(), window);
            self.session.language = window.language;
            if !is_open {
                self.code = None;
            }
        }
        if let Some(window) = &self.cookies {
            if !cookie_window::show(ui.ctx(), window) {
                self.cookies = None;
            }
            self.save_cookies();
        }
        if let Some(window) = &mut self.history {
            let action = history_window::show(ui.ctx(), window);
            self.session.keep_history = window.is_kept;
            if let Some(action) = action {
                self.history_action(&action);
            }
        }
        self.basics.preferences = Preferences::read(ui.ctx());
        self.show_password_window(ui);
        self.show_folder_window(ui);
        self.show_deleted_window(ui.ctx());
        self.show_about_window(ui.ctx());
        self.show_proxy_window(ui.ctx());
        self.show_sync_window(ui.ctx());
        if let Some(window) = &mut self.quick_open
            && let Some(outcome) = window.show(ui.ctx())
        {
            self.quick_open = None;
            if let quick_open::Outcome::Open(root, path) = outcome {
                self.workspace.reveal(&root, &path);
                self.open(root, path);
            }
        }
        if let Some(outcome) = modals::show(ui.ctx(), &mut self.modal, &self.workspace) {
            self.answered(ui, outcome);
        }
        if let Some(undo) = self.toasts.show(ui.ctx()) {
            self.undo_delete(&undo);
        }
    }

    fn has_window(&self) -> bool {
        self.modal.is_some()
            || self.settings.is_some()
            || self.folder_settings.is_some()
            || self.code.is_some()
            || self.cookies.is_some()
            || self.history.is_some()
            || self.quick_open.is_some()
            || self.password.is_some()
            || self.folder_window.is_some()
            || self.deleted.is_some()
            || self.about.is_some()
            || self.proxy.is_some()
            || self.sync.has_window()
    }

    fn shortcuts(&mut self, ui: &Ui) {
        let pressed = |key| {
            ui.input_mut(|input: &mut egui::InputState| input.consume_key(Modifiers::COMMAND, key))
        };
        if pressed(Key::Enter) {
            if self.tab().open_socket().is_some() {
                self.send_message(self.tab().message);
            } else {
                self.send(false);
            }
        }
        // `pressed` ignores Shift, so these come first.
        let pressed_with_shift = |key| {
            let modifiers = Modifiers::COMMAND | Modifiers::SHIFT;
            ui.input_mut(|input| input.consume_key(modifiers, key))
        };
        if pressed_with_shift(Key::S) {
            self.save_all();
        }
        if pressed_with_shift(Key::W) {
            self.close_others(self.tab().id);
        }
        if pressed(Key::S) {
            self.save(self.tab().id, false);
        }
        if pressed(Key::T) || pressed(Key::N) {
            self.new_tab();
        }
        if pressed(Key::W) {
            self.ask_to_close(self.tab().id);
        }
        if pressed(Key::K) {
            self.search_requests();
        }
        if pressed(Key::F) {
            let tab = &mut self.tabs[self.active];
            if !tab.body_search.open_at_cursor(ui.ctx())
                && let ResponseState::Done(shown) = &mut tab.response
            {
                shown.open_search();
            }
        }
        let step_tab = |modifiers| ui.input_mut(|input| input.consume_key(modifiers, Key::Tab));
        let count = self.tabs.len();
        if step_tab(Modifiers::CTRL | Modifiers::SHIFT) {
            self.active = (self.active + count - 1) % count;
        } else if step_tab(Modifiers::CTRL) {
            self.active = (self.active + 1) % count;
        }
    }

    fn search_requests(&mut self) {
        self.quick_open = Some(QuickOpen::new(&self.workspace));
    }

    fn request_and_response(&mut self, ui: &mut Ui, context: &tab::Context) {
        let active = self.active;
        let original = self.original_of(active);
        let is_wanted = request_panel::history_line(ui, &self.tabs[active], original.is_some());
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
                let action = request_panel::sections(ui, &mut self.tabs[active], context);
                self.request_action(ui, action);
            });
        if let Some(FileSource { root, path }) = original.filter(|_| is_wanted) {
            self.workspace.reveal(&root, &path);
            self.open(root, path);
        }
    }

    fn response(&mut self, ui: &mut Ui) {
        // Otherwise the panel shrinks to a short content and stays that small.
        ui.take_available_space();
        let active = self.active;
        let tab = self.tab().id;
        match response_panel::ui(ui, &mut self.tabs[active]) {
            Some(response_panel::Action::Save) => {
                self.choose_target(ui, Purpose::SaveBody { tab });
            }
            Some(response_panel::Action::Download) => {
                self.choose_target(ui, Purpose::Download { tab });
            }
            Some(response_panel::Action::SendAnyway) => {
                self.confirm_files(self.active);
                self.send(true);
            }
            Some(response_panel::Action::GetToken) => {
                self.token_action(token_panel::Action::Get);
            }
            Some(response_panel::Action::UseAsVariable(location)) => {
                self.ask_for_variable(&location);
            }
            Some(response_panel::Action::History) => {
                if let Some(FileSource { root, path }) = self.tab().source.clone()
                    && !self.needs_password()
                {
                    self.show_history(Scope::Request { root, path });
                }
            }
            None => {}
        }
    }

    fn choose_target(&mut self, ui: &Ui, purpose: Purpose) {
        let response = match &self.tab().response {
            ResponseState::Done(shown) => &shown.response,
            ResponseState::Stream(view) => &view.stream.response,
            _ => return,
        };
        let name = response.suggested_file_name();
        self.dialogs.save_file(ui.ctx(), purpose, &name);
    }

    fn request_action(&mut self, ui: &Ui, action: Option<request_panel::Action>) {
        let tab = self.tab().id;
        match action {
            Some(request_panel::Action::Send) => self.send(false),
            Some(request_panel::Action::Cancel) => self.tabs[self.active].cancel(&mut self.engine),
            Some(request_panel::Action::Save) => self.save(tab, false),
            Some(request_panel::Action::SendMessage(index)) => self.send_message(index),
            Some(request_panel::Action::ImportCurl(text)) => {
                if let Some(imported) = self.read_curl(&text) {
                    let tab = &mut self.tabs[self.active];
                    let has_name = tab.source.is_some();
                    let old = std::mem::replace(&mut tab.request, imported);
                    tab.request.variables = old.variables;
                    tab.request.captures = old.captures;
                    if has_name {
                        tab.request.name = old.name;
                    }
                    tab.check_json();
                }
            }
            Some(request_panel::Action::ShowCode) => {
                self.tabs[self.active].move_query_to_params();
                let context = self.context(self.active);
                let request = self.tab().request.clone();
                let language = self.session.language;
                self.code = Some(CodeWindow::new(request, context, language));
            }
            Some(request_panel::Action::Token(action)) => self.token_action(action),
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
        if self.asks_for_servers(force) {
            return;
        }
        let context = self.context(self.active);
        let root = self.tab().root().map(Path::to_owned);
        let entry = root.and_then(|root| self.workspace.entry(&root));
        let environment = entry.and_then(|entry| entry.state.environment.clone());
        let store = entry.and_then(|entry| entry.store.as_ref().ok());
        let collection = store.map(Store::id);
        let tab = &mut self.tabs[self.active];
        tab.sent_with = environment;
        let source = tab.source.as_ref().filter(|_| collection.is_some());
        tab.origin = Origin {
            collection,
            path: source.map(|source| source.path.clone()),
        };
        tab.send(&mut self.engine, &context, force);
    }

    fn send_message(&mut self, index: usize) {
        let context = self.context(self.active);
        let tab = &self.tabs[self.active];
        let Body::WebSocket { messages } = &tab.request.body else {
            return;
        };
        let Some((message, socket)) = messages.get(index).zip(tab.open_socket()) else {
            return;
        };
        match resolve_message(message, &context.scopes) {
            Ok(resolved) => socket.send(resolved),
            Err(error) => self.toasts.error(format!("Not sent: {error}")),
        }
    }

    fn read_curl(&mut self, text: &str) -> Option<Request> {
        match curl::parse(text) {
            Ok(imported) => {
                for note in imported.notes {
                    self.toasts.info(note);
                }
                Some(imported.request)
            }
            Err(error) => {
                self.toasts.error(error);
                None
            }
        }
    }

    fn context(&self, index: usize) -> tab::Context {
        let tab = &self.tabs[index];
        let entry = tab.root().and_then(|root| self.workspace.entry(root));
        let store = entry.and_then(|entry| entry.store.as_ref().ok());
        let mut state = entry.map(|entry| entry.state.clone()).unwrap_or_default();
        let mut request = Request {
            variables: tab.request.variables.clone(),
            ..Request::default()
        };
        for variable in &mut request.variables {
            // Values from responses are often tokens.
            let captured = tab.captured.get(variable.name.trim());
            variable.secret |= !variable.value.is_empty() && captured == Some(&variable.value);
        }
        let mut scopes = state.scopes(&request, store);
        scopes.is_locked = self.local.is_locked();
        if self.local.is_locked() {
            // Which files need a confirmation is not known now.
            let files = files_of(&tab.request).into_iter();
            state.unconfirmed_files = files.map(str::to_owned).collect();
        }
        let certificates = entry
            .filter(|entry| !entry.certificates.is_empty())
            .map(|entry| {
                // A request from others must not choose who gets a certificate.
                let scopes = entry.state.scopes(&Request::default(), store);
                let environment = entry.state.environment.as_deref();
                Candidates::new(&entry.certificates, environment, &scopes)
            });
        // A request without a file is in no folder.
        let path = tab.source.as_ref().map(|source| source.path.as_path());
        let inherited = store.map(|store| store.settings_for(path.unwrap_or(Path::new(""))));
        let (collection, inherited_auth, problem) = match inherited {
            Some(Ok(inherited)) => {
                let auth = folder_settings::describe(&inherited);
                (Some(inherited.collection), auth, None)
            }
            Some(Err(error)) => {
                let problem =
                    format!("The auth and headers of this request are not known: {error}");
                (
                    None,
                    "A folder around it cannot be read".into(),
                    Some(problem),
                )
            }
            None => (None, "The request is in no collection".into(), None),
        };
        tab::Context {
            certificates: certificates.unwrap_or_default(),
            collection,
            inherited_auth,
            problem,
            scopes: Arc::new(scopes),
            cookies: entry.map(|entry| Arc::clone(&entry.cookies)),
            tokens: Arc::clone(entry.map_or(&self.loose_tokens, |entry| &entry.tokens)),
            environment: entry.and_then(|entry| entry.state.environment.clone()),
            pending_tokens: self.pending_tokens.clone(),
            unconfirmed_files: state.unconfirmed_files,
        }
    }

    /// Selects the environment of the collection of the open request.
    fn environment_menu(&mut self, ui: &mut Ui) {
        let Some(root) = self.tab().root().map(Path::to_owned) else {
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
            self.settings = Settings::new(entry, self.local.is_locked())
                .map(|settings| settings.show_environment(old.as_deref()));
        }
        if selected != old {
            if let Some(entry) = self.workspace.entry_mut(&root) {
                entry.state.environment = selected;
            }
            self.save_state(&root);
        }
    }

    /// Returns false if there was an error, which is shown.
    fn save_state(&mut self, root: &Path) -> bool {
        let saved = self.try_save_state(root);
        if let Err(error) = &saved {
            self.toasts.error(error.to_string());
        }
        saved.is_ok()
    }

    fn try_save_state(&self, root: &Path) -> Result<(), Error> {
        if self.local.is_locked() {
            return Ok(());
        }
        let Some(entry) = self.workspace.entry(root) else {
            return Ok(());
        };
        let Ok(store) = &entry.store else {
            return Ok(());
        };
        self.local
            .save(&state::file_name(store.id()), &entry.state)
            .map_err(|error| Error::Other(format!("Could not save the values: {error}")))
    }

    fn save_cookies(&mut self) {
        if self.local.is_locked() {
            return;
        }
        for entry in &self.workspace.entries {
            if let Err(error) = entry.save_cookies(&self.local) {
                self.toasts
                    .error(format!("Could not save the cookies: {error}"));
            }
        }
    }

    fn save_settings(&mut self) {
        let Some(mut settings) = self.settings.take() else {
            return;
        };
        let trash = Trash::new(&self.local);
        let hidden = settings.hide_typed_secrets(&self.workspace);
        if (settings.deletes() || !hidden.is_empty()) && self.needs_password() {
            self.settings = Some(settings);
            return;
        }
        let Some(entry) = self.workspace.entry_mut(&settings.root) else {
            return;
        };
        let Ok(store) = &mut entry.store else { return };
        if let Some(rows) = settings.certificates.rows()
            && rows != entry.certificates.as_slice()
        {
            if let Err(error) = certificates::save(&self.local, store.id(), rows) {
                self.toasts
                    .error(format!("Could not save the certificates: {error}"));
                self.settings = Some(settings);
                return;
            }
            entry.certificates = Arc::new(rows.to_vec());
            self.engine.forget_clients();
        }
        let saved = settings.save(store, &mut entry.state, &trash);
        self.workspace.sort();
        match saved {
            Ok(()) => {
                self.save_state(&settings.root);
                self.show_hidden(&hidden);
                self.sync.check();
            }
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
                    folder: self.basics.collections_dir.display().to_string(),
                });
            }
            Action::OpenCollection => {
                self.dialogs.pick_folder(ui.ctx(), Purpose::OpenCollection);
            }
            Action::Import => self.dialogs.pick_file(ui.ctx(), Purpose::Import),
            Action::ImportFolder => self.dialogs.pick_folder(ui.ctx(), Purpose::Import),
            Action::Export { root, path } => self.ask_to_export(root, path),
            Action::ExportSecrets(root) => self.ask_to_export_secrets(root),
            Action::ImportSecrets(root) => self.pick_secrets_file(ui, root),
            Action::ImportCurl => {
                self.modal = Some(Modal::ImportCurl {
                    text: String::new(),
                });
            }
            Action::CloseCollection(root) => self.close_collection(root),
            Action::Search => self.search_requests(),
            Action::Folder => self.open_folder_window(),
            Action::RenameCollection(root) => {
                let name = self
                    .workspace
                    .entry_mut(&root)
                    .map_or_else(String::new, |entry| entry.name());
                self.modal = Some(Modal::RenameCollection { root, name });
            }
            Action::Settings(root) => {
                let is_locked = self.local.is_locked();
                let entry = self.workspace.entry(&root);
                self.settings = entry.and_then(|entry| Settings::new(entry, is_locked));
            }
            Action::FolderSettings { root, path } => self.open_folder_settings(root, path),
            Action::Password => self.open_password_window(),
            Action::Deleted => self.open_deleted_window(),
            Action::Proxy => self.open_proxy_window(),
            Action::About => self.about = Some(AboutWindow::new(ui.ctx())),
            Action::History(_) | Action::Cookies(_) if self.needs_password() => {}
            Action::History(scope) => self.show_history(scope),
            Action::Cookies(root) => {
                self.cookies = self.workspace.entry(&root).map(|entry| CookieWindow {
                    jar: Arc::clone(&entry.cookies),
                    collection: entry.name(),
                });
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
            Action::Rename { root, path }
            | Action::Duplicate { root, path }
            | Action::Delete { root, path }
                if self.has_locked_secrets(&root, &path) => {}
            Action::Move {
                root, path, folder, ..
            } if path.parent() != Some(&folder) && self.has_locked_secrets(&root, &path) => {}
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
                    self.forget_history(&root, &copy);
                    self.copy_secrets(&root, &path, &copy);
                    self.open(root, copy);
                }
            }
            Action::Delete { root, path } => self.delete(root, &path),
            Action::Move {
                root,
                path,
                folder,
                index,
            } => self.move_item(&root, &path, &folder, index),
        }
    }

    fn answered(&mut self, ui: &Ui, outcome: Outcome) {
        match outcome {
            Outcome::Confirmed(modal) => self.confirmed(ui, modal),
            Outcome::Discarded(Modal::CloseChanged { tab, .. }) => self.close(tab),
            Outcome::Discarded(Modal::CloseOthers { tabs }) => {
                for tab in tabs {
                    self.close(tab);
                }
            }
            Outcome::Discarded(Modal::Conflict { tab, close, .. }) => {
                self.load_from_disk(tab);
                if close {
                    self.close(tab);
                }
            }
            Outcome::Discarded(Modal::QuitLocked { .. }) => self.open_password_window(),
            Outcome::Discarded(_) => {}
        }
    }

    fn confirmed(&mut self, ui: &Ui, modal: Modal) {
        match modal {
            Modal::Imported(_) | Modal::SecretsImported { .. } | Modal::CloseOthers { .. } => {}
            Modal::QuitLocked { .. } => {
                self.may_quit = true;
                ui.ctx().send_viewport_cmd(ViewportCommand::Close);
            }
            Modal::Export {
                root,
                path,
                name,
                options,
            } => self.choose_export_file(ui, root, path, name, options),
            Modal::ExportSecrets {
                root,
                name,
                count,
                options,
            } => {
                if options.is_readable {
                    self.modal = Some(Modal::ExportReadable { root, name, count });
                } else {
                    self.choose_secrets_file(ui, root, &name, Some(options.password));
                }
            }
            Modal::ExportReadable { root, name, .. } => {
                self.choose_secrets_file(ui, root, &name, None);
            }
            Modal::ImportSecrets(import) => self.store_secrets(*import),
            Modal::ImportCurl { text } => {
                if let Some(request) = self.read_curl(&text) {
                    if !self.tab().is_blank() {
                        self.new_tab();
                    }
                    let id = self.tab().id;
                    // Different from an empty request, so it counts as not saved.
                    self.tabs[self.active] = Tab {
                        collection: self.tab().collection.clone(),
                        ..Tab::new(id, request)
                    };
                }
            }
            Modal::NewCollection { name, .. } => {
                let folder = &self.basics.collections_dir;
                match Store::create(folder, &Collection::new(name.trim())) {
                    Ok(store) => self.open_collection(store.root()),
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
                    self.forget_history(&root, &path);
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
                if !self.hide_typed_secrets(index, &root) {
                    return;
                }
                let mut request = self.tabs[index].without_captured();
                name.trim().clone_into(&mut request.name);
                if let Some((path, saved)) = self.create_with_secrets(&root, &folder, &request) {
                    self.workspace.reveal(&root, &path);
                    let tab = &mut self.tabs[index];
                    tab.request.name.clone_from(&request.name);
                    tab.saved = saved;
                    tab.source = Some(FileSource { root, path });
                    tab.history = None;
                    if close && !tab.is_changed() {
                        let id = tab.id;
                        self.close(id);
                    }
                }
            }
            modal @ Modal::ImportPassword { .. } => self.open_import(ui.ctx(), modal),
            Modal::CloseChanged { tab, .. } => self.save(tab, true),
            Modal::Conflict { tab, close, .. } => self.write(tab, close, true),
            Modal::UseAsVariable {
                tab, path, name, ..
            } => self.use_as_variable(tab, path, &name),
            Modal::TokenServers { tab, servers, next } => {
                self.servers_confirmed(tab, &servers, next);
            }
        }
    }

    /// Changes a collection and shows the error if that fails.
    fn change<T>(
        &mut self,
        root: &Path,
        change: impl FnOnce(&mut Store) -> Result<T, Error>,
    ) -> Option<T> {
        match self.try_change(root, change) {
            Ok(value) => Some(value),
            Err(error) => {
                self.toasts.error(error.to_string());
                None
            }
        }
    }

    fn try_change<T>(
        &mut self,
        root: &Path,
        change: impl FnOnce(&mut Store) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.sync.check();
        let result = self.workspace.store_mut(root).and_then(change);
        // Many changes read the collection again, so even its name can be another one now.
        self.workspace.sort();
        result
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
            let is_own = |entry: &&Entry| tab.collection.as_ref() == Some(&entry.root);
            let own = stores.clone().find(is_own);
            let first = own
                .or_else(|| stores.next())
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
        let name = tab.request.name.clone();
        self.reload(&source.root);
        let Some(index) = self.index_of(id) else {
            return;
        };
        let tab = &self.tabs[index];
        if tab.source.is_none() {
            // The file is gone, so the tab needs a new place.
            self.save(id, close);
            return;
        }
        if self.is_current(tab) {
            self.write(id, close, false);
        } else {
            self.modal = Some(Modal::Conflict {
                tab: id,
                name,
                close,
            });
        }
    }

    /// Whether the file of a tab is still what its changes are based on.
    fn is_current(&self, tab: &Tab) -> bool {
        let source = tab.source.as_ref();
        source
            .and_then(|source| self.workspace.request(&source.root, &source.path))
            .is_some_and(|current| current == tab.saved)
    }

    /// Writes a tab to its file. With `force`, whatever is there is replaced.
    fn write(&mut self, id: u64, close: bool, force: bool) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        let Some(source) = self.tabs[index].source.clone() else {
            return;
        };
        if !self.hide_typed_secrets(index, &source.root) {
            return;
        }
        if let Err(error) = self.write_file(index, &source, force) {
            self.toasts.error(error.to_string());
        } else if close && !self.tabs[index].is_changed() {
            self.close(id);
        }
    }

    /// Typed secrets must be moved into variables before.
    fn write_file(&mut self, index: usize, source: &FileSource, force: bool) -> Result<(), Error> {
        let request = self.tabs[index].without_captured();
        self.tabs[index].saved = self.save_with_secrets(source, &request, force)?;
        Ok(())
    }

    fn load_from_disk(&mut self, id: u64) {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        let source = tab.source.as_ref();
        let stored = source.and_then(|s| self.workspace.request(&s.root, &s.path));
        if let Some(stored) = stored {
            tab.replace(stored);
        } else {
            self.toasts.error("The file cannot be read");
        }
    }

    /// Picks up what other programs, such as git, changed.
    fn reload_collections(&mut self) {
        let roots = self
            .workspace
            .entries
            .iter()
            .map(|entry| entry.root.clone());
        for root in roots.collect::<Vec<_>>() {
            self.reload(&root);
        }
        self.scan_folder();
    }

    fn reload(&mut self, root: &Path) {
        let Some(entry) = self.workspace.entry_mut(root) else {
            return;
        };
        if !entry.reload(&self.local) {
            return;
        }
        self.workspace.sort();
        let Some(entry) = self.workspace.entry(root) else {
            return;
        };
        let Ok(store) = &entry.store else { return };
        let mut gone = Vec::new();
        for tab in &mut self.tabs {
            let Some(source) = tab.source.as_ref().filter(|source| source.root == root) else {
                continue;
            };
            if let Some(stored) = store.request(&source.path) {
                tab.refresh(&entry.state.load_request(&source.path, &stored.value));
            } else if store.node(&source.path).is_none() {
                gone.push(source.path.clone());
            }
        }
        for path in gone {
            self.detach(root, &path);
        }
    }

    /// Saves open tabs and drafts, so that a crash loses at most a few seconds.
    fn keep_session(&mut self, ui: &Ui) {
        let saved = self.saved_basics.as_ref().map(|basics| basics.window);
        // A new size of the window is not an event.
        if saved != Some(self.basics.window) || ui.input(|input| !input.events.is_empty()) {
            ui.ctx().request_repaint_after(SESSION_INTERVAL);
        }
        if self.session_checked.elapsed() >= SESSION_INTERVAL {
            self.save_session();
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
                tab.collection = Some(root.to_owned());
                tab.source = None;
                tab.origin.path = None;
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
        if old != new {
            self.move_secrets(root, old, new);
            self.move_history(root, old, new);
        }
        for tab in &mut self.tabs {
            if let Some(source) = &mut tab.source
                && source.root == root
                && let Some(moved) = moved_path(&source.path, old, new)
            {
                if tab.origin.path.is_some() {
                    tab.origin.path = Some(moved.clone());
                }
                source.path = moved;
            }
            if let Some(copy) = &mut tab.history
                && let Some(original) = &mut copy.original
                && original.root == root
                && let Some(moved) = moved_path(&original.path, old, new)
            {
                original.path = moved;
            }
        }
        if let Some(entry) = self.workspace.entry_mut(root) {
            entry.open_folders = entry
                .open_folders
                .drain()
                .map(|folder| moved_path(&folder, old, new).unwrap_or(folder))
                .collect();
        }
    }

    /// The request that a copy from the history was sent from, if it is still there.
    fn original_of(&self, index: usize) -> Option<FileSource> {
        let original = self.tabs[index].history.as_ref()?.original.as_ref()?;
        let node = self.workspace.store(&original.root)?.node(&original.path);
        node.map(|_| original.clone())
    }

    fn open(&mut self, root: PathBuf, path: PathBuf) {
        let is_open = |tab: &Tab| tab.source.as_ref().is_some_and(|s| s.is(&root, &path));
        if let Some(index) = self.tabs.iter().position(is_open) {
            self.active = index;
            return;
        }
        let Some(request) = self.workspace.request(&root, &path) else {
            return;
        };
        let tab = Tab::open(self.next_tab, FileSource { root, path }, request);
        self.next_tab += 1;
        if self.tab().is_blank() {
            self.tabs[self.active] = tab;
        } else {
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
        }
    }

    fn open_collection(&mut self, root: &Path) {
        self.sync.check();
        match self.workspace.open(root, &self.local) {
            Ok(()) => {
                self.basics.closed.remove(root);
                self.save_session();
            }
            Err(error) => self.toasts.error(error.to_string()),
        }
    }

    fn save_session(&mut self) {
        self.session_checked = Instant::now();
        if self
            .password
            .as_ref()
            .is_some_and(PasswordWindow::is_running)
        {
            return;
        }
        if !self.is_started {
            // The collections are not loaded yet, so nothing else can have changed.
            if self.window.is_changed() {
                self.save_basics();
            }
            return;
        }
        let entries = self.workspace.entries.iter();
        self.basics.collections = entries.map(|entry| entry.root.clone()).collect();
        self.save_basics();
        if self.local.is_locked() {
            return;
        }
        let is_used = |tab: &&Tab| !tab.is_blank();
        self.session.active = self.tabs[..self.active].iter().filter(is_used).count();
        let tabs = self.tabs.iter().filter(is_used);
        self.session.tabs = tabs.map(Tab::to_saved).collect();
        if self.session == self.saved_session {
            return;
        }
        self.saved_session = self.session.clone();
        if let Err(error) = self.local.save(SESSION_FILE, &self.session) {
            self.toasts
                .error(format!("Could not save the session: {error}"));
        }
    }

    fn save_basics(&mut self) {
        if self.saved_basics.as_ref() == Some(&self.basics) {
            return;
        }
        // Remembered even if this fails, so that the message does not repeat all the time.
        self.saved_basics = Some(self.basics.clone());
        if let Err(error) = self.local.save_plain(PREFERENCES_FILE, &self.basics) {
            self.toasts
                .error(format!("Could not save the preferences: {error}"));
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
        let first = self.workspace.entries.first();
        let collection = self
            .tabs
            .get(self.active)
            .and_then(Tab::root)
            .or(first.map(|entry| entry.root.as_path()))
            .map(Path::to_owned);
        self.tabs.push(Tab {
            collection,
            ..Tab::new(self.next_tab, Request::default())
        });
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

    /// Tabs with changes stay open until the user answers one question for all of them.
    fn close_others(&mut self, id: u64) {
        self.select(id);
        let others = self.tabs.iter().filter(|tab| tab.id != id);
        let (changed, unchanged): (Vec<_>, Vec<_>) = others.partition(|tab| tab.is_changed());
        let ids = |tabs: Vec<&Tab>| tabs.into_iter().map(|tab| tab.id).collect::<Vec<_>>();
        let (changed, unchanged) = (ids(changed), ids(unchanged));
        for id in unchanged {
            self.close(id);
        }
        if !changed.is_empty() {
            self.modal = Some(Modal::CloseOthers { tabs: changed });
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

    /// Puts new connections into the history, without their messages.
    fn record_connections(&mut self) {
        for index in 0..self.tabs.len() {
            let ResponseState::Socket(view) = &mut self.tabs[index].response else {
                continue;
            };
            let result = {
                let log = view.socket.log();
                match (&log.state, &log.handshake) {
                    (_, Some(handshake)) => Ok(handshake.clone()),
                    (State::Failed(error), _) => Err(error.clone()),
                    _ => continue,
                }
            };
            if !std::mem::replace(&mut view.is_recorded, true) {
                self.record(index, result.as_deref().map_err(String::as_str));
                self.save_cookies();
            }
        }
    }

    /// The tab that waits for the answer to this send.
    fn waiting_view(&mut self, id: SendId) -> Option<&mut SentView> {
        let index = self.waiting_tab(id)?;
        self.tabs[index].sent_view.as_deref_mut()
    }

    fn waiting_tab(&self, id: SendId) -> Option<usize> {
        self.tabs.iter().position(|tab| {
            matches!(tab.response, ResponseState::Loading { id: current, .. } if current == id)
        })
    }

    fn receive_responses(&mut self, ui: &Ui) {
        self.record_connections();
        while let Some(event) = self.engine.poll() {
            self.save_cookies();
            match event {
                http::Event::Sending { id, request } => {
                    if let Some(view) = self.waiting_view(id) {
                        view.sent.sending(request);
                    }
                }
                http::Event::Answered { id, status } => {
                    if let Some(view) = self.waiting_view(id) {
                        view.sent.answered(status);
                    }
                }
                http::Event::Streaming { id, stream } => {
                    if let Some(index) = self.waiting_tab(id) {
                        self.record(index, Ok(&stream.response));
                        let rules = self.tabs[index].request.captures.clone();
                        let captured = self.capture(index, &rules, &stream.response);
                        let view = StreamView::new(*stream, captured);
                        self.tabs[index].response = ResponseState::Stream(Box::new(view));
                    }
                }
                http::Event::Finished { id, result } => {
                    if let Some(index) = self.waiting_tab(id) {
                        if let Some(view) = &mut self.tabs[index].sent_view {
                            // The result is more important now.
                            view.is_open = false;
                        }
                        self.record(index, result.as_deref().map_err(String::as_str));
                        self.tabs[index].response = match result {
                            Ok(response) => {
                                let rules = self.tabs[index].request.captures.clone();
                                let captured = self.capture(index, &rules, &response);
                                let sent = self.tabs[index].sent.as_ref();
                                let mut shown = Shown::new(*response, sent);
                                shown.captured = captured;
                                shown.is_token_refused =
                                    shown.response.status == 401 && self.tabs[index].sent_token;
                                ResponseState::Done(Box::new(shown))
                            }
                            Err(error) => ResponseState::Failed(error),
                        };
                    }
                }
                http::Event::LoginStarted { id, url } => self.login_started(ui, id, &url),
                http::Event::TokenReceived { id, result } => self.token_received(id, result),
                http::Event::TokensChanged => self.save_tokens(),
                http::Event::UpdatesChecked { id, result } => self.finish_check(id, result),
                http::Event::Downloaded { id, result } => {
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
                Purpose::Import => self.import(&path),
                Purpose::Export {
                    root,
                    path: item,
                    name,
                    options,
                } => self.export(ui.ctx(), &root, &item, &name, options, &path),
                Purpose::ExportSecrets { root, password } => {
                    self.export_secrets(ui.ctx(), &root, password, path);
                }
                Purpose::ImportSecrets(root) => self.import_secrets(root, &path),
                Purpose::Certificate(kind) => {
                    if let Some(settings) = &mut self.settings {
                        settings.certificates.set_file(kind, &path);
                    }
                }
                Purpose::CollectionsFolder => {
                    if let Some(window) = &mut self.folder_window {
                        window.folder = path.display().to_string();
                        window.error = None;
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
                Ok(request) => {
                    let jar = context.cookies.as_ref();
                    tab.download = Some(self.engine.download(request, jar, path));
                }
                Err(state) => {
                    tab.response = state;
                    tab.sent_view = None;
                }
            },
            _ => {}
        }
    }

    fn save_body(&mut self, index: usize, path: &Path) {
        let result = match &self.tabs[index].response {
            ResponseState::Done(shown) => {
                std::fs::write(path, shown.response.body.bytes.as_slice())
            }
            ResponseState::Stream(view) => std::fs::write(path, view.stream.text()),
            _ => return,
        };
        match result {
            Ok(()) => self.toasts.info(format!("Saved to {}", path.display())),
            Err(error) => self
                .toasts
                .error(format!("Could not write {}: {error}", path.display())),
        }
    }

    /// The next file dialog is not shown and gets this path. For tests.
    pub fn answer_dialog_with(&mut self, path: PathBuf) {
        self.dialogs.answer_next_with(path);
    }

    pub fn request_mut(&mut self) -> &mut Request {
        &mut self.tabs[self.active].request
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // On macOS, egui only learns this when the window is created.
        if cfg!(target_os = "macos") {
            self.window.is_maximized = frame.winit_window().map(|window| window.is_maximized());
        }
        App::ui(self, ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_session();
    }
}
