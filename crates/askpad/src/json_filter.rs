//! Shows a part of a JSON body, and turns a place in it into a path.

use std::{
    ops::Range,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    thread,
};

use askpad_core::{
    document::{Document, Syntax},
    filter::{Filter, Matches},
    json,
    locate::{Location, location_at},
};
use eframe::egui::{Button, Key, Label, RichText, TextEdit, Ui};

use crate::{theme, viewer::Viewer};

/// A path in a longer text is searched in the background.
const SLOW_BYTES: usize = 2_000_000;

/// The filter of a body while it is open.
pub struct FilterBar {
    text: String,
    /// The path whose matches are shown or awaited.
    asked: String,
    is_waiting: bool,
    problem: Option<String>,
    filter: Filter,
    matches: Option<(Viewer, Matches)>,
    needs_focus: bool,
}

impl FilterBar {
    /// `path` can be empty. The document must be JSON.
    pub fn new(ui: &Ui, document: &Arc<Document>, path: String) -> Self {
        let context = ui.ctx().clone();
        Self {
            text: path,
            asked: String::new(),
            is_waiting: false,
            problem: None,
            filter: Filter::new(Arc::clone(document), move || context.request_repaint()),
            matches: None,
            needs_focus: true,
        }
    }

    pub fn set_path(&mut self, path: String) {
        self.text = path;
    }

    /// `None` if everything is shown.
    pub fn matches(&mut self) -> Option<&mut (Viewer, Matches)> {
        self.matches.as_mut()
    }

    /// Returns whether the bar stays open.
    pub fn ui(&mut self, ui: &mut Ui) -> bool {
        self.receive();
        let mut is_open = true;
        ui.horizontal(|ui| {
            let field = ui.add(
                TextEdit::singleline(&mut self.text)
                    .code_editor()
                    .hint_text("$.items[*].id")
                    .desired_width(300.0)
                    .return_key(None),
            );
            let field = field.accessible_name("Filter with a JSONPath");
            if std::mem::take(&mut self.needs_focus) {
                field.request_focus();
            }
            let escape = ui.input(|input| input.key_pressed(Key::Escape));
            let button = ui.button("✖").on_hover_text("Close filter");
            if button.accessible_name("Close filter").clicked()
                || escape && (field.has_focus() || field.lost_focus())
            {
                is_open = false;
            }
            if let Some(text) = self.count() {
                ui.weak(text);
            }
        });
        self.ask();
        if let Some(problem) = &self.problem {
            let color = theme::warning(ui.visuals().dark_mode);
            ui.label(RichText::new(problem).color(color));
        }
        is_open
    }

    fn receive(&mut self) {
        while let Some(answer) = self.filter.poll() {
            if !self.is_waiting || answer.path != self.asked {
                continue;
            }
            self.is_waiting = false;
            match answer.result {
                Ok(matches) => {
                    let viewer = Viewer::new(Arc::clone(&matches.document));
                    self.matches = Some((viewer, matches));
                }
                Err(problem) => self.problem = Some(problem),
            }
        }
    }

    fn ask(&mut self) {
        let path = self.text.trim();
        if path == self.asked {
            return;
        }
        path.clone_into(&mut self.asked);
        self.problem = None;
        self.is_waiting = false;
        if path.is_empty() {
            self.matches = None;
        } else if let Err(problem) = Filter::check(path) {
            self.problem = Some(problem);
        } else {
            self.is_waiting = true;
            self.filter.ask(path.to_owned());
        }
    }

    fn count(&self) -> Option<String> {
        if self.problem.is_some() {
            return None;
        }
        if self.is_waiting {
            return Some("Filtering".into());
        }
        let (_, matches) = self.matches.as_ref()?;
        Some(match (matches.shown(), matches.total) {
            (1, 1) => "1 match".into(),
            (shown, total) if shown < total => format!("The first {shown} of {total} matches"),
            (_, total) => format!("{total} matches"),
        })
    }
}

type Found = Option<(Location, Range<usize>)>;

/// Remembers the last place, because looking for its path reads the whole text.
#[derive(Default)]
pub struct TargetCache {
    last: Option<(Arc<Document>, usize, Search)>,
}

enum Search {
    Running(Receiver<Found>),
    Done(Found),
}

impl Search {
    fn new(ui: &Ui, document: &Arc<Document>, place: usize) -> Self {
        if document.text().len() < SLOW_BYTES {
            return Self::Done(location_at(document.text(), place));
        }
        let (sender, receiver) = mpsc::channel();
        let (document, context) = (Arc::clone(document), ui.ctx().clone());
        thread::spawn(move || {
            // The menu can be closed by now.
            let _ = sender.send(location_at(document.text(), place));
            context.request_repaint();
        });
        Self::Running(receiver)
    }
}

impl TargetCache {
    /// `None` until it is known.
    fn find(&mut self, ui: &Ui, viewer: &Viewer) -> Option<&Found> {
        let place = viewer.place()?;
        let document = viewer.document();
        let is_same = self
            .last
            .as_ref()
            .is_some_and(|(last, at, _)| Arc::ptr_eq(last, document) && *at == place);
        if !is_same {
            self.last = Some((
                Arc::clone(document),
                place,
                Search::new(ui, document, place),
            ));
        }
        let (_, _, search) = self.last.as_mut()?;
        if let Search::Running(receiver) = search
            && let Ok(found) = receiver.try_recv()
        {
            *search = Search::Done(found);
        }
        match search {
            Search::Running(_) => None,
            Search::Done(found) => Some(found),
        }
    }
}

pub enum Action {
    /// Shows only what is at this path.
    Filter(String),
    UseAsVariable(Location),
}

/// Whether the menu can be used for a text.
pub fn has_paths(document: &Document) -> bool {
    document.syntax() == Syntax::Json
}

/// The entries for the value that was clicked last.
pub fn menu(
    ui: &mut Ui,
    viewer: &Viewer,
    matches: Option<&Matches>,
    cache: &mut TargetCache,
) -> Option<Action> {
    let Some(found) = cache.find(ui, viewer) else {
        ui.weak("Looking for the path");
        return None;
    };
    let target = found.as_ref().and_then(|(inner, range)| {
        let location = match matches {
            Some(matches) => matches.location(inner)?,
            None => inner.clone(),
        };
        Some((location, range.clone()))
    });
    let Some((location, range)) = target else {
        ui.weak("No path leads to this place");
        return None;
    };
    let path = location.to_string();
    let value = &viewer.document().text()[range];
    ui.set_max_width(320.0);
    ui.add(Label::new(RichText::new(&path).monospace().weak()).truncate());
    ui.separator();
    let mut action = None;
    if ui.button("Copy value").clicked() {
        ui.copy_text(json::plain(value));
    }
    if ui.button("Copy path").clicked() {
        ui.copy_text(path.clone());
    }
    if ui.button("Filter by this path").clicked() {
        action = Some(Action::Filter(path));
    }
    let has_value = value != "null";
    let button = ui.add_enabled(has_value, Button::new("Use as variable…"));
    if button.on_disabled_hover_text("The value is null").clicked() {
        action = Some(Action::UseAsVariable(location));
    }
    action
}
