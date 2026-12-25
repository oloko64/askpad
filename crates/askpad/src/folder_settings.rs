//! The window for the headers and the auth of a folder. Nothing changes until "Save" is
//! pressed.

use std::{path::PathBuf, sync::Arc};

use askpad_core::{
    model::{Auth, Folder, KeyValue},
    storage::{Inherited, Node, Store},
    variables::Scopes,
};
use eframe::egui::{self, Align, Button, Context, Id, Layout, RichText, ScrollArea};

use crate::{
    fields::{self, Secrets, table},
    request_panel::{auth_editor, auth_label},
    token_panel,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Headers,
    Auth,
}

pub struct FolderSettings {
    pub root: PathBuf,
    pub path: PathBuf,
    name: String,
    /// What the folder had when the window was opened.
    old: (Vec<KeyValue>, Auth),
    pub headers: Vec<KeyValue>,
    pub auth: Auth,
    inherited: String,
    scopes: Arc<Scopes>,
    section: Section,
}

impl FolderSettings {
    /// `None` if the folder cannot be read.
    pub fn new(root: PathBuf, path: PathBuf, store: &Store, scopes: Scopes) -> Option<Self> {
        let folder = read(store, &path)?;
        let inherited = store.settings_for(&path).ok()?;
        Some(Self {
            root,
            name: folder.name.clone(),
            old: (folder.headers.clone(), folder.auth.clone()),
            headers: folder.headers.clone(),
            auth: folder.auth.clone(),
            inherited: describe(&inherited),
            scopes: Arc::new(scopes),
            section: Section::Auth,
            path,
        })
    }

    /// Whether the folder still has the settings that the window started with.
    pub fn is_current(&self, store: &Store) -> bool {
        read(store, &self.path)
            .is_some_and(|folder| (&folder.headers, &folder.auth) == (&self.old.0, &self.old.1))
    }
}

fn read<'a>(store: &'a Store, path: &std::path::Path) -> Option<&'a Folder> {
    match store.node(path)? {
        Node::Folder { folder, .. } => folder.as_ref().ok().map(|folder| &folder.value),
        Node::Request { .. } => None,
    }
}

/// Says where the auth comes from.
pub fn describe(inherited: &Inherited) -> String {
    let auth = &inherited.collection.auth;
    match &inherited.auth_from {
        Some(folder) => format!("From folder \"{folder}\": {}", auth_label(auth)),
        None if matches!(auth, Auth::Inherit | Auth::None) => {
            "From the collection, which has no auth".into()
        }
        None => format!("From the collection: {}", auth_label(auth)),
    }
}

/// Shows the window. Returns whether the user wants to save.
pub fn show(ctx: &Context, window: &mut Option<FolderSettings>) -> bool {
    let Some(current) = window.as_mut() else {
        return false;
    };
    fields::set_scopes(ctx, Arc::clone(&current.scopes));
    let mut save = false;
    let mut cancel = false;
    let screen = ctx.content_rect().size();
    let response = egui::Modal::new(Id::unique("folder-settings")).show(ctx, |ui| {
        ui.set_width((screen.x - 80.0).min(600.0));
        ui.set_height((screen.y - 100.0).min(360.0));
        egui::Panel::bottom("folder-settings-buttons")
            .frame(egui::Frame::new())
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let button = Button::new(RichText::new("Save").strong())
                        .fill(ui.visuals().selection.bg_fill);
                    save = ui.add(button).clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        ui.strong(format!("Settings of the folder \"{}\"", current.name));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            for (section, label) in [(Section::Auth, "Auth"), (Section::Headers, "Headers")] {
                ui.push_id(label, |ui| {
                    ui.selectable_value(&mut current.section, section, label);
                });
            }
        });
        ui.add_space(4.0);
        let scroll = ScrollArea::vertical().auto_shrink(false);
        scroll.show(ui, |ui| match current.section {
            Section::Headers => {
                ui.weak(
                    "Sent with every request in this folder. They win over the ones of the \
                     collection, and those of a request or a folder inside win over them.",
                );
                table(ui, "headers", &mut current.headers, "Value", Secrets::None);
            }
            Section::Auth => {
                ui.weak("Used by every request and folder inside whose auth is \"Inherited\".");
                auth_editor(ui, &mut current.auth, Some(&current.inherited));
                token_panel::hint(ui, &current.auth);
            }
        });
    });
    // A click next to the window must not throw the changes away.
    let escaped = response.should_close() && !response.backdrop_response.clicked();
    if cancel || (!save && escaped) {
        *window = None;
        return false;
    }
    save
}
