//! Questions that must be answered before going on.

use std::path::{Path, PathBuf};

use askpad_core::{bundle::Encrypted, export::Format, import::curl, oauth::Server, storage::Node};
use eframe::egui::{
    self, Align, Button, ComboBox, Context, Frame, Id, Key, Layout, Margin, RichText, TextEdit, Ui,
};

use crate::{
    password::{self, Password, new_password_problem},
    theme,
    workspace::Workspace,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modal {
    Export {
        root: PathBuf,
        /// Empty for the whole collection.
        path: PathBuf,
        name: String,
        options: ExportOptions,
    },
    /// The second question before secrets are written without encryption.
    ExportReadable {
        root: PathBuf,
        path: PathBuf,
        name: String,
        options: ExportOptions,
    },
    Imported(Summary),
    /// Opens an export that has secrets.
    ImportPassword {
        name: String,
        file: Encrypted,
        password: Password,
        error: Option<String>,
        is_running: bool,
    },
    ImportCurl {
        text: String,
    },
    NewCollection {
        name: String,
        /// Only for showing it.
        folder: String,
    },
    RenameCollection {
        root: PathBuf,
        name: String,
    },
    NewRequest {
        root: PathBuf,
        folder: PathBuf,
        name: String,
    },
    NewFolder {
        root: PathBuf,
        folder: PathBuf,
        name: String,
    },
    Rename {
        root: PathBuf,
        path: PathBuf,
        name: String,
    },
    /// Chooses where a request that is not in a collection is saved.
    SaveAs {
        tab: u64,
        name: String,
        target: Option<(PathBuf, PathBuf)>,
        close: bool,
    },
    CloseChanged {
        tab: u64,
        name: String,
    },
    DeleteCollection(CollectionToDelete),
    /// The changed tabs that are left after all others were closed.
    CloseOthers {
        tabs: Vec<u64>,
    },
    /// Tabs with changes would be lost, since drafts are locked.
    QuitLocked {
        changed: usize,
    },
    /// A login would go to servers that the user has not confirmed.
    TokenServers {
        tab: u64,
        servers: Vec<Server>,
        next: NextStep,
    },
    /// Adds a rule that takes a value from the response.
    UseAsVariable {
        tab: u64,
        path: String,
        name: String,
        /// The variables that rules fill already, and what they take.
        rules: Vec<(String, String)>,
    },
    /// The file was changed by another program since it was opened.
    Conflict {
        tab: u64,
        name: String,
        close: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionToDelete {
    pub root: PathBuf,
    pub name: String,
    pub requests: usize,
    pub environments: usize,
    /// Open requests with changes that are not saved.
    pub changed: usize,
    pub has_secrets: bool,
    /// Whether the next push deletes it for others too.
    pub is_shared: bool,
}

/// What goes on after the servers are confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextStep {
    Send { force: bool },
    GetToken,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOptions {
    pub format: Format,
    pub has_secrets: bool,
    /// Asked for again each time.
    pub with_secrets: bool,
    /// Whether the secrets are written without encryption.
    pub is_readable: bool,
    pub password: Password,
    pub repeated: Password,
}

impl ExportOptions {
    pub fn new(has_secrets: bool) -> Self {
        Self {
            format: Format::Askpad,
            has_secrets,
            with_secrets: false,
            is_readable: false,
            password: Password::default(),
            repeated: Password::default(),
        }
    }

    /// Files for other programs never have secrets.
    pub fn includes_secrets(&self) -> bool {
        self.has_secrets && self.with_secrets && self.format == Format::Askpad
    }

    pub fn is_encrypted(&self) -> bool {
        self.includes_secrets() && !self.is_readable
    }

    fn is_complete(&self) -> bool {
        !self.is_encrypted() || new_password_problem(&self.password, &self.repeated).is_none()
    }
}

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub collection: String,
    pub requests: usize,
    pub environments: usize,
    /// Files that the requests would send.
    pub files: Vec<String>,
    /// What could not be taken over.
    pub notes: Vec<String>,
}

pub enum Outcome {
    Confirmed(Modal),
    /// The second choice, such as closing without saving.
    Discarded(Modal),
}

impl Modal {
    fn title(&self) -> &'static str {
        match self {
            Self::Export { .. } => "Export",
            Self::ExportReadable { .. } => "Export without encryption?",
            Self::Imported(_) => "Import finished",
            Self::ImportPassword { .. } => "Encrypted file",
            Self::ImportCurl { .. } => "Paste a curl command",
            Self::NewCollection { .. } => "New collection",
            Self::RenameCollection { .. } => "Rename collection",
            Self::NewRequest { .. } => "New request",
            Self::NewFolder { .. } => "New folder",
            Self::Rename { .. } => "Rename",
            Self::SaveAs { .. } => "Save request",
            Self::CloseChanged { .. } | Self::CloseOthers { .. } | Self::QuitLocked { .. } => {
                "Unsaved changes"
            }
            Self::Conflict { .. } => "Changed on disk",
            Self::DeleteCollection(_) => "Delete collection?",
            Self::TokenServers { .. } => "Not sent yet",
            Self::UseAsVariable { .. } => "Use as variable",
        }
    }

    fn confirm_label(&self) -> &'static str {
        match self {
            Self::NewCollection { .. } | Self::NewRequest { .. } | Self::NewFolder { .. } => {
                "Create"
            }
            Self::Rename { .. } | Self::RenameCollection { .. } => "Rename",
            Self::ImportCurl { .. } | Self::ImportPassword { .. } => "Import",
            Self::Export { options, .. } if options.includes_secrets() && options.is_readable => {
                "Continue"
            }
            Self::Export { .. } => "Choose file…",
            Self::ExportReadable { .. } => "Export without encryption",
            Self::Imported(_) => "OK",
            Self::SaveAs { .. } | Self::CloseChanged { .. } => "Save",
            Self::CloseOthers { tabs } if tabs.len() == 1 => "Keep it open",
            Self::CloseOthers { .. } => "Keep them open",
            Self::Conflict { .. } => "Keep mine",
            Self::DeleteCollection(_) => "Delete collection",
            Self::QuitLocked { .. } => "Quit without saving",
            Self::TokenServers { servers, .. } if servers.len() > 1 => "Allow these servers",
            Self::TokenServers { .. } => "Allow this server",
            Self::UseAsVariable { .. } if self.replaced_rule().is_some() => "Replace rule",
            Self::UseAsVariable { .. } => "Add rule",
        }
    }

    /// What the rule takes that would be replaced.
    fn replaced_rule(&self) -> Option<&str> {
        let Self::UseAsVariable { name, rules, .. } = self else {
            return None;
        };
        let known = rules.iter().find(|(known, _)| known == name.trim());
        known.map(|(_, source)| source.as_str())
    }

    fn name_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::NewCollection { name, .. }
            | Self::RenameCollection { name, .. }
            | Self::NewRequest { name, .. }
            | Self::NewFolder { name, .. }
            | Self::Rename { name, .. }
            | Self::SaveAs { name, .. }
            | Self::UseAsVariable { name, .. } => Some(name),
            Self::Export { .. }
            | Self::ExportReadable { .. }
            | Self::Imported(_)
            | Self::ImportPassword { .. }
            | Self::ImportCurl { .. }
            | Self::CloseChanged { .. }
            | Self::CloseOthers { .. }
            | Self::QuitLocked { .. }
            | Self::TokenServers { .. }
            | Self::DeleteCollection(_)
            | Self::Conflict { .. } => None,
        }
    }

    fn is_complete(&mut self) -> bool {
        let has_target = !matches!(self, Self::SaveAs { target: None, .. });
        let has_name = self.name_mut().is_none_or(|name| !name.trim().is_empty());
        let has_command = !matches!(self, Self::ImportCurl { text } if !curl::is_curl(text));
        let has_password = match self {
            Self::Export { options, .. } => options.is_complete(),
            Self::ImportPassword {
                password,
                is_running,
                ..
            } => !*is_running && !password.as_str().is_empty(),
            _ => true,
        };
        has_target && has_name && has_command && has_password
    }
}

