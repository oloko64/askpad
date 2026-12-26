//! Shows a response.

use std::time::Duration;

use askpad_core::{
    http::{
        MAX_BODY_BYTES, MAY_NEED_CERTIFICATE, NEEDS_CERTIFICATE, REFUSES_CERTIFICATE, Response,
    },
    locate::Location,
    model::{Body, Request},
    oauth::NEEDS_LOGIN,
    sync::leaks::is_secret_header,
    variables::Source,
};
use eframe::egui::{
    self, Align, Color32, Id, Key, Label, Layout, Margin, RichText, ScrollArea, Sense, TextEdit,
    TextStyle, Ui,
};

use crate::{
    fields::{self, DOTS, reveal_button},
    json_filter::{self, FilterBar, TargetCache},
    picture_view::PictureView,
    sent_panel::{self, SentView},
    sidebar::button_unless,
    socket_panel, stream_panel,
    tab::{ResponseState, Tab},
    theme,
    viewer::Viewer,
};

/// With less room next to the other buttons, the menu gets a line of its own.
const FOLD_MENU_WIDTH: f32 = 64.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Body,
    Headers,
    /// The request that was sent.
    Request,
}

/// A response with the state of its views.
pub struct Shown {
    pub response: Response,
    section: Section,
    raw: bool,
    /// The formatted and the raw body. `None` for binary data.
    viewers: Option<(Viewer, Viewer)>,
    image: Option<Result<PictureView, String>>,
    /// What happened to the variables that are taken from the response.
    pub captured: Vec<(String, Result<Source, String>)>,
    /// The server did not accept the token of OAuth 2.
    pub is_token_refused: bool,
    /// Servers report the errors of GraphQL with the status 200.
    graphql_errors: usize,
    /// The text that is searched, while the search bar is open.
    search: Option<String>,
    focus_search: bool,
    /// Works only on the formatted body.
    filter: Option<FilterBar>,
    target: TargetCache,
    /// When it arrived, for a response from the history.
    pub from_history: Option<String>,
}

impl Shown {
    pub fn new(mut response: Response, request: Option<&Request>) -> Self {
        let image = response.body.image.take();
        let viewers = response.body.text.as_ref().map(|text| {
            (
                Viewer::new(text.pretty.clone()),
                Viewer::new(text.raw.clone()),
            )
        });
        let is_graphql = request.is_some_and(|r| matches!(r.body, Body::GraphQl { .. }));
        let graphql_errors = if is_graphql {
            response.graphql_errors()
        } else {
            0
        };
        Self {
            response,
            section: Section::Body,
            raw: false,
            viewers,
            image: image.map(|image| image.map(PictureView::new)),
            captured: Vec::new(),
            is_token_refused: false,
            graphql_errors,
            search: None,
            focus_search: false,
            filter: None,
            target: TargetCache::default(),
            from_history: None,
        }
    }
}

impl Shown {
    pub fn open_search(&mut self) {
        self.section = Section::Body;
        self.search.get_or_insert_default();
        self.focus_search = true;
    }

    fn close_search(&mut self) {
        self.search = None;
        if let Some((pretty, raw)) = &mut self.viewers {
            pretty.find("");
            raw.find("");
        }
        if let Some((viewer, _)) = self.filter.as_mut().and_then(FilterBar::matches) {
            viewer.find("");
        }
    }

    fn can_filter(&self) -> bool {
        let is_whole = !self.response.body.truncated && !self.response.body.bytes.is_empty();
        let is_json = |(pretty, _): &(Viewer, Viewer)| json_filter::has_paths(pretty.document());
        is_whole && self.viewers.as_ref().is_some_and(is_json)
    }

    fn open_filter(&mut self, ui: &Ui, path: String) {
        match (&mut self.filter, &self.viewers) {
            (Some(filter), _) => filter.set_path(path),
            (None, Some((pretty, _))) => {
                self.filter = Some(FilterBar::new(ui, pretty.document(), path));
            }
            (None, None) => {}
        }
    }

