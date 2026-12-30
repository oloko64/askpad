//! The tree of collections, folders and requests.

use std::{
    collections::HashSet,
    f32::consts::FRAC_1_SQRT_2,
    path::{Path, PathBuf},
};

use askpad_core::storage::{Node, Store};
use eframe::egui::{
    self, Align, Align2, Button, CursorIcon, FontId, Id, Key, KeyboardShortcut, Label, Layout,
    Modifiers, Rect, Response, RichText, ScrollArea, Sense, Stroke, TextStyle, Ui, Vec2,
    WidgetInfo, accesskit::Role,
};

use crate::{
    history_window::Scope,
    preferences, theme,
    workspace::{Entry, Workspace},
};

const ROW_HEIGHT: f32 = 24.0;
const INDENT: f32 = 14.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    NewCollection,
    OpenCollection,
    ImportCurl,
    Import,
    ImportFolder,
    /// An empty path stands for the whole collection.
    Export {
        root: PathBuf,
        path: PathBuf,
    },
    ExportSecrets(PathBuf),
    ImportSecrets(PathBuf),
    Search,
    Folder,
    Password,
    Deleted,
    Proxy,
    About,
    CloseCollection(PathBuf),
    RenameCollection(PathBuf),
    Settings(PathBuf),
    FolderSettings {
        root: PathBuf,
        path: PathBuf,
    },
    Cookies(PathBuf),
    History(Scope),
    Open {
        root: PathBuf,
        path: PathBuf,
    },
    NewRequest {
        root: PathBuf,
        folder: PathBuf,
    },
    NewFolder {
        root: PathBuf,
        folder: PathBuf,
    },
    Rename {
        root: PathBuf,
        path: PathBuf,
    },
    Duplicate {
        root: PathBuf,
        path: PathBuf,
    },
    Delete {
        root: PathBuf,
        path: PathBuf,
    },
    Move {
        root: PathBuf,
        path: PathBuf,
        folder: PathBuf,
        index: usize,
    },
}

#[derive(Clone, Copy)]
pub struct View<'a> {
    pub is_locked: bool,
    /// The folder that holds all collections.
    pub folder: &'a Path,
}

/// The item that is being dragged.
#[derive(Clone, PartialEq, Eq)]
struct Dragged {
    root: PathBuf,
    path: PathBuf,
}

pub fn ui(
    ui: &mut Ui,
    workspace: &mut Workspace,
    active: Option<(&Path, &Path)>,
    view: View,
) -> Option<Action> {
    let is_locked = view.is_locked;
    let mut action = None;
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.menu_button("+", |ui| {
                if ui.button("New collection…").clicked() {
                    action = Some(Action::NewCollection);
                }
                if ui.button("Open collection…").clicked() {
                    action = Some(Action::OpenCollection);
                }
                ui.separator();
                if button_unless(ui, is_locked, "Import file…").clicked() {
                    action = Some(Action::Import);
                }
                if button_unless(ui, is_locked, "Import folder…")
                    .on_hover_text("A collection of Bruno")
                    .clicked()
                {
                    action = Some(Action::ImportFolder);
                }
                if ui.button("Paste curl command…").clicked() {
                    action = Some(Action::ImportCurl);
                }
            })
            .response
            .on_hover_text("Create, open or import")
            .accessible_name("Add");
            let menu = ui.menu_button("⚙", |ui| preferences::menu(ui, is_locked));
            match menu.inner.flatten() {
                Some(preferences::Item::Folder) => action = Some(Action::Folder),
                Some(preferences::Item::Password) => action = Some(Action::Password),
                Some(preferences::Item::Deleted) => action = Some(Action::Deleted),
                Some(preferences::Item::Proxy) => action = Some(Action::Proxy),
                Some(preferences::Item::About) => action = Some(Action::About),
                Some(preferences::Item::History) => {
                    action = Some(Action::History(Scope::Unsaved));
                }
                None => {}
            }
            menu.response
                .on_hover_text("Theme, size, folder, password, proxy, shortcuts and updates")
                .accessible_name("Preferences");
            let shortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::K);
            let shortcut = ui.ctx().format_shortcut(&shortcut);
            if search_button(ui)
                .on_hover_text(format!("Open a request ({shortcut})"))
                .accessible_name("Search requests")
                .clicked()
            {
                action = Some(Action::Search);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(Label::new(RichText::new("Collections").strong()).truncate());
            });
        });
    });
    ui.add_space(2.0);

    if workspace.entries.is_empty() {
        ui.add_space(12.0);
        ui.weak("Requests are saved in collections, which are folders of JSON files.");
        ui.add_space(6.0);
        if ui.button("Create a collection").clicked() {
            action = Some(Action::NewCollection);
        }
        return action;
    }

    ScrollArea::vertical()
        .id_salt("collections")
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for entry in &mut workspace.entries {
                let active = active
                    .filter(|(root, _)| *root == entry.root)
                    .map(|(_, path)| path);
                if let Some(chosen) = collection(ui, entry, active, view) {
                    action = Some(chosen);
                }
                ui.add_space(6.0);
            }
        });
    action
}