/// Shows the open modal. Clears it when it is answered or canceled.
pub fn show(ctx: &Context, modal: &mut Option<Modal>, workspace: &Workspace) -> Option<Outcome> {
    let current = modal.as_mut()?;
    let mut canceled = false;
    let mut confirmed = false;
    let mut discarded = false;
    let mut submitted = false;
    let id = Id::unique("modal");
    let response = egui::Modal::new(id).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.heading(current.title());
        ui.add_space(6.0);
        if let Modal::CloseChanged { name, .. } = current {
            ui.label(format!("\"{name}\" has changes that are not saved."));
        }
        if let Modal::CloseOthers { tabs } = current {
            let requests = count(tabs.len(), "request");
            let verb = if tabs.len() == 1 { "has" } else { "have" };
            ui.label(format!("{requests} {verb} changes that are not saved."));
        }
        if let Modal::QuitLocked { changed } = current {
            let requests = count(*changed, "open request");
            ui.label(format!(
                "{requests} with changes that are not saved. \
                 Drafts cannot be kept while your secrets are locked."
            ));
        }
        if let Modal::Conflict { name, .. } = current {
            ui.label(format!(
                "Another program changed \"{name}\" while you were editing it. \
                 Which version do you want?"
            ));
        }
        if let Some(name) = current.name_mut() {
            submitted |= name_field(ui, name);
        }
        if let Some(source) = current.replaced_rule() {
            ui.colored_label(
                theme::warning(ui.visuals().dark_mode),
                format!("Replaces the rule that takes {source}"),
            );
        }
        match current {
            Modal::UseAsVariable { path, .. } => {
                ui.add(egui::Label::new(RichText::new(&*path).monospace()).truncate());
                ui.weak(
                    "Every successful response puts its value into this variable. \
                     The value is secret and stays on this computer.",
                );
            }
            Modal::NewCollection { folder, .. } => {
                ui.weak(format!("Gets its own folder in {folder}"));
            }
            Modal::ImportCurl { text } => {
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        ui.add(
                            TextEdit::multiline(text)
                                .code_editor()
                                .hint_text("curl https://api.example.com/users")
                                .desired_rows(8)
                                .desired_width(f32::INFINITY),
                        )
                        .accessible_name("Command");
                    });
            }
            Modal::Export { name, options, .. } => export_options(ui, name, options),
            Modal::ExportReadable { name, .. } => {
                ui.label(format!("The file will have the secrets of \"{name}\"."));
                readable_warning(ui);
            }
            Modal::Imported(summary) => import_summary(ui, summary),
            Modal::ImportPassword {
                name,
                password,
                error,
                is_running,
                ..
            } => {
                ui.label(format!("\"{name}\" contains secrets and has a password."));
                ui.add_enabled_ui(!*is_running, |ui| {
                    submitted |= password::field(ui, password, "Password of the file", false);
                });
                if *is_running {
                    ui.weak("Please wait");
                }
                if let Some(error) = error {
                    ui.colored_label(theme::error(ui.visuals().dark_mode), error);
                }
            }
            Modal::SaveAs { target, .. } => target_field(ui, target, workspace),
            Modal::TokenServers { servers, .. } => token_servers(ui, servers),
            Modal::DeleteCollection(collection) => delete_collection(ui, collection),
            _ => {}
        }
        ui.add_space(10.0);
        // Centered buttons would keep the window as high as it was before.
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let label = RichText::new(current.confirm_label()).strong();
            let mut button = Button::new(label);
            // The highlighted button is always the safe choice.
            if !matches!(
                current,
                Modal::TokenServers { .. }
                    | Modal::ExportReadable { .. }
                    | Modal::DeleteCollection(_)
            ) {
                button = button.fill(ui.visuals().selection.bg_fill);
            }
            let is_complete = current.is_complete();
            confirmed = ui.add_enabled(is_complete, button).clicked() || (is_complete && submitted);
            if !matches!(current, Modal::Imported(_) | Modal::CloseOthers { .. }) {
                canceled = ui.button("Cancel").clicked();
            }
            let discard = match current {
                Modal::CloseChanged { .. } | Modal::CloseOthers { .. } => Some("Discard changes"),
                Modal::Conflict { .. } => Some("Load from disk"),
                Modal::QuitLocked { .. } => Some("Unlock secrets…"),
                _ => None,
            };
            if let Some(label) = discard {
                discarded = ui.button(label).clicked();
            }
        });
    });
    if confirmed || discarded {
        let answered = modal.take()?;
        return Some(if confirmed {
            Outcome::Confirmed(answered)
        } else {
            Outcome::Discarded(answered)
        });
    }
    if canceled || response.should_close() {
        *modal = None;
    }
    None
}

