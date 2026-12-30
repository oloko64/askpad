//! Import and export.

use std::{
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, TryRecvError, channel},
};

use askpad_core::{
    bundle::{Bundle, Converted, EXTENSION, Item},
    export::{Exported, Format, write, write_encrypted},
    import::{self, Import},
    secrets::Secrets,
    storage::{COLLECTION_FILE, Node, slug},
    vault,
};
use eframe::egui::{Context, Ui};

use super::{App, Purpose};
use crate::{
    modals::{ExportOptions, Modal, Summary},
    password::Password,
    tab::Tab,
    workspace::Entry,
};

/// Work with a password, which is slow on purpose.
pub(super) enum Transfer {
    Export {
        target: PathBuf,
        result: Receiver<Result<Exported, vault::Error>>,
    },
    Import(Receiver<Result<Bundle, vault::Error>>),
    ExportSecrets {
        target: PathBuf,
        count: usize,
        /// What was left out.
        notes: Vec<String>,
        result: Receiver<Result<(), vault::Error>>,
    },
    ImportSecrets(Receiver<Result<Secrets, vault::Error>>),
}

pub(super) fn on_thread<T: Send + 'static>(
    ctx: &Context,
    work: impl FnOnce() -> T + Send + 'static,
) -> Receiver<T> {
    let (sender, receiver) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        if sender.send(work()).is_ok() {
            ctx.request_repaint();
        }
    });
    receiver
}

/// `None` while it is running.
fn finished<T>(receiver: &Receiver<Result<T, vault::Error>>) -> Option<Result<T, vault::Error>> {
    match receiver.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => {
            Some(Err(vault::Error::Other("This did not work".into())))
        }
    }
}

impl App {
    /// Asks how to export a collection, or an item for a path that is not empty.
    pub(super) fn ask_to_export(&mut self, root: PathBuf, path: PathBuf) {
        let Some(store) = self.workspace.store(&root) else {
            return;
        };
        let name = match store.node(&path) {
            Some(node) => node.name().to_owned(),
            None => store.collection().name.clone(),
        };
        let has_secrets = if path.as_os_str().is_empty() {
            let environments = store.environments().iter();
            store.collection().variables.iter().any(|v| v.secret)
                || store.nodes().iter().any(Node::has_secrets)
                || environments
                    .filter_map(|file| file.environment.as_ref().ok())
                    .any(|environment| environment.value.variables.iter().any(|v| v.secret))
        } else {
            store.node(&path).is_some_and(Node::has_secrets)
        };
        self.modal = Some(Modal::Export {
            root,
            path,
            name,
            options: ExportOptions::new(has_secrets && !self.local.is_locked()),
        });
    }

    pub(super) fn choose_export_file(
        &mut self,
        ui: &Ui,
        root: PathBuf,
        path: PathBuf,
        name: String,
        options: ExportOptions,
    ) {
        let extension = match options.format {
            Format::Askpad => EXTENSION,
            Format::Postman => "postman_collection.json",
        };
        let file = format!("{}.{extension}", slug(&name));
        let purpose = Purpose::Export {
            root,
            path,
            name,
            options,
        };
        self.dialogs.save_file(ui.ctx(), purpose, &file);
    }

    pub(super) fn export(
        &mut self,
        ctx: &Context,
        root: &Path,
        path: &Path,
        name: &str,
        options: ExportOptions,
        target: &Path,
    ) {
        let Some(entry) = self.workspace.entry(root) else {
            return;
        };
        let Ok(store) = &entry.store else { return };
        let is_encrypted = options.is_encrypted();
        let converted = Bundle::collect(store, &entry.state, path, is_encrypted);
        if is_encrypted {
            let to = target.to_owned();
            self.transfers.push(Transfer::Export {
                target: to.clone(),
                result: on_thread(ctx, move || {
                    write_encrypted(converted, options.password.as_str(), &to)
                }),
            });
            return;
        }
        let result = write(converted, name, options.format, target);
        self.exported(target, result.map_err(|error| error.to_string()));
    }