    /// Adds results of rules that ran again.
    pub fn update_captured(&mut self, results: Vec<(String, Result<Source, String>)>) {
        for (name, result) in results {
            match self.captured.iter_mut().find(|(known, _)| *known == name) {
                Some(known) => known.1 = result,
                None => self.captured.push((name, result)),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Save,
    Download,
    SendAnyway,
    GetToken,
    UseAsVariable(Location),
    /// Shows what the request answered before.
    History,
}

/// Shows why there is no response, and what can help.
pub fn failure(ui: &mut Ui, error: &str) {
    let color = theme::error(ui.visuals().dark_mode);
    let is_locked = fields::scopes(ui.ctx()).is_locked;
    message(ui, |ui| {
        ui.add(Label::new(RichText::new(error).color(color)).wrap());
        // Older servers do not say more when the certificate is missing.
        let is_unclear = error.contains("HandshakeFailure");
        if is_unclear {
            ui.weak("The server may require a client certificate.");
        }
        let is_about_certificates = [NEEDS_CERTIFICATE, MAY_NEED_CERTIFICATE, REFUSES_CERTIFICATE];
        if is_unclear
            || is_about_certificates
                .iter()
                .any(|text| error.contains(text))
        {
            ui.weak(if is_locked {
                "Unlock your secrets first, so askpad can use your certificates."
            } else {
                "Certificates belong to a collection. Add or check yours in its settings."
            });
        }
    });
}

/// Opens the history of a request, if it has a file. Returns whether it was clicked.
pub fn history_button(ui: &mut Ui, is_saved: bool) -> bool {
    let is_locked = fields::scopes(ui.ctx()).is_locked;
    is_saved
        && button_unless(ui, is_locked, "History")
            .on_hover_text("What this request answered before")
            .accessible_name("History of this request")
            .clicked()
}

/// Shows the request in the place of the response while there is none. Returns whether it
/// did.
fn without_response(
    ui: &mut Ui,
    state: &ResponseState,
    view: &mut SentView,
    is_saved: bool,
    action: &mut Option<Action>,
) -> bool {
    let (name, has_failed) = match state {
        ResponseState::Empty => ("Canceled", true),
        ResponseState::Loading { .. } => ("Waiting", false),
        ResponseState::Failed(_) => ("Error", true),
        _ => return false,
    };
    ui.horizontal(|ui| {
        ui.selectable_value(&mut view.is_open, false, name);
        ui.selectable_value(&mut view.is_open, true, "Request");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if history_button(ui, is_saved) {
                *action = Some(Action::History);
            }
        });
    });
    if view.is_open {
        sent_panel::ui(ui, view, has_failed);
    }
    view.is_open
}

/// The same button for a view without a bar.
pub fn centered_history_button(ui: &mut Ui, is_saved: bool) -> Option<Action> {
    let button = |ui: &mut Ui| {
        ui.add_space(8.0);
        history_button(ui, is_saved)
    };
    let is_clicked = ui.vertical_centered(button).inner;
    is_clicked.then_some(Action::History)
}

pub fn ui(ui: &mut Ui, tab: &mut Tab) -> Option<Action> {
    let is_saved = tab.source.is_some();
    let mut sent = tab.sent_view.as_deref_mut();
    let mut history = None;
    if let Some(view) = &mut sent
        && without_response(ui, &tab.response, view, is_saved, &mut history)
    {
        return history;
    }
    let has_bar = sent.is_some();
    let action = match &mut tab.response {
        ResponseState::Empty => {
            message(ui, |ui| {
                ui.weak(if sent.is_some() {
                    "The request was canceled"
                } else {
                    "Send the request to see the response"
                });
            });
            centered_history_button(ui, is_saved && !has_bar)
        }
        ResponseState::Loading { since, .. } => {
            let elapsed = since.elapsed();
            message(ui, |ui| {
                ui.spinner();
                ui.weak(format!("{:.1} s", elapsed.as_secs_f32()));
            });
            ui.request_repaint_after(Duration::from_millis(100));
            None
        }
        ResponseState::Failed(error) => {
            failure(ui, error);
            let mut action = None;
            if error.contains(NEEDS_LOGIN) {
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    if ui.button("Get token").clicked() {
                        action = Some(Action::GetToken);
                    }
                });
            }
            action.or(centered_history_button(ui, is_saved && !has_bar))
        }
        ResponseState::Blocked(problems) => {
            let mut action = None;
            let color = theme::warning(ui.visuals().dark_mode);
            message(ui, |ui| {
                ui.strong("Not sent");
                for problem in problems.iter() {
                    ui.colored_label(color, problem.to_string());
                }
                ui.add_space(8.0);
                if ui
                    .button("Send anyway")
                    .on_hover_text("Sends the text as it is written")
                    .clicked()
                {
                    action = Some(Action::SendAnyway);
                }
            });
            action.or(centered_history_button(ui, is_saved))
        }
        ResponseState::Socket(view) => socket_panel::ui(ui, view, is_saved),
        ResponseState::Stream(view) => stream_panel::ui(ui, view, sent, is_saved),
        ResponseState::Done(shown) => done(ui, shown, sent, tab.download.is_some(), is_saved),
    };
    history.or(action)
}