fn delete_collection(ui: &mut Ui, collection: &CollectionToDelete) {
    let requests = count(collection.requests, "request");
    let environments = count(collection.environments, "environment");
    ui.label(format!(
        "\"{}\" has {requests} and {environments}. Its files are deleted from {}.",
        collection.name,
        collection.root.display()
    ));
    if collection.changed > 0 {
        let changed = count(collection.changed, "open request");
        let verb = if collection.changed == 1 {
            "has changes that are not saved. It stays open as a draft."
        } else {
            "have changes that are not saved. They stay open as drafts."
        };
        ui.add_space(4.0);
        ui.label(format!("{changed} {verb}"));
    }
    if collection.is_shared {
        ui.add_space(4.0);
        ui.colored_label(
            theme::warning(ui.visuals().dark_mode),
            "The next push also deletes it for everybody who shares your collections.",
        );
    }
    ui.add_space(4.0);
    ui.weak("You can restore it later under \"⚙\", \"Deleted items…\".");
    if collection.has_secrets {
        ui.colored_label(
            theme::warning(ui.visuals().dark_mode),
            "The values of its secrets are deleted for good. To keep them, export the \
             collection with its secrets first.",
        );
    }
}

fn token_servers(ui: &mut Ui, servers: &[Server]) {
    ui.label("To get an access token, askpad would send your login to:");
    ui.add_space(4.0);
    for server in servers {
        ui.monospace(&server.origin);
    }
    ui.add_space(4.0);
    if servers.iter().any(|server| !server.is_encrypted) {
        ui.colored_label(
            theme::warning(ui.visuals().dark_mode),
            "http:// is not encrypted. Others on the network can read the client secret and \
             the token.",
        );
    }
    ui.weak(
        "askpad asks once for each server of a collection, because others who share it can \
         change the address.",
    );
}