    fn exported(&mut self, target: &Path, result: Result<Exported, String>) {
        let target = target.display();
        let exported = match result {
            Ok(exported) => exported,
            Err(error) => {
                self.toasts
                    .error(format!("Could not write {target}: {error}"));
                return;
            }
        };
        self.toasts.info(match exported.environments {
            0 => format!("Exported to {target}"),
            1 => format!("Exported to {target} and an environment file"),
            n => format!("Exported to {target} and {n} environment files"),
        });
        for note in exported.notes {
            self.toasts.error(format!("Left out: {note}"));
        }
    }

    /// Imports a file or a folder. A collection of askpad is opened where it is.
    pub fn import(&mut self, path: &Path) {
        if path.join(COLLECTION_FILE).is_file() {
            self.open_collection(path);
            return;
        }
        if self.needs_password() {
            return;
        }
        match import::read_path(path) {
            Ok(Import::Ready(converted)) => self.add_import(converted),
            Ok(Import::Encrypted(file)) => {
                let name = path.file_name().unwrap_or_default();
                self.modal = Some(Modal::ImportPassword {
                    name: name.to_string_lossy().into_owned(),
                    file,
                    secrets_for: None,
                    password: Password::default(),
                    error: None,
                    is_running: false,
                });
            }
            Ok(Import::Secrets(_)) => self.toasts.long(
                "This file has only the secrets of a collection. Use \"Import secrets…\" in the \
                 menu of a collection",
                true,
            ),
            Err(error) => self.toasts.error(error),
        }
    }

    /// Opens an encrypted file. The window stays until that is done.
    pub(super) fn open_import(&mut self, ctx: &Context, mut modal: Modal) {
        if let Modal::ImportPassword {
            file,
            secrets_for,
            password,
            error,
            is_running,
            ..
        } = &mut modal
        {
            *error = None;
            *is_running = true;
            let (file, password) = (file.clone(), password.clone());
            // A file whose window was closed is not imported any more.
            self.transfers.retain(|transfer| {
                !matches!(transfer, Transfer::Import(_) | Transfer::ImportSecrets(_))
            });
            self.transfers.push(if secrets_for.is_some() {
                let open = move || file.open_secrets(password.as_str());
                Transfer::ImportSecrets(on_thread(ctx, open))
            } else {
                Transfer::Import(on_thread(ctx, move || file.open(password.as_str())))
            });
        }
        self.modal = Some(modal);
    }

    pub(super) fn receive_transfers(&mut self) {
        for transfer in std::mem::take(&mut self.transfers) {
            match &transfer {
                Transfer::Export { target, result } => match finished(result) {
                    Some(result) => {
                        self.exported(target, result.map_err(|error| error.to_string()));
                    }
                    None => self.transfers.push(transfer),
                },
                Transfer::Import(result) => match finished(result) {
                    Some(result) => {
                        if let Some((bundle, _)) = self.opened_import(result) {
                            self.add_import(Converted {
                                bundle,
                                notes: Vec::new(),
                            });
                        }
                    }
                    None => self.transfers.push(transfer),
                },
                Transfer::ExportSecrets {
                    target,
                    count,
                    notes,
                    result,
                } => match finished(result) {
                    Some(result) => {
                        let result = result.map_err(|error| error.to_string());
                        self.exported_secrets(target, *count, notes, result);
                    }
                    None => self.transfers.push(transfer),
                },
                Transfer::ImportSecrets(result) => match finished(result) {
                    Some(result) => {
                        if let Some((secrets, Some(root))) = self.opened_import(result) {
                            self.ask_to_import_secrets(root, secrets, None);
                        }
                    }
                    None => self.transfers.push(transfer),
                },
            }
        }
    }

