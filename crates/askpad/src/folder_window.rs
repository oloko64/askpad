//! The window for choosing the folder that holds all collections.

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align, Button, Context, Id, Layout, RichText, ScrollArea, TextEdit, WidgetText,
};

use crate::{theme, workspace::Workspace};

struct Collection {
    root: PathBuf,
    name: String,
    must_move: bool,
}

pub struct FolderWindow {
    pub folder: String,
    collections: Vec<Collection>,
    is_locked: bool,
    pub error: Option<String>,
}

pub struct Choice {
    pub folder: PathBuf,
    /// Collections to move there.
    pub moved: Vec<PathBuf>,
}

pub enum Outcome {
    Pick,
    Use(Choice),
    Close,
}

impl FolderWindow {
    pub fn new(folder: &Path, workspace: &Workspace, is_locked: bool) -> Self {
        let collections = workspace.entries.iter().filter(|entry| entry.store.is_ok());
        Self {
            folder: folder.display().to_string(),
            collections: collections
                .map(|entry| Collection {
                    root: entry.root.clone(),
                    name: entry.name(),
                    must_move: true,
                })
                .collect(),
            is_locked,
            error: None,
        }
    }

    fn choice(&self) -> Choice {
        let folder = PathBuf::from(self.folder.trim());
        let outside = self.outside(&folder);
        Choice {
            moved: outside
                .filter(|collection| collection.must_move && !self.is_locked)
                .map(|collection| collection.root.clone())
                .collect(),
            folder,
        }
    }

    fn outside<'a>(&'a self, folder: &'a Path) -> impl Iterator<Item = &'a Collection> {
        let mut all = self.collections.iter();
        std::iter::from_fn(move || all.find(|c| c.root.parent() != Some(folder)))
    }

    pub fn show(&mut self, ctx: &Context) -> Option<Outcome> {
        let mut outcome = None;
        let response = egui::Modal::new(Id::unique("folder")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Collections folder");
            ui.add_space(6.0);
            ui.label("All collections in this folder are listed, and new ones are created in it.");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let field = TextEdit::singleline(&mut self.folder)
                    .desired_width(ui.available_width() - 100.0)
                    .margin(egui::Margin::symmetric(7, 5));
                if ui.add(field).accessible_name("Folder").changed() {
                    self.error = None;
                }
                if ui.button("Choose…").clicked() {
                    outcome = Some(Outcome::Pick);
                }
            });
            if let Some(error) = &self.error {
                ui.colored_label(theme::error(ui.visuals().dark_mode), error);
            }
            let folder = PathBuf::from(self.folder.trim());
            if self.outside(&folder).next().is_some() {
                ui.add_space(8.0);
                ui.strong("Move these collections there");
                let is_locked = self.is_locked;
                ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                    let all = self.collections.iter_mut();
                    for collection in all.filter(|c| c.root.parent() != Some(&folder)) {
                        let mut never = false;
                        let checked = if is_locked {
                            &mut never
                        } else {
                            &mut collection.must_move
                        };
                        let label = WidgetText::from(&collection.name);
                        ui.add_enabled(!is_locked, egui::Checkbox::new(checked, label))
                            .on_hover_text(collection.root.display().to_string());
                    }
                });
                ui.weak(if is_locked {
                    "Unlock your secrets first to move collections, since open tabs belong to them."
                } else {
                    "The others stay open, but Git does not sync them."
                });
            }
            ui.add_space(10.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let button = Button::new(RichText::new("Use this folder").strong())
                    .fill(ui.visuals().selection.bg_fill);
                let is_complete = !self.folder.trim().is_empty();
                if ui.add_enabled(is_complete, button).clicked() {
                    outcome = Some(Outcome::Use(self.choice()));
                }
                if ui.button("Cancel").clicked() {
                    outcome = Some(Outcome::Close);
                }
            });
        });
        outcome.or(response.should_close().then_some(Outcome::Close))
    }
}
