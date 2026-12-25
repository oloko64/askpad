//! Shows the request that was sent, and what each redirect changed. Its secrets are hidden
//! until a click, and again with the next send.

use askpad_core::sent::{
    BodyDocuments, Change, HeaderChange, MAX_SHOWN_BYTES, Sent, SentBody, Step, Text,
};
use eframe::egui::{
    self, Align, Button, Color32, Label, Layout, Margin, RichText, ScrollArea, Sense, TextStyle, Ui,
};

use crate::{response_panel::size, theme, viewer::Viewer};

const MAX_PATH_CHARS: usize = 32;
const MIN_BODY_HEIGHT: f32 = 120.0;
/// With less room, the body scrolls together with the rest.
const MIN_SPLIT_HEIGHT: f32 = 320.0;

pub struct SentView {
    pub sent: Sent,
    /// Whether it is shown while there is no response.
    pub is_open: bool,
    /// The chosen step, or the last one, which the response belongs to.
    step: Option<usize>,
    /// Belongs to this send only, and is never saved.
    shows_secrets: bool,
    /// The body with and without its secrets. Made when it is shown for the first time.
    body: Option<BodyView>,
}

struct BodyView {
    sent: Viewer,
    hidden: Viewer,
    is_cut: bool,
}

impl SentView {
    pub fn new(sent: Sent) -> Self {
        Self {
            sent,
            is_open: false,
            step: None,
            shows_secrets: false,
            body: None,
        }
    }
}

/// `has_failed` is for a request without a response.
pub fn ui(ui: &mut Ui, view: &mut SentView, has_failed: bool) {
    let dark = ui.visuals().dark_mode;
    let last = view.sent.steps.len() - 1;
    let index = view.step.map_or(last, |step| step.min(last));
    ui.horizontal(|ui| {
        let label = if view.shows_secrets {
            "Hide secrets"
        } else {
            "Show secrets"
        };
        if ui
            .add(Button::new(label).selected(view.shows_secrets))
            .on_hover_text("They are hidden again with the next send")
            .clicked()
        {
            view.shows_secrets = !view.shows_secrets;
        }
        if view.shows_secrets {
            ui.colored_label(theme::warning(dark), "Secrets are visible");
        }
        if has_failed && !view.sent.is_sent {
            ui.weak("Not sent");
        } else if has_failed && index == last && view.sent.steps[last].status.is_none() {
            ui.weak("The server may not have received this");
        }
    });
    if last > 0 {
        steps(ui, view, index);
    }
    let text_size = match view.sent.body {
        SentBody::Text { size } if view.sent.steps[index].has_body => Some(size),
        _ => None,
    };
    let available = ui.available_height();
    let is_split = text_size.is_some() && available >= MIN_SPLIT_HEIGHT;
    let height = if is_split {
        available * 0.55
    } else {
        available
    };
    ScrollArea::vertical()
        .id_salt(("sent-request", is_split))
        .max_height(height)
        .auto_shrink([false, is_split])
        .show(ui, |ui| {
            overview(ui, &view.sent, index, view.shows_secrets);
            if let Some(size) = text_size.filter(|_| !is_split) {
                body(ui, view, size, Some(MIN_BODY_HEIGHT));
            }
        });
    if let Some(size) = text_size.filter(|_| is_split) {
        body(ui, view, size, None);
    }
}

fn steps(ui: &mut Ui, view: &mut SentView, index: usize) {
    let last = view.sent.steps.len() - 1;
    ui.horizontal_wrapped(|ui| {
        ui.weak("Steps");
        for (number, step) in view.sent.steps.iter().enumerate() {
            let url = step.url.get(view.shows_secrets);
            let mut label = format!(
                "{} {} {}",
                number + 1,
                step.method.get(view.shows_secrets),
                short_path(url)
            );
            if let Some(status) = step.status {
                label = format!("{label} · {status}");
            }
            let button = Button::selectable(number == index, label);
            if ui.add(button).on_hover_text(url).clicked() {
                view.step = (number != last).then_some(number);
            }
        }
    });
}

/// The path of an address, without its query.
fn short_path(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path = rest.find('/').map_or(rest, |start| &rest[start..]);
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    if path.chars().count() <= MAX_PATH_CHARS {
        return path.to_owned();
    }
    let start: String = path.chars().take(MAX_PATH_CHARS).collect();
    format!("{start}…")
}

fn request_line(ui: &mut Ui, step: &Step, change: Option<Change>, shown: bool) {
    let method = step.method.get(shown);
    let color = theme::method_color(method, ui.visuals().dark_mode);
    ui.horizontal_top(|ui| {
        sign(ui, change);
        ui.label(RichText::new(method).strong().color(color));
        copyable(ui, step.url.get(shown), None);
    });
}

/// The first column of a step after a redirect. `None` for the first step.
fn sign(ui: &mut Ui, change: Option<Change>) {
    let dark = ui.visuals().dark_mode;
    let (text, color) = match change {
        None => return,
        Some(Change::Same) => (" ", Color32::TRANSPARENT),
        Some(Change::Added) => ("+", theme::success(dark)),
        Some(Change::Removed) => ("−", theme::error(dark)),
    };
    ui.label(RichText::new(text).monospace().strong().color(color));
}