    /// Returns the content of a file, and the collection that gets its secrets. `None` if
    /// the window was closed or the file did not open, which the window then says.
    fn opened_import<T>(
        &mut self,
        result: Result<T, vault::Error>,
    ) -> Option<(T, Option<PathBuf>)> {
        let Some(Modal::ImportPassword {
            secrets_for,
            error,
            is_running,
            ..
        }) = &mut self.modal
        else {
            return None;
        };
        if !*is_running {
            return None;
        }
        match result {
            Ok(content) => {
                let root = secrets_for.take();
                self.modal = None;
                (!self.needs_password()).then_some((content, root))
            }
            Err(problem) => {
                *is_running = false;
                *error = Some(problem.to_string());
                None
            }
        }
    }

    fn add_import(&mut self, converted: Converted) {
        let Converted { bundle, notes } = converted;
        let mut summary = Summary {
            requests: bundle.count_requests(),
            environments: bundle.environments.len(),
            files: bundle.files().into_iter().collect(),
            notes,
            ..Summary::default()
        };
        let target = self
            .tab()
            .root()
            .or(self.workspace.entries.first().map(|e| e.root.as_path()))
            .map(Path::to_owned)
            .filter(|_| bundle.collection.is_none());
        let result = match target {
            Some(root) => self.add_to_collection(&root, bundle),
            None => self.create_from(bundle),
        };
        match result {
            Ok(name) => {
                summary.collection = name;
                self.modal = Some(Modal::Imported(summary));
            }
            Err(error) => self.toasts.error(format!("Could not import: {error}")),
        }
    }

    fn add_to_collection(&mut self, root: &Path, bundle: Bundle) -> Result<String, String> {
        let entry = self
            .workspace
            .entry_mut(root)
            .ok_or("The collection is not open")?;
        let store = entry.store.as_mut().map_err(|error| error.to_string())?;
        // A single request is what the user wants to see next.
        let is_single = matches!(bundle.items[..], [Item::Request(_)]);
        let old: Vec<_> = store.nodes().iter().map(|n| n.path().to_owned()).collect();
        bundle
            .add_to(store, &mut entry.state, Path::new(""))
            .map_err(|error| error.to_string())?;
        entry.is_open = true;
        let name = store.collection().name.clone();
        let last = store.nodes().last().map(|node| node.path().to_owned());
        let paths = store.nodes().iter().map(|node| node.path().to_owned());
        let new: Vec<_> = paths.filter(|path| !old.contains(path)).collect();
        self.workspace.sort();
        self.save_state(root);
        for path in new {
            self.forget_history(root, &path);
        }
        if let Some(path) = last.filter(|_| is_single) {
            self.open(root.to_owned(), path);
        }
        Ok(name)
    }

    fn create_from(&mut self, bundle: Bundle) -> Result<String, String> {
        let (store, state) = bundle
            .create(&self.basics.collections_dir)
            .map_err(|error| error.to_string())?;
        let root = store.root().to_owned();
        let name = store.collection().name.clone();
        let is_first = self.workspace.entries.is_empty();
        self.workspace
            .open(&root, &self.local)
            .map_err(|error| error.to_string())?;
        if let Some(Entry { state: current, .. }) = self.workspace.entry_mut(&root) {
            *current = state;
        }
        self.save_state(&root);
        if is_first && self.tab().is_blank() {
            let id = self.tab().id;
            self.tabs[self.active] = Tab {
                collection: Some(root),
                ..Tab::new(id, askpad_core::model::Request::default())
            };
        }
        self.save_session();
        Ok(name)
    }

    /// The files of an imported collection may be sent after the user agreed once.
    pub(super) fn confirm_files(&mut self, index: usize) {
        let tab = &self.tabs[index];
        let Some(root) = tab.root().map(Path::to_owned) else {
            return;
        };
        let files: Vec<_> = askpad_core::bundle::files_of(&tab.request)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let Some(entry) = self.workspace.entry_mut(&root) else {
            return;
        };
        let before = entry.state.unconfirmed_files.len();
        for file in files {
            entry.state.unconfirmed_files.remove(&file);
        }
        if entry.state.unconfirmed_files.len() != before {
            self.save_state(&root);
        }
    }
}
