//! Export and import of only the secrets of a collection.

use std::path::{Path, PathBuf};

use askpad_core::{
    import::{self, Import},
    secrets::{Changes, SECRETS_EXTENSION, Secrets, SecretsFile},
    storage::slug,
};
use eframe::egui::{Context, Ui};

use super::{
    App, Purpose,
    transfer::{Transfer, on_thread},
};
use crate::{
    modals::{Modal, SecretsImport, SecretsOptions, count},
    password::Password,
};

impl App {
    pub(super) fn ask_to_export_secrets(&mut self, root: PathBuf) {
        if self.needs_password() {
            return;
        }
        let Some((secrets, _)) = self.collect_secrets(&root) else {
            return;
        };
        let name = secrets.collection.clone();
        match secrets.count() {
            0 => self.toasts.info(format!("\"{name}\" has no secrets")),
            count => {
                self.modal = Some(Modal::ExportSecrets {
                    root,
                    name,
                    count,
                    options: SecretsOptions::default(),
                });
            }
        }
    }

    fn collect_secrets(&self, root: &Path) -> Option<(Secrets, Vec<String>)> {
        let entry = self.workspace.entry(root)?;
        let store = entry.store.as_ref().ok()?;
        Some(Secrets::collect(store, &entry.state))
    }

    /// Without a password, the file is readable, which the user must have confirmed.
    pub(super) fn choose_secrets_file(
        &mut self,
        ui: &Ui,
        root: PathBuf,
        name: &str,
        password: Option<Password>,
    ) {
        let file = format!("{}.{SECRETS_EXTENSION}", slug(name));
        let purpose = Purpose::ExportSecrets { root, password };
        self.dialogs.save_file(ui.ctx(), purpose, &file);
    }

    pub(super) fn export_secrets(
        &mut self,
        ctx: &Context,
        root: &Path,
        password: Option<Password>,
        target: PathBuf,
    ) {
        if self.needs_password() {
            return;
        }
        let Some((secrets, notes)) = self.collect_secrets(root) else {
            return;
        };
        let count = secrets.count();
        if let Some(password) = password {
            let to = target.clone();
            self.transfers.push(Transfer::ExportSecrets {
                target,
                count,
                notes,
                result: on_thread(ctx, move || secrets.write_encrypted(password.as_str(), &to)),
            });
            return;
        }
        let roots = self.workspace.entries.iter().map(|entry| &entry.root);
        let folders: Vec<_> = roots
            .chain([&self.basics.collections_dir])
            .cloned()
            .collect();
        let result = secrets.write_readable(&target, &folders);
        let is_written = result.is_ok();
        let result = result.map_err(|error| error.to_string());
        self.exported_secrets(&target, count, &notes, result);
        if is_written {
            self.toasts.long(
                "This file is not encrypted. Keep it safe, and delete it when you do not need \
                 it any more.",
                true,
            );
        }
    }

    pub(super) fn exported_secrets(
        &mut self,
        target: &Path,
        number: usize,
        notes: &[String],
        result: Result<(), String>,
    ) {
        let target = target.display();
        if let Err(error) = result {
            self.toasts
                .error(format!("Could not write {target}: {error}"));
            return;
        }
        let secrets = count(number, "secret");
        self.toasts.info(format!("Exported {secrets} to {target}"));
        for note in notes {
            self.toasts.error(format!("Left out: {note}"));
        }
    }

    pub(super) fn pick_secrets_file(&mut self, ui: &Ui, root: PathBuf) {
        if !self.needs_password() {
            self.dialogs
                .pick_file(ui.ctx(), Purpose::ImportSecrets(root));
        }
    }

    pub(super) fn import_secrets(&mut self, root: PathBuf, path: &Path) {
        if self.needs_password() {
            return;
        }
        let name = path.file_name().unwrap_or_default();
        let name = name.to_string_lossy().into_owned();
        match import::read_path(path) {
            Ok(Import::Secrets(SecretsFile::Readable(secrets))) => {
                self.ask_to_import_secrets(root, secrets, Some(name));
            }
            Ok(Import::Secrets(SecretsFile::Encrypted(file))) => {
                self.modal = Some(Modal::ImportPassword {
                    name,
                    file,
                    secrets_for: Some(root),
                    password: Password::default(),
                    error: None,
                    is_running: false,
                });
            }
            Ok(_) => self.toasts.error(format!(
                "\"{name}\" was not made with \"Export secrets…\". Use \"Import\" in the \"+\" \
                 menu for it"
            )),
            Err(error) => self.toasts.error(error),
        }
    }

    /// `readable` is the name of a file that is not encrypted.
    pub(super) fn ask_to_import_secrets(
        &mut self,
        root: PathBuf,
        secrets: Secrets,
        readable: Option<String>,
    ) {
        let Some(entry) = self.workspace.entry(&root) else {
            return;
        };
        let Ok(store) = &entry.store else { return };
        self.modal = Some(Modal::ImportSecrets(Box::new(SecretsImport {
            collection: store.collection().name.clone(),
            changes: secrets.compare(store, &entry.state),
            root,
            secrets,
            readable,
        })));
    }

    pub(super) fn store_secrets(&mut self, import: SecretsImport) {
        if self.needs_password() {
            return;
        }
        let Some(store) = self.workspace.store(&import.root).cloned() else {
            return;
        };
        let mut changes = Changes::default();
        let is_saved = self.change_state(&import.root, |state| {
            changes = import.secrets.add_to(&store, state);
        });
        if !is_saved {
            return;
        }
        self.refresh_secrets(&import.root);
        self.modal = Some(Modal::SecretsImported {
            collection: import.collection,
            count: changes.new + changes.replaced,
            readable: import.readable,
        });
    }

    /// Shows new values in the open requests. What the user typed since then stays.
    fn refresh_secrets(&mut self, root: &Path) {
        let Some(entry) = self.workspace.entry(root) else {
            return;
        };
        for tab in &mut self.tabs {
            let Some(source) = tab.source.as_ref().filter(|source| source.root == root) else {
                continue;
            };
            let saved = entry.state.load_request(&source.path, &tab.saved);
            for variable in tab.request.variables.iter_mut().filter(|v| v.secret) {
                let mut old = tab.saved.variables.iter().zip(&saved.variables);
                let is_same = |old: &askpad_core::model::Variable| {
                    old.name == variable.name && old.value == variable.value
                };
                if let Some((_, new)) = old.find(|(old, _)| is_same(old)) {
                    variable.value.clone_from(&new.value);
                }
            }
            tab.saved = saved;
        }
    }
}