fn overview(ui: &mut Ui, sent: &Sent, index: usize, shown: bool) {
    let dark = ui.visuals().dark_mode;
    let step = &sent.steps[index];
    let previous = index.checked_sub(1).map(|index| &sent.steps[index]);
    match previous {
        Some(old) if old.method != step.method || old.url != step.url => {
            request_line(ui, old, Some(Change::Removed), shown);
            request_line(ui, step, Some(Change::Added), shown);
        }
        _ => request_line(ui, step, None, shown),
    }
    for warning in &sent.warnings {
        ui.colored_label(theme::warning(dark), format!("⚠ {warning}"));
    }
    if previous.is_none() && !sent.secrets.is_empty() {
        title(ui, "Secrets used");
        for secret in &sent.secrets {
            ui.label(format!("{} · {}", secret.name, secret.source));
        }
    }

    title(ui, "Sent headers");
    let user_name = sent.user_name.as_ref().map(|name| name.get(shown));
    let mut rows = sent.header_changes(index);
    // Otherwise a change can be out of sight.
    rows.sort_by_key(|row| row.change == Change::Same);
    let lengths = rows.iter();
    let longest = lengths.map(|row| row.header.name.get(shown).chars().count());
    let font = TextStyle::Monospace.resolve(ui.style());
    let char_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));
    let name_width = (longest.max().unwrap_or(0) as f32 * char_width).ceil() + 1.0;
    let name_width = name_width.min(ui.available_width() * 0.4);
    for (number, row) in rows.iter().enumerate() {
        striped(ui, number, |ui| {
            ui.horizontal_top(|ui| {
                sign(ui, previous.map(|_| row.change));
                header_row(ui, row, shown, name_width, user_name);
            });
        });
    }

    if !step.has_body {
        if previous.is_some_and(|previous| previous.has_body) {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                sign(ui, Some(Change::Removed));
                ui.strong("Sent body");
                ui.weak("Not sent again");
            });
        }
        return;
    }
    match &sent.body {
        SentBody::Empty | SentBody::Text { .. } => {}
        SentBody::File(path) => {
            title(ui, "Sent body");
            file(ui, path, shown);
        }
        SentBody::Parts(parts) => {
            title(ui, "Sent body");
            for (index, part) in parts.iter().enumerate() {
                striped(ui, index, |ui| {
                    ui.horizontal_top(|ui| {
                        copyable(ui, part.name.get(shown), Some(theme::info(dark)));
                        if part.is_file {
                            file(ui, &part.value, shown);
                        } else {
                            copyable(ui, part.value.get(shown), None);
                        }
                    });
                });
            }
        }
    }
}

fn title(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    ui.strong(text);
}

fn striped(ui: &mut Ui, index: usize, add_contents: impl FnOnce(&mut Ui)) {
    let fill = if index % 2 == 1 {
        ui.visuals().faint_bg_color
    } else {
        Color32::TRANSPARENT
    };
    let row = egui::Frame::new().fill(fill);
    row.inner_margin(Margin::symmetric(2, 3)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add_contents(ui);
    });
}

fn header_row(
    ui: &mut Ui,
    row: &HeaderChange,
    shown: bool,
    name_width: f32,
    user_name: Option<&str>,
) {
    let HeaderChange {
        header,
        change,
        reason,
    } = row;
    let dark = ui.visuals().dark_mode;
    let color = match change {
        Change::Same => theme::info(dark),
        Change::Added => theme::success(dark),
        Change::Removed => theme::error(dark),
    };
    ui.vertical(|ui| {
        ui.set_width(name_width);
        copyable(ui, header.name.get(shown), Some(color));
    });
    ui.vertical(|ui| {
        copyable(ui, header.value.get(shown), None);
        let is_authorization = header.name.get(true).eq_ignore_ascii_case("authorization");
        if let Some(name) = user_name.filter(|_| is_authorization) {
            ui.weak(format!("User name: {name}"));
        }
        if let Some(reason) = reason {
            ui.weak(*reason);
        }
        if header.is_added && *change != Change::Removed {
            ui.weak("Added by askpad");
        }
    });
}

fn file(ui: &mut Ui, path: &Text, shown: bool) {
    ui.weak("File");
    copyable(ui, path.get(shown), None);
}

/// Copies only what is on the screen.
fn copyable(ui: &mut Ui, text: &str, color: Option<Color32>) {
    let mut rich = RichText::new(text).text_style(TextStyle::Monospace);
    if let Some(color) = color {
        rich = rich.color(color);
    }
    let label = Label::new(rich).wrap().sense(Sense::click());
    if ui.add(label).on_hover_text("Click to copy").clicked() {
        ui.copy_text(text.to_owned());
    }
}

/// Without a `height`, the text fills the rest of the panel.
fn body(ui: &mut Ui, view: &mut SentView, bytes: usize, height: Option<f32>) {
    let body = view.body.get_or_insert_with(|| {
        let BodyDocuments {
            sent,
            hidden,
            is_cut,
        } = view.sent.documents();
        BodyView {
            sent: Viewer::new(sent),
            hidden: Viewer::new(hidden),
            is_cut,
        }
    });
    let viewer = if view.shows_secrets {
        &mut body.sent
    } else {
        &mut body.hidden
    };
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.strong("Sent body");
        ui.weak(size(bytes as u64));
        if body.is_cut {
            let shown = size(MAX_SHOWN_BYTES as u64);
            let color = theme::warning(ui.visuals().dark_mode);
            ui.colored_label(color, format!("Only the first {shown} are shown."));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let copy = ui.button("Copy").on_hover_text("Copy what is shown");
            if copy.accessible_name("Copy the sent body").clicked() {
                ui.copy_text(viewer.document().text().to_owned());
            }
        });
    });
    egui::Frame::new()
        .fill(ui.visuals().extreme_bg_color)
        .corner_radius(4)
        .inner_margin(Margin::symmetric(0, 6))
        .show(ui, |ui| {
            if let Some(height) = height {
                ui.set_max_height(height);
            }
            ui.push_id(("sent-body", view.shows_secrets), |ui| viewer.ui(ui));
        });
}