fn export_options(ui: &mut Ui, name: &str, options: &mut ExportOptions) {
    ui.weak(format!("\"{name}\" becomes one JSON file."));
    ui.add_space(8.0);
    ui.strong("Format");
    ui.radio_value(&mut options.format, Format::Askpad, "For askpad");
    below_choice(ui, |ui| ui.weak("Contains everything"));
    ui.radio_value(&mut options.format, Format::Postman, "For Postman");
    below_choice(ui, |ui| {
        ui.weak(
            "Collection v2.1, which most other API clients can read too. \
             Every environment gets a file of its own.",
        )
    });
    if !options.has_secrets {
        return;
    }
    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);
    ui.strong("Secrets");
    if options.format == Format::Postman {
        ui.weak("The values of secrets are left out.");
        return;
    }
    ui.checkbox(&mut options.with_secrets, "Include the values of secrets");
    if options.with_secrets {
        below_choice(ui, |ui| {
            Frame::group(ui.style())
                .inner_margin(10)
                .show(ui, |ui| protection_of_export(ui, options));
        });
    }
}

fn protection_of_export(ui: &mut Ui, options: &mut ExportOptions) {
    ui.radio_value(&mut options.is_readable, false, "Encrypted with a password");
    if !options.is_readable {
        below_choice(ui, |ui| {
            ui.weak("askpad asks for the password during the import.");
            password::field(ui, &mut options.password, "Password for the file", false);
            password::field(ui, &mut options.repeated, "Repeat the password", false);
            if !options.password.as_str().is_empty()
                && let Some(problem) = new_password_problem(&options.password, &options.repeated)
            {
                ui.weak(problem);
            }
            ui.colored_label(
                theme::warning(ui.visuals().dark_mode),
                "Everyone who has the file and this password can read your secrets. \
                 Do not send them together. Without the password, nobody can open the file.",
            );
        });
    }
    ui.separator();
    ui.radio_value(&mut options.is_readable, true, "Not encrypted");
    if options.is_readable {
        below_choice(ui, readable_warning);
    }
}