pub fn message(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.35).max(0.0));
        add_contents(ui);
    });
}

pub fn status(ui: &mut Ui, response: &Response) {
    let text = format!("{} {}", response.status, response.reason);
    let color = theme::status_color(response.status, ui.visuals().dark_mode);
    ui.label(RichText::new(text.trim_end()).strong().color(color));
}

/// Shows what happened to the variables that are taken from a response.
pub fn captures(ui: &mut Ui, captured: &[(String, Result<Source, String>)]) {
    if captured.is_empty() {
        return;
    }
    let dark = ui.visuals().dark_mode;
    ui.horizontal_wrapped(|ui| {
        for (name, result) in captured {
            match result {
                Ok(source) => ui
                    .label(RichText::new(format!("✔ {name}")).color(theme::success(dark)))
                    .on_hover_text(format!("Saved in: {source}")),
                Err(problem) => {
                    ui.colored_label(theme::warning(dark), format!("⚠ {name}: {problem}"))
                }
            };
        }
    });
}

fn done(
    ui: &mut Ui,
    shown: &mut Shown,
    sent: Option<&mut SentView>,
    downloading: bool,
    is_saved: bool,
) -> Option<Action> {
    let mut action = None;
    let can_filter = shown.can_filter() && !shown.raw;
    let response = &shown.response;
    let is_filtered = can_filter && shown.filter.as_mut().is_some_and(|f| f.matches().is_some());
    let dark = ui.visuals().dark_mode;
    ui.horizontal(|ui| {
        status(ui, response);
        if shown.graphql_errors > 0 {
            let count = shown.graphql_errors;
            let end = if count == 1 { "" } else { "s" };
            ui.colored_label(theme::error(dark), format!("{count} GraphQL error{end}"));
        }
        ui.weak(duration(response.total)).on_hover_text(format!(
            "Headers after {}, {}",
            duration(response.first_byte),
            response.http_version
        ));
        ui.weak(size(response.body.received as u64)).on_hover_text(
            if response.body.received == response.body.bytes.len() {
                "Size of the body".to_owned()
            } else {
                format!("{} decompressed", size(response.body.bytes.len() as u64))
            },
        );
        if let Some(time) = &shown.from_history {
            ui.weak(format!("From {time}"));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let (save, copy) = if is_filtered {
                ("Save the whole body", "Copy what the filter shows")
            } else {
                ("Save the body", "Copy the body")
            };
            if ui.button("Save").on_hover_text(save).clicked() {
                action = Some(Action::Save);
            }
            if let Some((pretty, raw)) = &shown.viewers
                && ui.button("Copy").on_hover_text(copy).clicked()
            {
                let filtered = shown.filter.as_mut().and_then(FilterBar::matches);
                let viewer = match filtered {
                    Some((viewer, _)) if is_filtered => viewer,
                    _ if shown.raw => raw,
                    _ => pretty,
                };
                ui.copy_text(viewer.document().text().to_owned());
            }
            if history_button(ui, is_saved) {
                action = Some(Action::History);
            }
        });
    });
    let mut toggle_filter = false;
    let mut chosen = None;
    let mut has_room = true;
    ui.horizontal(|ui| {
        ui.selectable_value(&mut shown.section, Section::Body, "Body");
        let headers = format!("Headers {}", response.headers.len());
        ui.selectable_value(&mut shown.section, Section::Headers, headers);
        if sent.is_some() {
            ui.selectable_value(&mut shown.section, Section::Request, "Request")
                .on_hover_text("What was sent");
        }
        let formatted = response
            .body
            .text
            .as_ref()
            .is_some_and(|text| !std::sync::Arc::ptr_eq(&text.pretty, &text.raw));
        if shown.section == Section::Body {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if formatted {
                    ui.selectable_value(&mut shown.raw, true, "Raw");
                    ui.selectable_value(&mut shown.raw, false, "Pretty");
                }
                if can_filter && let Some((pretty, _)) = &shown.viewers {
                    toggle_filter = ui
                        .selectable_label(shown.filter.is_some(), "Filter")
                        .on_hover_text("Show only what a JSONPath matches")
                        .clicked();
                    let filtered = shown.filter.as_mut().and_then(FilterBar::matches);
                    let (viewer, matches) = match filtered {
                        Some((viewer, matches)) => (&*viewer, Some(&*matches)),
                        None => (pretty, None),
                    };
                    ui.add_enabled_ui(viewer.place().is_some(), |ui| {
                        ui.menu_button("Value ⏷", |ui| {
                            chosen = json_filter::menu(ui, viewer, matches, &mut shown.target);
                        })
                        .response
                        .on_hover_text("Use the value that you clicked or found")
                        .on_disabled_hover_text("Click or find a value in the body first");
                    });
                }
                has_room = ui.available_width() >= FOLD_MENU_WIDTH;
                if has_room {
                    let (viewers, filter) = (&mut shown.viewers, &mut shown.filter);
                    viewer_menu(ui, viewer_of(viewers, filter, is_filtered, shown.raw));
                }
            });
        }
    });
    if shown.section == Section::Body && !has_room {
        ui.with_layout(Layout::top_down(Align::Max), |ui| {
            let (viewers, filter) = (&mut shown.viewers, &mut shown.filter);
            viewer_menu(ui, viewer_of(viewers, filter, is_filtered, shown.raw));
        });
    }

    if shown.is_token_refused {
        ui.horizontal(|ui| {
            ui.colored_label(theme::warning(dark), "The token was refused");
            // Sending again is left to the user, because it can change something twice.
            if ui.button("Get a new token").clicked() {
                action = Some(Action::GetToken);
            }
        });
    }
    captures(ui, &shown.captured);
    let mut close_search = false;
    let mut close_filter = false;
    match shown.section {
        Section::Headers => headers(ui, response),
        Section::Request => {
            if let Some(view) = sent {
                sent_panel::ui(ui, view, false);
            }
        }
        Section::Body => {
            if response.body.truncated {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        theme::warning(dark),
                        format!("Only the first {} are shown.", size(MAX_BODY_BYTES as u64)),
                    );
                    if downloading {
                        ui.spinner();
                    } else if ui
                        .button("Send again and save to a file")
                        .on_hover_text("The request runs a second time")
                        .clicked()
                    {
                        action = Some(Action::Download);
                    }
                });
            }
            if let Some(problem) = &response.body.problem {
                ui.colored_label(theme::warning(dark), problem);
            }
            match &mut shown.viewers {
                _ if response.body.bytes.is_empty() => message(ui, |ui| {
                    ui.weak("The body is empty");
                }),
                Some((pretty, raw)) => {
                    let mut filtered = None;
                    if can_filter && let Some(filter) = &mut shown.filter {
                        close_filter = !filter.ui(ui);
                        filtered = filter.matches();
                    }
                    let (viewer, matches) = match filtered {
                        Some((viewer, matches)) => (viewer, Some(&*matches)),
                        None if shown.raw => (raw, None),
                        None => (pretty, None),
                    };
                    if let Some(text) = &mut shown.search {
                        let focus = std::mem::take(&mut shown.focus_search);
                        let name = "Find in the response";
                        close_search = !search_bar(ui, text, viewer, name, focus).is_open;
                    }
                    if matches.is_some_and(|matches| matches.total == 0) {
                        message(ui, |ui| {
                            ui.weak("Nothing matches this path");
                        });
                    } else {
                        let text = egui::Frame::new()
                            .fill(ui.visuals().extreme_bg_color)
                            .corner_radius(4)
                            .inner_margin(egui::Margin::symmetric(0, 6))
                            .show(ui, |ui| viewer.ui(ui))
                            .inner;
                        if can_filter {
                            text.context_menu(|ui| {
                                let target = &mut shown.target;
                                chosen = json_filter::menu(ui, viewer, matches, target);
                            });
                        }
                    }
                }
                None => match &mut shown.image {
                    Some(Ok(picture)) => picture.ui(ui),
                    image => message(ui, |ui| {
                        let kind = response.header("content-type").unwrap_or("unknown type");
                        ui.weak(format!("Binary data, {kind}"));
                        if let Some(Err(problem)) = image {
                            ui.add(Label::new(RichText::new(problem.as_str()).weak()).wrap());
                        }
                    }),
                },
            }
        }
    }
    if close_search {
        shown.close_search();
    }
    match (toggle_filter, shown.filter.is_some()) {
        (true, false) => shown.open_filter(ui, String::new()),
        (true, true) => shown.filter = None,
        (false, _) if close_filter => shown.filter = None,
        _ => {}
    }
    match chosen {
        Some(json_filter::Action::Filter(path)) => shown.open_filter(ui, path),
        Some(json_filter::Action::UseAsVariable(location)) => {
            action = Some(Action::UseAsVariable(location));
        }
        None => {}
    }
    action
}