/// The magnifying glass is drawn, because not every system has a font with it.
fn search_button(ui: &mut Ui) -> Response {
    let response = ui.add(Button::new("").min_size(Vec2::new(26.0, 26.0)));
    let stroke = Stroke::new(1.5, ui.style().interact(&response).text_color());
    let center = response.rect.center() - Vec2::splat(1.5);
    let radius = 4.5;
    let edge = center + Vec2::splat(radius * FRAC_1_SQRT_2);
    ui.painter().circle_stroke(center, radius, stroke);
    ui.painter()
        .line_segment([edge, edge + Vec2::splat(4.0)], stroke);
    response
}

/// A button for what cannot be read or changed while the secrets are locked.
pub fn button_unless(ui: &mut Ui, is_locked: bool, label: &str) -> Response {
    ui.add_enabled(!is_locked, Button::new(label))
        .on_disabled_hover_text("Unlock your secrets first")
}

fn collection(ui: &mut Ui, entry: &mut Entry, active: Option<&Path>, view: View) -> Option<Action> {
    let is_locked = view.is_locked;
    let mut action = None;
    let root = entry.root.clone();
    let name = entry.name();
    let is_outside = root.parent() != Some(view.folder);
    let row = Row {
        id: ui.scope_id().with(&root),
        name: &name,
        note: if is_outside { "outside" } else { "" },
        depth: 0,
        marker: Marker::Arrow(entry.is_open),
        selected: false,
        strong: true,
        broken: entry.store.is_err(),
    };
    let (response, menu) = row.show(ui);
    if response.clicked() {
        entry.is_open = !entry.is_open;
    }
    let top = PathBuf::new;
    let is_readable = entry.store.is_ok();
    let add_menu = |ui: &mut Ui| {
        let mut action = None;
        if is_readable {
            if ui.button("New request…").clicked() {
                action = Some(Action::NewRequest {
                    root: root.clone(),
                    folder: top(),
                });
            }
            if ui.button("New folder…").clicked() {
                action = Some(Action::NewFolder {
                    root: root.clone(),
                    folder: top(),
                });
            }
            ui.separator();
            if ui.button("Settings…").clicked() {
                action = Some(Action::Settings(root.clone()));
            }
            if button_unless(ui, is_locked, "History…").clicked() {
                action = Some(Action::History(Scope::Collection(root.clone())));
            }
            if button_unless(ui, is_locked, "Cookies…").clicked() {
                action = Some(Action::Cookies(root.clone()));
            }
            if ui.button("Export…").clicked() {
                action = Some(Action::Export {
                    root: root.clone(),
                    path: top(),
                });
            }
            if button_unless(ui, is_locked, "Export secrets…").clicked() {
                action = Some(Action::ExportSecrets(root.clone()));
            }
            if button_unless(ui, is_locked, "Import secrets…").clicked() {
                action = Some(Action::ImportSecrets(root.clone()));
            }
            if ui.button("Rename…").clicked() {
                action = Some(Action::RenameCollection(root.clone()));
            }
        }
        if ui
            .button("Close")
            .on_hover_text("Removes it from this list. The files stay where they are.")
            .clicked()
        {
            action = Some(Action::CloseCollection(root.clone()));
        }
        action
    };
    show_menus(&response, menu.as_ref(), &mut action, add_menu);

    let store = match &entry.store {
        Ok(store) => store,
        Err(error) => {
            response.on_hover_text(root.display().to_string());
            ui.colored_label(theme::error(ui.visuals().dark_mode), error.to_string());
            return action;
        }
    };
    let mut place = root.display().to_string();
    if is_outside {
        place.push_str("\nOutside of the collections folder");
    }
    let response = response.on_hover_text(place);
    if let Some(dragged) = response.dnd_release_payload::<Dragged>()
        && dragged.root == root
    {
        action = Some(Action::Move {
            root: root.clone(),
            path: dragged.path.clone(),
            folder: top(),
            index: 0,
        });
    }
    if entry.is_open {
        let mut tree = Tree {
            store,
            root: &root,
            active,
            open_folders: &mut entry.open_folders,
            action: &mut action,
            is_locked,
        };
        if store.nodes().is_empty() {
            ui.indent("empty", |ui| ui.weak("No requests yet"));
        }
        tree.nodes(ui, store.nodes(), 1);
    }
    action
}