/// Lines up with the text of a radio button or a checkbox.
fn below_choice<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    let left = ui.spacing().icon_width + ui.spacing().icon_spacing;
    Frame::new()
        .inner_margin(Margin {
            left: left.round() as i8,
            ..Margin::ZERO
        })
        .show(ui, add_contents)
        .inner
}

fn readable_warning(ui: &mut Ui) {
    ui.colored_label(
        theme::warning(ui.visuals().dark_mode),
        "Everyone who can read the file can read your secrets. askpad does not protect \
         this file: from now on, you are responsible for it.",
    );
}

pub fn count(count: usize, name: &str) -> String {
    let end = if count == 1 { "" } else { "s" };
    format!("{count} {name}{end}")
}

fn import_summary(ui: &mut Ui, summary: &Summary) {
    let requests = count(summary.requests, "request");
    let environments = count(summary.environments, "environment");
    ui.label(format!(
        "Added {requests} and {environments} to \"{}\".",
        summary.collection
    ));
    let mut list = |title: &str, lines: &[String]| {
        if lines.is_empty() {
            return;
        }
        ui.add_space(8.0);
        ui.strong(title);
        egui::ScrollArea::vertical()
            .id_salt(title)
            .max_height(180.0)
            .show(ui, |ui| {
                for line in lines {
                    ui.label(format!("• {line}"));
                }
            });
    };
    list("Not taken over", &summary.notes);
    list("Files that these requests send", &summary.files);
    if !summary.files.is_empty() {
        ui.weak("You are asked before one of them is sent for the first time.");
    }
}

fn was_submitted(ui: &Ui, field: &egui::Response) -> bool {
    field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter))
}

/// Returns whether Enter was pressed.
fn name_field(ui: &mut Ui, name: &mut String) -> bool {
    let response = ui
        .add(
            TextEdit::singleline(name)
                .hint_text("Name")
                .desired_width(f32::INFINITY)
                .margin(egui::Margin::symmetric(7, 5)),
        )
        .accessible_name("Name");
    let id = ui.scope_id().with("focused");
    let frame = ui.ctx().cumulative_frame_nr();
    let last = ui.data(|data| data.get_temp::<u64>(id));
    let is_new = last.is_none_or(|last| last + 1 < frame);
    ui.data_mut(|data| data.insert_temp(id, frame));
    if is_new {
        response.request_focus();
        let end = egui::text::CCursor::new(name.chars().count());
        let mut state = TextEdit::load_state(ui.ctx(), response.id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                end,
            )));
        state.store(ui.ctx(), response.id);
    }
    was_submitted(ui, &response)
}

fn target_field(ui: &mut Ui, target: &mut Option<(PathBuf, PathBuf)>, workspace: &Workspace) {
    let label = |root: &Path, folder: &Path| {
        let Some(store) = workspace.store(root) else {
            return String::new();
        };
        let mut label = store.collection().name.clone();
        let mut folders: Vec<_> = folder.ancestors().collect();
        folders.reverse();
        for folder in folders {
            if let Some(node) = store.node(folder) {
                label.push_str(" / ");
                label.push_str(node.name());
            }
        }
        label
    };
    ui.label("Save in");
    let selected = target
        .as_ref()
        .map_or("Choose a collection".into(), |(root, folder)| {
            label(root, folder)
        });
    ComboBox::from_id_salt("target")
        .width(ui.available_width())
        .height(300.0)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for entry in &workspace.entries {
                let Ok(store) = &entry.store else { continue };
                let mut folders = vec![PathBuf::new()];
                collect_folders(store.nodes(), &mut folders);
                for folder in folders {
                    let text = label(&entry.root, &folder);
                    let choice = Some((entry.root.clone(), folder));
                    ui.selectable_value(target, choice, text);
                }
            }
        })
        .response
        .accessible_name("Save in");
}

fn collect_folders(nodes: &[Node], folders: &mut Vec<PathBuf>) {
    for node in nodes {
        if let Node::Folder {
            path,
            folder,
            children,
        } = node
        {
            if folder.is_ok() {
                folders.push(path.clone());
            }
            collect_folders(children, folders);
        }
    }
}