/// The view that is shown.
fn viewer_of<'a>(
    viewers: &'a mut Option<(Viewer, Viewer)>,
    filter: &'a mut Option<FilterBar>,
    is_filtered: bool,
    is_raw: bool,
) -> Option<&'a mut Viewer> {
    let filter = filter.as_mut().filter(|_| is_filtered);
    if let Some((viewer, _)) = filter.and_then(FilterBar::matches) {
        return Some(viewer);
    }
    let (pretty, raw) = viewers.as_mut()?;
    Some(if is_raw { raw } else { pretty })
}

fn viewer_menu(ui: &mut Ui, shown: Option<&mut Viewer>) {
    let Some(viewer) = shown.filter(|viewer| viewer.can_fold()) else {
        return;
    };
    match fold_menu(ui).1 {
        Some(Folding::All) => viewer.fold_all(),
        Some(Folding::None) => viewer.unfold_all(),
        None => {}
    }
}

/// What was chosen in a [`fold_menu`].
pub enum Folding {
    All,
    None,
}

/// The menu for a response and for the body of a request, with its button.
pub fn fold_menu(ui: &mut Ui) -> (egui::Response, Option<Folding>) {
    let mut chosen = None;
    let button = ui.menu_button("Fold ⏷", |ui| {
        if ui.button("Fold all").clicked() {
            chosen = Some(Folding::All);
        }
        if ui.button("Unfold all").clicked() {
            chosen = Some(Folding::None);
        }
    });
    let button = button.response.on_hover_text("Fold objects and lists");
    (button, chosen)
}

