//! Questions that must be answered before going on.

use std::path::{Path, PathBuf};

use askpad_core::{import::curl, storage::Node};
use eframe::egui::{
    self, Align, Button, ComboBox, Context, Id, Key, Layout, RichText, TextEdit, Ui,
};

use crate::workspace::Workspace;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modal {
    ImportCurl {
        text: String,
    },
    NewCollection {
        name: String,
        parent: String,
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
    /// The file was changed by another program since it was opened.
    Conflict {
        tab: u64,
        name: String,
        close: bool,
    },
}

pub enum Outcome {
    Confirmed(Modal),
    /// The second choice, such as closing without saving.
    Discarded(Modal),
    ChooseParent,
}

impl Modal {
    fn title(&self) -> &'static str {
        match self {
            Self::ImportCurl { .. } => "Paste a curl command",
            Self::NewCollection { .. } => "New collection",
            Self::RenameCollection { .. } => "Rename collection",
            Self::NewRequest { .. } => "New request",
            Self::NewFolder { .. } => "New folder",
            Self::Rename { .. } => "Rename",
            Self::SaveAs { .. } => "Save request",
            Self::CloseChanged { .. } => "Unsaved changes",
            Self::Conflict { .. } => "Changed on disk",
        }
    }

    fn confirm_label(&self) -> &'static str {
        match self {
            Self::NewCollection { .. } | Self::NewRequest { .. } | Self::NewFolder { .. } => {
                "Create"
            }
            Self::Rename { .. } | Self::RenameCollection { .. } => "Rename",
            Self::ImportCurl { .. } => "Import",
            Self::SaveAs { .. } | Self::CloseChanged { .. } => "Save",
            Self::Conflict { .. } => "Keep mine",
        }
    }

    fn name_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::NewCollection { name, .. }
            | Self::RenameCollection { name, .. }
            | Self::NewRequest { name, .. }
            | Self::NewFolder { name, .. }
            | Self::Rename { name, .. }
            | Self::SaveAs { name, .. } => Some(name),
            Self::ImportCurl { .. } | Self::CloseChanged { .. } | Self::Conflict { .. } => None,
        }
    }

    fn is_complete(&mut self) -> bool {
        let has_target = !matches!(self, Self::SaveAs { target: None, .. });
        let has_parent =
            !matches!(self, Self::NewCollection { parent, .. } if parent.trim().is_empty());
        let has_name = self.name_mut().is_none_or(|name| !name.trim().is_empty());
        let has_command = !matches!(self, Self::ImportCurl { text } if !curl::is_curl(text));
        has_target && has_parent && has_name && has_command
    }
}

/// Shows the open modal. Clears it when it is answered or canceled.
pub fn show(ctx: &Context, modal: &mut Option<Modal>, workspace: &Workspace) -> Option<Outcome> {
    let current = modal.as_mut()?;
    let mut outcome = None;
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
        if let Modal::Conflict { name, .. } = current {
            ui.label(format!(
                "Another program changed \"{name}\" while you were editing it. \
                 Which version do you want?"
            ));
        }
        if let Some(name) = current.name_mut() {
            submitted |= name_field(ui, name);
        }
        match current {
            Modal::NewCollection { parent, .. } => {
                ui.label("Create the folder in");
                ui.horizontal(|ui| {
                    let field = ui
                        .add(
                            TextEdit::singleline(parent)
                                .desired_width(ui.available_width() - 100.0)
                                .margin(egui::Margin::symmetric(7, 5)),
                        )
                        .accessible_name("Location");
                    submitted |= was_submitted(ui, &field);
                    if ui.button("Choose…").clicked() {
                        outcome = Some(Outcome::ChooseParent);
                    }
                });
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
            Modal::SaveAs { target, .. } => target_field(ui, target, workspace),
            _ => {}
        }
        ui.add_space(10.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = RichText::new(current.confirm_label()).strong();
            let button = Button::new(label).fill(ui.visuals().selection.bg_fill);
            let is_complete = current.is_complete();
            confirmed = ui.add_enabled(is_complete, button).clicked() || (is_complete && submitted);
            canceled = ui.button("Cancel").clicked();
            let discard = match current {
                Modal::CloseChanged { .. } => Some("Discard changes"),
                Modal::Conflict { .. } => Some("Load from disk"),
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
    if canceled || (outcome.is_none() && response.should_close()) {
        *modal = None;
    }
    outcome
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
        if let Node::Folder { path, children, .. } = node {
            folders.push(path.clone());
            collect_folders(children, folders);
        }
    }
}