struct Tree<'a> {
    store: &'a Store,
    root: &'a Path,
    active: Option<&'a Path>,
    open_folders: &'a mut HashSet<PathBuf>,
    action: &'a mut Option<Action>,
    is_locked: bool,
}

impl Tree<'_> {
    fn nodes(&mut self, ui: &mut Ui, nodes: &[Node], depth: usize) {
        for (index, node) in nodes.iter().enumerate() {
            self.node(ui, node, index, depth);
        }
    }

    fn node(&mut self, ui: &mut Ui, node: &Node, index: usize, depth: usize) {
        let path = node.path();
        let is_open = self.open_folders.contains(path);
        let (marker, problem) = match node {
            Node::Folder { folder, .. } => {
                let problem = folder.as_ref().err().map(|error| {
                    format!(
                        "folder.json cannot be read: {error}\n\
                         Correct the file, and askpad reads it again."
                    )
                });
                (Marker::Arrow(is_open), problem)
            }
            Node::Request {
                request: Ok(request),
                ..
            } => (Marker::Method(request.value.method_label()), None),
            Node::Request {
                request: Err(error),
                ..
            } => (Marker::None, Some(error.clone())),
        };
        let row = Row {
            id: ui.scope_id().with((self.root, path)),
            name: node.name(),
            note: "",
            depth,
            marker,
            selected: self.active == Some(path),
            strong: false,
            broken: problem.is_some(),
        };
        let (mut response, menu) = row.show(ui);
        if let Some(problem) = &problem {
            response = response.on_hover_text(problem);
        }

        let is_folder = matches!(node, Node::Folder { .. });
        let is_locked = self.is_locked;
        let (root, path) = (self.root.to_owned(), path.to_owned());
        if response.clicked() {
            if is_folder {
                if !self.open_folders.remove(&path) {
                    self.open_folders.insert(path.clone());
                }
            } else if problem.is_none() {
                *self.action = Some(Action::Open {
                    root: root.clone(),
                    path: path.clone(),
                });
            }
        }
        show_menus(&response, menu.as_ref(), self.action, |ui| {
            node_menu(ui, &root, &path, is_folder, problem.is_some(), is_locked)
        });
        self.drag_and_drop(ui, &response, node, index);

        if let Node::Folder { children, .. } = node
            && is_open
        {
            self.nodes(ui, children, depth + 1);
        }
    }

    fn drag_and_drop(&mut self, ui: &Ui, response: &Response, node: &Node, index: usize) {
        response.dnd_set_drag_payload(Dragged {
            root: self.root.to_owned(),
            path: node.path().to_owned(),
        });
        let Some(dragged) = response.dnd_hover_payload::<Dragged>() else {
            return;
        };
        let Some(pointer) = ui.input(|input| input.pointer.interact_pos()) else {
            return;
        };
        let parent = node.path().parent().unwrap_or(Path::new(""));
        let is_in_broken_folder = matches!(
            self.store.node(parent),
            Some(Node::Folder { folder: Err(_), .. })
        );
        let is_folder = matches!(node, Node::Folder { folder: Ok(_), .. });
        if dragged.root != self.root
            || node.path().starts_with(&dragged.path)
            || is_in_broken_folder
        {
            ui.ctx().set_cursor_icon(CursorIcon::NoDrop);
            return;
        }

        // The edges of a row mean "before" and "after". The middle of a folder means "into".
        let rect = response.rect;
        let position = (pointer.y - rect.top()) / rect.height();
        let line = Stroke::new(2.0, ui.visuals().selection.bg_fill);
        let into = is_folder && (0.25..0.75).contains(&position);
        let after = position >= 0.5;
        if into {
            ui.painter()
                .rect_stroke(rect, 4.0, line, egui::StrokeKind::Inside);
        } else {
            let y = if after { rect.bottom() } else { rect.top() };
            ui.painter().hline(rect.x_range(), y, line);
        }
        if response.dnd_release_payload::<Dragged>().is_none() {
            return;
        }

        let (folder, index) = if into {
            self.open_folders.insert(node.path().to_owned());
            (node.path().to_owned(), usize::MAX)
        } else {
            let mut index = index + usize::from(after);
            let siblings = match self.store.node(parent) {
                Some(Node::Folder { children, .. }) => children,
                _ => self.store.nodes(),
            };
            // The position is counted without the item that moves away.
            let old = siblings.iter().position(|n| n.path() == dragged.path);
            if old.is_some_and(|old| old < index) {
                index -= 1;
            }
            (parent.to_owned(), index)
        };
        *self.action = Some(Action::Move {
            root: self.root.to_owned(),
            path: dragged.path.clone(),
            folder,
            index,
        });
    }
}

