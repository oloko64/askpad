//! Import and export.

use std::{
    fs::File,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use askpad_core::{
    bundle::{Bundle, Converted, EXTENSION, Item},
    export::{postman_collection, postman_environments},
    import,
    storage::slug,
};
use eframe::egui::Ui;

use super::{App, Purpose};
use crate::{
    modals::{ExportOptions, Format, Modal, Summary},
    tab::Tab,
    workspace::Entry,
};

const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;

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
        let has_secrets = path.as_os_str().is_empty()
            && (store.collection().variables.iter().any(|v| v.secret)
                || store
                    .environments()
                    .iter()
                    .filter_map(|file| file.environment.as_ref().ok())
                    .any(|environment| environment.value.variables.iter().any(|v| v.secret)));
        self.modal = Some(Modal::Export {
            root,
            path,
            name,
            options: ExportOptions {
                format: Format::Askpad,
                has_secrets,
                with_secrets: false,
            },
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
        let converted = Bundle::collect(store, &entry.state, path, options.with_secrets);
        let (text, environments, notes) = match options.format {
            Format::Askpad => (converted.bundle.to_json(), Vec::new(), converted.notes),
            Format::Postman => {
                let environments = postman_environments(&converted.bundle);
                let (text, notes) = postman_collection(converted, name);
                (text, environments, notes)
            }
        };
        let written = std::fs::write(target, text).and_then(|()| {
            environments
                .iter()
                .try_for_each(|(name, text)| write_beside(target, name, text))
        });
        match written {
            Ok(()) => self.toasts.info(match environments.len() {
                0 => format!("Exported to {}", target.display()),
                1 => format!("Exported to {} and an environment file", target.display()),
                n => format!("Exported to {} and {n} environment files", target.display()),
            }),
            Err(error) => self
                .toasts
                .error(format!("Could not write {}: {error}", target.display())),
        }
        for note in notes {
            self.toasts.error(format!("Left out: {note}"));
        }
    }

    /// Imports a file, or opens a folder with a collection.
    pub fn import(&mut self, path: &Path) {
        if path.is_dir() {
            self.open_collection(path);
            return;
        }
        match read_file(path) {
            Ok(converted) => self.add_import(converted),
            Err(error) => self.toasts.error(error),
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
        bundle
            .add_to(store, &mut entry.state, Path::new(""))
            .map_err(|error| error.to_string())?;
        entry.is_open = true;
        let name = store.collection().name.clone();
        let last = store.nodes().last().map(|node| node.path().to_owned());
        self.save_state(root);
        if let Some(path) = last.filter(|_| is_single) {
            self.open(root.to_owned(), path);
        }
        Ok(name)
    }

    fn create_from(&mut self, bundle: Bundle) -> Result<String, String> {
        let (store, state) = bundle
            .create(&self.session.collections_dir)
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

/// Writes a file next to another one and never replaces an existing file, since
/// the user was not asked about it.
fn write_beside(target: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let mut number = 1;
    loop {
        let name = match number {
            1 => name.to_owned(),
            _ => name.replacen('.', &format!("-{number}."), 1),
        };
        match File::create_new(target.with_file_name(name)) {
            Ok(mut file) => return file.write_all(text.as_bytes()),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => number += 1,
            Err(error) => return Err(error),
        }
    }
}

fn read_file(path: &Path) -> Result<Converted, String> {
    let name = path.display();
    let describe = |error: std::io::Error| format!("Could not read {name}: {error}");
    if std::fs::metadata(path).map_err(describe)?.len() > MAX_FILE_BYTES {
        return Err(format!("{name} is too large to be a collection"));
    }
    let bytes = std::fs::read(path).map_err(describe)?;
    let text = String::from_utf8(bytes).map_err(|_| format!("{name} is not a text file"))?;
    import::read(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_beside_the_export_are_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("api.json");
        for text in ["one", "two"] {
            write_beside(&target, "dev.postman_environment.json", text).unwrap();
        }
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(read("dev.postman_environment.json"), "one");
        assert_eq!(read("dev-2.postman_environment.json"), "two");
    }
}