/// A view of a text that a search bar can search.
pub trait Searched {
    /// Called in every frame.
    fn find(&mut self, needle: &str);
    fn step(&mut self, forward: bool);
    /// Such as "2 of 7".
    fn position(&self) -> String;
}

impl Searched for Viewer {
    fn find(&mut self, needle: &str) {
        self.find(needle);
    }

    fn step(&mut self, forward: bool) {
        self.step(forward);
    }

    fn position(&self) -> String {
        self.position()
    }
}

/// A search bar after it was drawn.
pub struct Bar {
    /// Whether it stays open.
    pub is_open: bool,
    /// Whether its field or one of its buttons has the focus.
    pub has_focus: bool,
    /// Whether one of its buttons was clicked.
    pub clicked: bool,
    pub field: Id,
}

/// `name` is the one of the field, for screen readers.
pub fn search_bar(
    ui: &mut Ui,
    text: &mut String,
    searched: &mut impl Searched,
    name: &str,
    focus: bool,
) -> Bar {
    ui.horizontal(|ui| {
        // The rest is for the buttons and the count.
        let width = (ui.available_width() - 230.0).clamp(80.0, 200.0);
        let field = ui.add(
            TextEdit::singleline(text)
                .hint_text("Find")
                .desired_width(width)
                .return_key(None),
        );
        let field = field.accessible_name(name);
        if focus {
            field.request_focus();
        }
        searched.find(text);
        let (enter, shift, escape) = ui.input(|input| {
            (
                input.key_pressed(Key::Enter),
                input.modifiers.shift,
                input.key_pressed(Key::Escape),
            )
        });
        let has_focus = field.has_focus();
        if has_focus && enter {
            searched.step(!shift);
        }
        let mut bar = Bar {
            is_open: true,
            has_focus: field.has_focus(),
            clicked: false,
            field: field.id,
        };
        let mut button = |ui: &mut Ui, text: &str, name: &str| {
            let button = ui.button(text).on_hover_text(name);
            bar.has_focus |= button.has_focus();
            bar.clicked |= button.clicked();
            button.accessible_name(name).clicked()
        };
        if button(ui, "⏶", "Previous") {
            searched.step(false);
        }
        if button(ui, "⏷", "Next") {
            searched.step(true);
        }
        if !text.is_empty() {
            ui.weak(searched.position());
        }
        if button(ui, "✖", "Close search") || escape && (has_focus || field.lost_focus()) {
            bar.is_open = false;
        }
        bar
    })
    .inner
}

