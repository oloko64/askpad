//! Connects the collections with what Git does.

use std::path::{Path, PathBuf};

use askpad_core::{
    state::{COLLECTION_SCOPE, environment_scope, file_name},
    sync::leaks::{Finding, Place},
};
use eframe::egui::{Context, Ui};

use super::App;
use crate::{
    settings::Settings,
    sync_panel::{Event, SyncPanel},
    sync_window::Outcome,
};

impl App {
    pub(super) fn poll_sync(&mut self, ctx: &Context) {
        if self.sync.folder() != self.basics.collections_dir {
            self.sync = SyncPanel::new(self.basics.collections_dir.clone());
        }
        match self.sync.poll(ctx) {
            Some(Event::Pulled) => {
                self.reload_collections();
                self.toasts.info("Pulled the new changes");
            }
            Some(Event::Pushed) => self.toasts.info("Pushed your changes"),
            Some(Event::Failed(error)) => self.toasts.error(error),
            None => {}
        }
    }

    pub(super) fn show_sync_bar(&mut self, ui: &mut Ui) {
        if self.sync.bar(ui)
            && let Err(error) = open_in_file_manager(&self.basics.collections_dir)
        {
            self.toasts
                .error(format!("Could not open the folder: {error}"));
        }
    }

    pub(super) fn show_sync_window(&mut self, ctx: &Context) {
        if !self.sync.has_window() {
            return;
        }
        let folder = &self.basics.collections_dir;
        let is_unsaved = |tab: &&crate::tab::Tab| {
            let source = tab.source.as_ref();
            source.is_some_and(|source| source.root.parent() == Some(folder)) && tab.is_changed()
        };
        let unsaved = self.tabs.iter().filter(is_unsaved).count();
        let is_locked = self.local.is_locked();
        match self.sync.show_window(ctx, unsaved, is_locked) {
            Some(Outcome::Open(finding)) => self.open_finding(&finding),
            Some(Outcome::MarkSecret(finding)) => {
                self.keep_secret(&finding);
                self.sync.review();
                ctx.request_repaint();
            }
            _ => {}
        }
    }

    /// Collections that the user closed are pushed as well, so they may have to be opened.
    fn collection_of(&mut self, finding: &Finding) -> Option<PathBuf> {
        let name = finding.path.split('/').next()?;
        let root = self.basics.collections_dir.join(name);
        if self.workspace.entry(&root).is_none() {
            self.open_collection(&root);
        }
        self.workspace.entry(&root).map(|entry| entry.root.clone())
    }

    fn open_finding(&mut self, finding: &Finding) {
        let Some(root) = self.collection_of(finding) else {
            return;
        };
        self.sync.close_window();
        if let Place::Request(path) = &finding.place {
            let path = PathBuf::from(path);
            self.workspace.reveal(&root, &path);
            self.open(root, path);
            return;
        }
        if let Place::Folder(path) = &finding.place {
            self.workspace.reveal(&root, Path::new(path));
            self.open_folder_settings(root, path.into());
            return;
        }
        let is_locked = self.local.is_locked();
        let entry = self.workspace.entry(&root);
        let settings = entry.and_then(|entry| Settings::new(entry, is_locked));
        self.settings = match &finding.place {
            Place::Variable {
                file: Some(file), ..
            } => settings.map(|settings| settings.show_environment(Some(file))),
            _ => settings,
        };
    }

    /// Moves the value of a variable out of the shared file.
    fn keep_secret(&mut self, finding: &Finding) {
        let Place::Variable { file, name } = &finding.place else {
            return;
        };
        let Some(root) = self.collection_of(finding) else {
            return;
        };
        self.reload(&root);
        let Some(entry) = self.workspace.entry_mut(&root) else {
            return;
        };
        let Ok(store) = &mut entry.store else { return };
        let (scope, variables) = match file {
            Some(file) => (
                environment_scope(file),
                store.environment(file).map(|found| found.variables.clone()),
            ),
            None => (
                COLLECTION_SCOPE.to_owned(),
                Some(store.collection().variables.clone()),
            ),
        };
        let Some(mut variables) = variables else {
            return;
        };
        let mut state = entry.state.clone();
        if !state.keep_secret(&scope, &mut variables, name) {
            self.toasts.error(format!(
                "There is more than one variable \"{name}\". Open the settings to change them"
            ));
            return;
        }
        // The value must be safe here before it leaves the file.
        if let Err(error) = self.local.save(&file_name(store.id()), &state) {
            self.toasts
                .error(format!("Could not save the values: {error}"));
            return;
        }
        entry.state = state;
        let changed = match file {
            Some(file) => store.update_environment(file, |found| found.variables = variables),
            None => store.update_collection(|collection| collection.variables = variables),
        };
        if let Err(error) = changed {
            self.toasts.error(error.to_string());
        }
    }
}

fn open_in_file_manager(folder: &Path) -> std::io::Result<()> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = std::process::Command::new(program).arg(folder).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}
