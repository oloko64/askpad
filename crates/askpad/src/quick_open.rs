//! Finds a request by typing parts of its name.

use std::path::{Path, PathBuf};

use askpad_core::storage::Node;
use eframe::egui::{
    Align, Context, Id, Key, Label, Layout, Modal, Modifiers, RichText, ScrollArea, TextEdit, vec2,
};

use crate::{theme, workspace::Workspace};

const MAX_RESULTS: usize = 50;

struct Candidate {
    root: PathBuf,
    path: PathBuf,
    method: String,
    name: String,
    /// The collection and the folders.
    place: String,
    /// What is searched, in lower case.
    text: String,
}

pub struct QuickOpen {
    candidates: Vec<Candidate>,
    query: String,
    selected: usize,
    /// The most that the list needed since the window was opened.
    list_height: f32,
}

pub enum Outcome {
    Open(PathBuf, PathBuf),
    Closed,
}

impl QuickOpen {
    pub fn new(workspace: &Workspace) -> Self {
        let mut candidates = Vec::new();
        for entry in &workspace.entries {
            if let Ok(store) = &entry.store {
                collect(&entry.root, &entry.name(), store.nodes(), &mut candidates);
            }
        }
        Self {
            candidates,
            query: String::new(),
            selected: 0,
            list_height: 0.0,
        }
    }

    /// Every word must be somewhere. Matches in the name come first.
    fn results(&self) -> Vec<&Candidate> {
        let query = self.query.trim().to_lowercase();
        let words: Vec<_> = query.split_whitespace().collect();
        let mut results: Vec<_> = self
            .candidates
            .iter()
            .filter(|candidate| words.iter().all(|word| candidate.text.contains(word)))
            .collect();
        results.sort_by_key(|candidate| {
            let name = candidate.name.to_lowercase();
            (!name.starts_with(&query), !name.contains(&query))
        });
        results.truncate(MAX_RESULTS);
        results
    }

    pub fn show(&mut self, ctx: &Context) -> Option<Outcome> {
        let mut outcome = None;
        let screen = ctx.content_rect().size();
        let height = (screen.y - 100.0).clamp(100.0, 440.0);
        let response = Modal::new(Id::unique("quick-open")).show(ctx, |ui| {
            ui.set_width((screen.x - 80.0).min(600.0));
            let step = ui.input_mut(|input| {
                let mut pressed = |key| input.consume_key(Modifiers::NONE, key);
                i32::from(pressed(Key::ArrowDown)) - i32::from(pressed(Key::ArrowUp))
            });
            let field = ui.add(
                TextEdit::singleline(&mut self.query)
                    .hint_text("Name, folder or address")
                    .desired_width(f32::INFINITY),
            );
            let field = field.accessible_name("Find a request");
            if field.changed() {
                self.selected = 0;
            }
            let confirmed = ui.input(|input| input.key_pressed(Key::Enter));
            if !confirmed {
                field.request_focus();
            }
            ui.add_space(4.0);

            let results = self.results();
            let selected = self
                .selected
                .saturating_add_signed(step as isize)
                .min(results.len().saturating_sub(1));
            // egui offers only the last size of the window, so without a minimum the list
            // could not grow again.
            let list = ScrollArea::vertical()
                .max_height(height)
                .min_scrolled_height(height)
                .auto_shrink([false, true]);
            let list = list.show(ui, |ui| {
                // The window does not jump while the user types.
                ui.set_min_height(self.list_height.min(height));
                if results.is_empty() {
                    ui.weak("Nothing found");
                }
                for (index, candidate) in results.iter().enumerate() {
                    let dark = ui.visuals().dark_mode;
                    let row = ui.horizontal(|ui| {
                        let method = RichText::new(&candidate.method).monospace().small();
                        let method = method.color(theme::method_color(&candidate.method, dark));
                        let left = Layout::left_to_right(Align::Center);
                        ui.allocate_ui_with_layout(vec2(52.0, 20.0), left, |ui| {
                            ui.set_min_width(52.0);
                            ui.add(Label::new(method).selectable(false));
                        });
                        let is_selected = index == selected;
                        let name = ui.selectable_label(is_selected, &candidate.name);
                        ui.add(Label::new(RichText::new(&candidate.place).weak()).truncate());
                        name.clicked()
                    });
                    if index == selected && step != 0 {
                        row.response.scroll_to_me(None);
                    }
                    if row.inner || confirmed && index == selected {
                        let open = Outcome::Open(candidate.root.clone(), candidate.path.clone());
                        outcome = Some(open);
                    }
                }
            });
            self.selected = selected;
            self.list_height = self.list_height.max(list.content_size.y);
        });
        if outcome.is_none() && response.should_close() {
            outcome = Some(Outcome::Closed);
        }
        outcome
    }
}

fn collect(root: &Path, place: &str, nodes: &[Node], candidates: &mut Vec<Candidate>) {
    for node in nodes {
        match node {
            Node::Folder { children, .. } => {
                let place = format!("{place} / {}", node.name());
                collect(root, &place, children, candidates);
            }
            Node::Request { path, request } => {
                let Ok(request) = request else { continue };
                let request = &request.value;
                let method = request.method_label();
                candidates.push(Candidate {
                    root: root.to_owned(),
                    path: path.clone(),
                    text: format!("{method} {place} {} {}", request.name, request.url)
                        .to_lowercase(),
                    method: method.to_owned(),
                    name: request.name.clone(),
                    place: place.to_owned(),
                });
            }
        }
    }
}