pub fn headers(ui: &mut Ui, response: &Response) {
    ScrollArea::vertical()
        .id_salt("response-headers")
        .auto_shrink(false)
        .show(ui, |ui| {
            // The rest can contain a key.
            match response.url.split_once('?') {
                Some((start, _)) => {
                    ui.horizontal(|ui| {
                        let shown = reveal_button(ui, "the whole address", &response.url);
                        let short = format!("{start}?…");
                        let text = if shown { &response.url } else { &short };
                        ui.add(Label::new(RichText::new(text).weak()).wrap());
                    });
                }
                None => {
                    ui.weak(&response.url);
                }
            }
            ui.add_space(4.0);
            let font = TextStyle::Monospace.resolve(ui.style());
            let char_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));
            let headers = response.headers.iter();
            let longest = headers.map(|(name, _)| name.chars().count()).max();
            let names_width = (longest.unwrap_or(0) as f32 * char_width).ceil() + 1.0;
            let names_width = names_width.min(ui.available_width() * 0.55);
            ui.spacing_mut().item_spacing.y = 0.0;
            // Not a grid: it wraps the names at its smallest width, and puts values with
            // many lines over the next row.
            for (index, (name, value)) in response.headers.iter().enumerate() {
                let stripe = if index % 2 == 1 {
                    ui.visuals().faint_bg_color
                } else {
                    Color32::TRANSPARENT
                };
                let row = egui::Frame::new().fill(stripe);
                row.inner_margin(Margin::symmetric(2, 7)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    header_row(ui, name, value, names_width);
                });
            }
        });
}

fn header_row(ui: &mut Ui, name: &str, value: &str, name_width: f32) {
    let copy = |ui: &mut Ui, text: &str, strong: bool| {
        let mut rich = RichText::new(text).text_style(TextStyle::Monospace);
        if strong {
            rich = rich.color(theme::info(ui.visuals().dark_mode));
        }
        ui.add(Label::new(rich).wrap().sense(Sense::click()))
    };
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(name_width);
            copy(ui, name, true);
        });
        ui.add_space(8.0);
        let is_secret = is_secret_header(name, value);
        let is_shown = !is_secret || reveal_button(ui, name, value);
        let text = if is_shown { value } else { DOTS };
        if copy(ui, text, false)
            .on_hover_text("Click to copy")
            .clicked()
        {
            ui.copy_text(value.to_owned());
        }
    });
}

pub fn duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    match millis {
        0..1000 => format!("{millis} ms"),
        1000..60_000 => format!("{:.2} s", duration.as_secs_f64()),
        _ => format!("{} min {} s", millis / 60_000, millis / 1000 % 60),
    }
}

pub fn size(bytes: u64) -> String {
    match bytes {
        0..1000 => format!("{bytes} B"),
        1000..1_000_000 => format!("{:.1} kB", bytes as f64 / 1e3),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}