fn node_menu(
    ui: &mut Ui,
    root: &Path,
    path: &Path,
    is_folder: bool,
    is_broken: bool,
    is_locked: bool,
) -> Option<Action> {
    let mut action = None;
    let (root, path) = (root.to_owned(), path.to_owned());
    if is_folder && !is_broken {
        if ui.button("New request…").clicked() {
            action = Some(Action::NewRequest {
                root: root.clone(),
                folder: path.clone(),
            });
        }
        if ui.button("New folder…").clicked() {
            action = Some(Action::NewFolder {
                root: root.clone(),
                folder: path.clone(),
            });
        }
        ui.separator();
        if ui.button("Settings…").clicked() {
            action = Some(Action::FolderSettings {
                root: root.clone(),
                path: path.clone(),
            });
        }
    }
    if !is_broken {
        if ui.button("Rename…").clicked() {
            action = Some(Action::Rename {
                root: root.clone(),
                path: path.clone(),
            });
        }
        if ui.button("Duplicate").clicked() {
            action = Some(Action::Duplicate {
                root: root.clone(),
                path: path.clone(),
            });
        }
        if !is_folder && button_unless(ui, is_locked, "History…").clicked() {
            action = Some(Action::History(Scope::Request {
                root: root.clone(),
                path: path.clone(),
            }));
        }
        if ui.button("Export…").clicked() {
            action = Some(Action::Export {
                root: root.clone(),
                path: path.clone(),
            });
        }
    }
    if ui.button("Delete").clicked() {
        action = Some(Action::Delete { root, path });
    }
    action
}

/// Shows the same menu for a right click and for the "⋯" button.
fn show_menus(
    response: &Response,
    button: Option<&Response>,
    action: &mut Option<Action>,
    add_menu: impl Fn(&mut Ui) -> Option<Action>,
) {
    let mut show = |ui: &mut Ui| {
        if let Some(chosen) = add_menu(ui) {
            *action = Some(chosen);
            ui.close();
        }
    };
    response.context_menu(&mut show);
    if let Some(button) = button {
        egui::Popup::menu(button)
            .id(menu_id(response))
            .show(&mut show);
    }
}

fn menu_id(row: &Response) -> Id {
    row.id.with("menu")
}

enum Marker<'a> {
    Arrow(bool),
    Method(&'a str),
    None,
}

struct Row<'a> {
    id: Id,
    name: &'a str,
    /// Shown at the end while the row is not in use.
    note: &'a str,
    depth: usize,
    marker: Marker<'a>,
    selected: bool,
    strong: bool,
    broken: bool,
}

impl Row<'_> {
    /// Returns the row and its "⋯" button, which is there while the row is in use.
    fn show(self, ui: &mut Ui) -> (Response, Option<Response>) {
        let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), ROW_HEIGHT));
        let response = ui.interact(rect, self.id, Sense::click_and_drag());
        response.widget_info(|| WidgetInfo::selected(Role::Button, true, self.selected, self.name));
        let button_rect =
            Rect::from_min_max(rect.right_top() - Vec2::new(26.0, 0.0), rect.right_bottom());
        let is_menu_open = egui::Popup::is_id_open(ui.ctx(), menu_id(&response));
        let is_hovered = ui.rect_contains_pointer(rect) && !response.dragged();
        let show_button = is_hovered || is_menu_open || response.has_focus();

        if !ui.is_rect_visible(rect) {
            return (response, None);
        }
        let visuals = ui.visuals().clone();
        if self.selected {
            ui.painter()
                .rect_filled(rect, 4.0, visuals.selection.bg_fill.gamma_multiply(0.45));
        } else if is_hovered || response.has_focus() {
            ui.painter().rect_filled(
                rect,
                4.0,
                visuals.widgets.hovered.bg_fill.gamma_multiply(0.5),
            );
        }

        let mut x = rect.left() + 4.0 + self.depth as f32 * INDENT;
        let small = FontId::monospace(9.5);
        match self.marker {
            Marker::Arrow(is_open) => {
                let icon = if is_open { "⏷" } else { "⏵" };
                ui.painter().text(
                    egui::pos2(x + 5.0, rect.center().y),
                    Align2::CENTER_CENTER,
                    icon,
                    FontId::proportional(11.0),
                    visuals.weak_text_color(),
                );
                x += 16.0;
            }
            Marker::Method(method) => {
                let short: String = match method {
                    "DELETE" => "DEL".into(),
                    "OPTIONS" => "OPT".into(),
                    "PATCH" => "PTCH".into(),
                    other => other.chars().take(4).collect(),
                };
                ui.painter().text(
                    egui::pos2(x, rect.center().y),
                    Align2::LEFT_CENTER,
                    short,
                    small,
                    theme::method_color(method, visuals.dark_mode),
                );
                x += 32.0;
            }
            Marker::None => x += 32.0,
        }

        let color = if self.broken {
            theme::error(visuals.dark_mode)
        } else if self.strong || self.selected {
            visuals.strong_text_color()
        } else {
            visuals.text_color()
        };
        let right = if show_button {
            button_rect.left()
        } else if self.note.is_empty() {
            rect.right() - 4.0
        } else {
            let note = ui.painter().text(
                egui::pos2(rect.right() - 4.0, rect.center().y),
                Align2::RIGHT_CENTER,
                self.note,
                TextStyle::Small.resolve(ui.style()),
                visuals.weak_text_color(),
            );
            note.left() - 6.0
        };
        let mut job = egui::text::LayoutJob::simple_singleline(
            self.name.to_owned(),
            TextStyle::Body.resolve(ui.style()),
            color,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width((right - x).max(10.0));
        let galley = ui.painter().layout_job(job);
        let y = rect.center().y - galley.size().y / 2.0;
        ui.painter().galley(egui::pos2(x, y), galley, color);

        let button = show_button.then(|| {
            let place = egui::UiBuilder::new()
                .id_salt(self.id.with("button"))
                .max_rect(button_rect.shrink(1.0))
                .layout(Layout::centered_and_justified(egui::Direction::TopDown));
            ui.new_child(place)
                .add(Button::new(RichText::new("⋯").strong()).frame(false))
                .accessible_name(format!("Menu of {}", self.name))
        });
        (response, button)
    }
}
