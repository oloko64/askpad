//! Input fields shared by all editors. They know the variables that can be used.

use std::{ops::Range, sync::Arc};

use askpad_core::{
    built_ins,
    document::Syntax,
    json::{self, Token},
    model::{KeyValue, Variable},
    variables::{Scopes, Source, references},
};
use eframe::egui::{
    self, Area, Button, Color32, Context, EventFilter, Frame, Galley, Id, Key, Margin, Modifiers,
    Order, Pos2, Response, RichText, Shape, TextBuffer, TextEdit, TextFormat, TextStyle, Ui, Vec2,
    text::{CCursor, CCursorRange, LayoutJob},
};

use crate::{
    body_search::{BodySearch, scroll_to},
    folded_body::{Drawn, Editor, FoldedBody},
    theme,
    viewer::{ARROW_WIDTH, gutter_width, paint_line_number, token_color},
};

/// Highlighting runs over the whole text on every change, so it stops here.
const MAX_HIGHLIGHTED_BYTES: usize = 300_000;
const MAX_SUGGESTIONS: usize = 8;
const REVEAL_WIDTH: f32 = 54.0;

/// Sets the variables that all fields drawn after this know.
pub fn set_scopes(ctx: &Context, scopes: Arc<Scopes>) {
    ctx.data_mut(|data| data.insert_temp(Id::unique("scopes"), scopes));
}

pub fn scopes(ctx: &Context) -> Arc<Scopes> {
    ctx.data(|data| data.get_temp(Id::unique("scopes")))
        .unwrap_or_default()
}

/// Sets whether the built-in variables are in the list of names.
pub fn suggest_built_ins(ctx: &Context, is_on: bool) {
    ctx.data_mut(|data| data.insert_temp(Id::unique("built-ins"), is_on));
}

pub fn suggests_built_ins(ctx: &Context) -> bool {
    ctx.data(|data| data.get_temp(Id::unique("built-ins")))
        .unwrap_or(true)
}

pub fn text_field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    edit(ui, text, Coloring::Variables, |edit| {
        edit.hint_text(RichText::new(hint).weak())
            .margin(egui::Margin::symmetric(7, 5))
            .desired_width(width - 14.0)
    })
}

/// A field that hides its text, unless it only names a variable.
pub fn secret_field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    let names_variable = !references(text).is_empty();
    let id = ui.next_auto_id().with("reveal");
    let mut reveal = ui.data(|data| data.get_temp::<bool>(id).unwrap_or(false));
    ui.horizontal(|ui| {
        let gap = ui.spacing().item_spacing.x;
        let coloring = if reveal || names_variable {
            Coloring::Variables
        } else {
            Coloring::Hidden
        };
        let button_width = if names_variable {
            0.0
        } else {
            REVEAL_WIDTH + gap
        };
        let response = edit(ui, text, coloring, |edit| {
            edit.hint_text(RichText::new(hint).weak())
                .margin(egui::Margin::symmetric(7, 5))
                .desired_width(width - 14.0 - button_width)
        });
        if names_variable {
            return response;
        }
        let button = Button::selectable(reveal, "Show").min_size(Vec2::new(REVEAL_WIDTH, 0.0));
        if ui.add(button).clicked() {
            reveal = !reveal;
            ui.data_mut(|data| data.insert_temp(id, reveal));
        }
        response
    })
    .inner
}

/// What is shown instead of a secret. Its length says nothing about the value.
pub const DOTS: &str = "••••••••";

/// A button that reveals a value. Returns whether it is shown now. Another value with the
/// same name is hidden again.
pub fn reveal_button(ui: &mut Ui, name: &str, value: &str) -> bool {
    let id = Id::unique("revealed").with((name, value));
    let mut shown = ui.data(|data| data.get_temp::<bool>(id).unwrap_or(false));
    let button = Button::selectable(shown, "Show").small();
    let button = ui.add(button).accessible_name(format!("Show {name}"));
    if button.clicked() {
        shown = !shown;
        ui.data_mut(|data| data.insert_temp(id, shown));
    }
    shown
}

/// How a [`code_field`] looks.
#[derive(Clone, Copy, Default)]
pub struct Code<'a> {
    /// For screen readers. It also tells the editors of a request apart.
    pub name: &'static str,
    pub hint: &'a str,
    pub is_json: bool,
    /// How the text can be folded, if it can.
    pub folds: Option<Syntax>,
    /// The line that has a problem, starting at 1.
    pub problem: Option<usize>,
}

/// The search bar moves an editor, and the usual ids depend on what is above.
pub fn editor_id(ui: &Ui, name: &str) -> Id {
    ui.make_persistent_id((name, "text"))
}

/// A multi-line editor with line numbers, folding and a search that fills the available space.
pub fn code_field(
    ui: &mut Ui,
    text: &mut String,
    search: &mut BodySearch,
    folded: &mut FoldedBody,
    code: Code,
) -> Response {
    let id = editor_id(ui, code.name);
    let got_focus = search.bar(ui, code.name, id, text);
    let mut folds = code
        .folds
        .map(|syntax| folded.editor(code.name, text, syntax));
    let coloring = if code.is_json {
        Coloring::Json
    } else {
        Coloring::Variables
    };
    egui::ScrollArea::vertical()
        .id_salt(code.name)
        .auto_shrink(false)
        .show(ui, |ui| {
            let size = ui.available_size();
            let font = TextStyle::Monospace.resolve(ui.style());
            let char_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));
            let arrows = if folds.is_some() { ARROW_WIDTH } else { 0.0 };
            let gutter = |text: &str| {
                let breaks = text.bytes().filter(|byte| *byte == b'\n').count();
                (gutter_width(breaks + 1, char_width) + arrows).ceil() as i8
            };
            let left = gutter(text);
            // The marks belong behind the text, but only the drawn text says where they are.
            let background = ui.painter().add(Shape::Noop);
            let Edited {
                response,
                galley,
                position,
            } = edit_kind(ui, id, text, coloring, true, folds.as_deref_mut(), |edit| {
                edit.hint_text(RichText::new(code.hint).weak())
                    .margin(Margin {
                        left,
                        ..Margin::same(8)
                    })
                    .background_color(Color32::TRANSPARENT)
                    .desired_width(f32::INFINITY)
                    .min_size(size)
            });
            if response.changed() && gutter(text) != left {
                ui.request_repaint();
            }
            if response.has_focus() {
                search.remember(ui, code.name);
            }
            if got_focus && let Some(cursor) = cursor(ui.ctx(), id) {
                scroll_to(ui, &galley, position, cursor.index.0);
            }
            let drawn = Drawn {
                galley: &galley,
                position,
            };
            if let Some(folds) = &mut folds {
                folds.keep_top(ui, drawn);
                folds.follow_cursor(ui, &response, text, drawn);
            }
            let visuals = ui.visuals();
            let corners = visuals.widgets.inactive.corner_radius;
            let color = visuals.text_edit_bg_color();
            let mut shapes = vec![Shape::rect_filled(response.rect, corners, color)];
            shapes.extend(search.marks(ui, code.name, text, drawn, folds.as_deref_mut()));
            ui.painter().set(background, shapes);

            let lines = visible_lines(ui, drawn);
            let problem = code.problem.map(|line| line - 1);
            for line in lines.iter().filter(|line| line.has_start) {
                let has_problem = problem.is_some_and(|problem| match &folds {
                    Some(folds) => folds.has_line(line.index, problem),
                    None => line.index == problem,
                });
                let color = if has_problem {
                    theme::warning(ui.visuals().dark_mode)
                } else {
                    ui.visuals().weak_text_color()
                };
                let place = Pos2::new(line.left - arrows, line.top);
                paint_line_number(ui.painter(), place, line.index + 1, &font, color);
            }
            if let Some(folds) = folds {
                folds.arrows(ui, &response, &lines, &font);
            }
            response.accessible_name(code.name)
        })
        .inner
}

/// A line of an editor that is on the screen. A long line has several rows.
pub struct VisibleLine {
    /// Starts at 0.
    pub index: usize,
    /// Whether its first row is on the screen too.
    has_start: bool,
    pub left: f32,
    pub top: f32,
    /// Of one row.
    pub height: f32,
    /// Behind its last character, at the top of that row.
    pub end: Pos2,
}

fn visible_lines(ui: &Ui, drawn: Drawn) -> Vec<VisibleLine> {
    let Drawn { galley, position } = drawn;
    let visible = ui.clip_rect().y_range();
    let rows = &galley.rows;
    let first = rows.partition_point(|row| position.y + row.max_y() < visible.min);
    let breaks = rows[..first].iter().filter(|row| row.ends_with_newline);
    let mut index = breaks.count();
    let mut lines: Vec<VisibleLine> = Vec::new();
    for (at, row) in rows.iter().enumerate().skip(first) {
        let place = position + row.pos.to_vec2();
        if place.y > visible.max {
            break;
        }
        // Folded lines have no height, and neither has an empty text.
        if row.height() > 0.0 || rows.len() == 1 {
            let end = place + Vec2::new(row.size.x, 0.0);
            match lines.last_mut().filter(|line| line.index == index) {
                Some(line) => line.end = end,
                None => lines.push(VisibleLine {
                    index,
                    has_start: at == 0 || rows[at - 1].ends_with_newline,
                    left: position.x,
                    top: place.y,
                    height: row.height(),
                    end,
                }),
            }
        }
        index += usize::from(row.ends_with_newline);
    }
    lines
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Coloring {
    Variables,
    Json,
    /// Shows dots.
    Hidden,
}

/// The list of names that is shown after `{{` was typed.
#[derive(Clone, Default, PartialEq)]
struct Suggestions {
    /// Where the name starts, in bytes.
    start: usize,
    names: Vec<String>,
    selected: usize,
    dismissed: bool,
}

fn edit(
    ui: &mut Ui,
    text: &mut String,
    coloring: Coloring,
    style: impl FnOnce(TextEdit) -> TextEdit,
) -> Response {
    let id = ui.next_auto_id().with("text");
    edit_kind(ui, id, text, coloring, false, None, style).response
}

/// A field after it was drawn, with the place of its text.
struct Edited {
    response: Response,
    galley: Arc<Galley>,
    position: Pos2,
}

fn edit_kind(
    ui: &mut Ui,
    id: Id,
    text: &mut String,
    coloring: Coloring,
    multiline: bool,
    mut folds: Option<&mut Editor>,
    style: impl FnOnce(TextEdit) -> TextEdit,
) -> Edited {
    let scopes = scopes(ui.ctx());
    let list_id = id.with("suggestions");
    let mut list: Option<Suggestions> = ui.data(|data| data.get_temp(list_id));
    let mut inserted = false;
    let is_open = list.as_ref().is_some_and(|list| !list.dismissed);
    if is_open && let Some(list) = &mut list {
        inserted = suggestion_keys(ui, id, text, list);
    }

    let mut layouter = |ui: &Ui, text: &dyn TextBuffer, wrap_width: f32| {
        let mut job = highlight(ui, text.as_str(), coloring, &scopes);
        job.wrap.max_width = if multiline { wrap_width } else { f32::INFINITY };
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        match &mut folds {
            Some(folds) => folds.layout(text.as_str(), galley),
            None => galley,
        }
    };
    let field = if multiline {
        TextEdit::multiline(text)
    } else {
        TextEdit::singleline(text)
    };
    let mut field = style(field.id(id).font(TextStyle::Monospace)).event_filter(EventFilter {
        horizontal_arrows: true,
        vertical_arrows: true,
        tab: is_open || multiline,
        escape: is_open,
    });
    if coloring == Coloring::Hidden {
        field = field.password(true);
    } else {
        field = field.layouter(&mut layouter);
    }
    let output = field.show(ui);
    let mut response = output.response.response.clone();
    let edited = |response| Edited {
        response,
        galley: output.galley.clone(),
        position: output.galley_pos,
    };
    if coloring == Coloring::Hidden {
        return edited(response);
    }

    if response.has_focus() {
        let cursor = output.cursor_range.and_then(|range| range.single());
        let built_ins = suggests_built_ins(ui.ctx());
        let new =
            cursor.and_then(|cursor| suggest(text, byte_index(text, cursor), &scopes, built_ins));
        list = match (new, list) {
            (Some(new), Some(old)) if new.start == old.start => Some(Suggestions {
                selected: if new.names == old.names {
                    old.selected
                } else {
                    0
                },
                dismissed: old.dismissed,
                ..new
            }),
            (new, _) => new,
        };
    } else if !response.lost_focus() {
        list = None;
    }
    if let Some(open) = &list
        && !open.dismissed
    {
        let start = CCursor::new(text[..open.start.min(text.len())].chars().count());
        let below = output.galley.pos_from_cursor(start).left_bottom();
        let position = output.galley_pos + below.to_vec2() + Vec2::new(0.0, 6.0);
        if let Some(index) = suggestion_list(ui, list_id, position, open, &scopes) {
            insert_name(ui.ctx(), id, text, open, index);
            response.request_focus();
            inserted = true;
            list = None;
        }
    }
    ui.data_mut(|data| match list {
        Some(list) => {
            data.insert_temp(list_id, list);
        }
        None => data.remove::<Suggestions>(list_id),
    });
    if inserted {
        response.mark_changed();
        ui.ctx().request_repaint();
    }

    if let Some(pointer) = response.hover_pos()
        && text.len() <= MAX_HIGHLIGHTED_BYTES
        && output
            .galley
            .rect
            .contains((pointer - output.galley_pos).to_pos2())
    {
        let cursor = output.galley.cursor_from_pos(pointer - output.galley_pos);
        let at = byte_index(text, cursor);
        let found = references(text)
            .into_iter()
            .find(|(range, _)| range.contains(&at));
        if let Some((_, name)) = found {
            let name = name.to_owned();
            response = response.on_hover_ui_at_pointer(|ui| describe(ui, &name, &scopes));
        }
    }
    edited(response)
}

/// The start of what is selected in a field. `None` if it never had the focus.
pub fn cursor(ctx: &Context, id: Id) -> Option<CCursor> {
    let selected = TextEdit::load_state(ctx, id)?.cursor.char_range()?;
    let [start, _] = selected.sorted_cursors();
    Some(start)
}

pub fn byte_index(text: &str, cursor: CCursor) -> usize {
    text.char_indices()
        .nth(cursor.index.0)
        .map_or(text.len(), |(index, _)| index)
}

/// Finds the names that fit to an unfinished `{{name` before the cursor.
fn suggest(text: &str, cursor: usize, scopes: &Scopes, built_ins: bool) -> Option<Suggestions> {
    let line = text[..cursor].rfind('\n').map_or(0, |at| at + 1);
    let start = line + text[line..cursor].rfind("{{")? + 2;
    let typed = &text[start..cursor];
    if typed.contains(['{', '}']) {
        return None;
    }
    let typed = typed.trim_start().to_lowercase();
    let is_closed = text[cursor..].starts_with("}}");
    let mut names: Vec<_> = scopes
        .names()
        .into_iter()
        .filter(|name| name.to_lowercase().contains(&typed))
        .filter(|name| built_ins || scopes.source(name).is_some())
        .collect();
    names.sort_by_key(|name| !name.to_lowercase().starts_with(&typed));
    if is_closed && names.iter().any(|name| name.to_lowercase() == typed) {
        return None;
    }
    names.truncate(MAX_SUGGESTIONS);
    (!names.is_empty()).then_some(Suggestions {
        start,
        names,
        ..Suggestions::default()
    })
}

/// Handles the keys that belong to the list. Returns whether a name was inserted.
fn suggestion_keys(ui: &Ui, id: Id, text: &mut String, list: &mut Suggestions) -> bool {
    if !ui.memory(|memory| memory.has_focus(id)) {
        return false;
    }
    let pressed = |key| ui.input_mut(|input| input.consume_key(Modifiers::NONE, key));
    let count = list.names.len();
    if pressed(Key::ArrowDown) {
        list.selected = (list.selected + 1) % count;
    }
    if pressed(Key::ArrowUp) {
        list.selected = (list.selected + count - 1) % count;
    }
    if pressed(Key::Escape) {
        list.dismissed = true;
    }
    if pressed(Key::Enter) || pressed(Key::Tab) {
        insert_name(ui.ctx(), id, text, list, list.selected);
        return true;
    }
    false
}

fn insert_name(ctx: &Context, id: Id, text: &mut String, list: &Suggestions, index: usize) {
    let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
    let cursor = state
        .cursor
        .char_range()
        .map_or(text.len(), |range| byte_index(text, range.primary));
    if list.start > cursor || !text.is_char_boundary(list.start) {
        return;
    }
    text.replace_range(list.start..cursor, &list.names[index]);
    let end = list.start + list.names[index].len();
    if !text[end..].starts_with("}}") {
        text.insert_str(end, "}}");
    }
    let cursor = CCursor::new(text[..end + 2].chars().count());
    state.cursor.set_char_range(Some(CCursorRange::one(cursor)));
    TextEdit::store_state(ctx, id, state);
}

/// Shows the names. Returns the one that was pressed.
fn suggestion_list(
    ui: &Ui,
    id: Id,
    position: egui::Pos2,
    list: &Suggestions,
    scopes: &Scopes,
) -> Option<usize> {
    let mut chosen = None;
    Area::new(id)
        .order(Order::Tooltip)
        .fixed_pos(position)
        .constrain(true)
        .show(ui.ctx(), |ui| {
            Frame::popup(ui.style()).inner_margin(4).show(ui, |ui| {
                ui.set_max_width(360.0);
                ui.spacing_mut().item_spacing.y = 1.0;
                for (index, name) in list.names.iter().enumerate() {
                    let source = scopes
                        .info(name)
                        .map_or_else(String::new, |info| info.source.to_string());
                    let row = Button::selectable(
                        index == list.selected,
                        (
                            RichText::new(name).monospace(),
                            RichText::new(source).small().weak(),
                        ),
                    );
                    // Pressing takes the focus from the field, so the click would come too late.
                    let row = ui.add(row);
                    if row.contains_pointer() && ui.input(|input| input.pointer.any_pressed()) {
                        chosen = Some(index);
                    }
                }
            });
        });
    chosen
}

fn describe(ui: &mut Ui, name: &str, scopes: &Scopes) {
    let dark = ui.visuals().dark_mode;
    let Some(info) = scopes.info(name) else {
        ui.colored_label(theme::error(dark), format!("{name} is not defined"));
        return;
    };
    if info.secret {
        ui.label("Secret value");
    } else if info.value.is_empty() {
        ui.weak("Empty");
    } else {
        let short: String = info.value.chars().take(300).collect();
        ui.monospace(short);
    }
    match built_ins::description(name).filter(|_| info.source == Source::BuiltIn) {
        Some(description) => ui.weak(format!("{description}. New for every use")),
        None => ui.weak(format!("From {}", info.source)),
    };
    for problem in &info.problems {
        ui.colored_label(theme::error(dark), problem.to_string());
    }
}

fn highlight(ui: &Ui, text: &str, coloring: Coloring, scopes: &Scopes) -> LayoutJob {
    let font = TextStyle::Monospace.resolve(ui.style());
    let dark = ui.visuals().dark_mode;
    let plain = ui.visuals().widgets.inactive.text_color();
    let format = |color: Color32| TextFormat::simple(font.clone(), color);
    if text.len() > MAX_HIGHLIGHTED_BYTES {
        return LayoutJob::single_section(text.to_owned(), format(plain));
    }

    let mut parts: Vec<(Range<usize>, TextFormat)> = Vec::new();
    if coloring == Coloring::Json {
        for (token, range) in json::tokens(text, false) {
            let color = match token {
                Token::Text | Token::Punctuation => plain,
                _ => token_color(token, dark).unwrap_or(plain),
            };
            parts.push((range, format(color)));
        }
    } else {
        parts.push((0..text.len(), format(plain)));
    }

    let variables = references(text);
    let mut job = LayoutJob::default();
    let mut variables = variables.iter().peekable();
    let mut at = 0;
    for (range, plain_format) in parts {
        while at < range.end {
            while variables
                .next_if(|(variable, _)| variable.end <= at)
                .is_some()
            {}
            let (end, format) = match variables.peek() {
                Some((variable, name)) if variable.start <= at => {
                    let is_known = scopes
                        .info(name)
                        .is_some_and(|info| info.problems.is_empty());
                    let color = if is_known {
                        theme::variable(dark)
                    } else {
                        theme::error(dark)
                    };
                    let mut format = format(color);
                    format.background = color.gamma_multiply(0.14);
                    (variable.end, format)
                }
                Some((variable, _)) => (variable.start.min(range.end), plain_format.clone()),
                None => (range.end, plain_format.clone()),
            };
            job.append(&text[at..end], 0.0, format);
            at = end;
        }
    }
    job
}

pub fn remove_button(ui: &mut Ui, label: &str) -> bool {
    ui.add(Button::new(RichText::new("✕").weak()).frame(false))
        .on_hover_text(label)
        .accessible_name(label)
        .clicked()
}

/// The parts of a table row.
pub struct Parts<'a> {
    enabled: &'a mut bool,
    name: &'a mut String,
    value: &'a mut String,
    secret: Option<&'a mut bool>,
}

/// Whether the variables in a table can be secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Secrets {
    None,
    /// New rows start as secret.
    Editable,
    /// Changing or removing one would lose its value.
    Locked,
}

pub trait Row: Default {
    fn parts(&mut self) -> Parts<'_>;
}

impl Row for KeyValue {
    fn parts(&mut self) -> Parts<'_> {
        Parts {
            enabled: &mut self.enabled,
            name: &mut self.name,
            value: &mut self.value,
            secret: None,
        }
    }
}

impl Row for Variable {
    fn parts(&mut self) -> Parts<'_> {
        Parts {
            enabled: &mut self.enabled,
            name: &mut self.name,
            value: &mut self.value,
            secret: Some(&mut self.secret),
        }
    }
}

/// A table of names and values. The empty row at the end becomes a real one as
/// soon as something is typed into it.
pub fn table<R: Row>(ui: &mut Ui, id: &str, rows: &mut Vec<R>, value_hint: &str, secrets: Secrets) {
    let mut removed = None;
    ui.push_id(id, |ui| {
        let count = rows.len();
        for index in 0..=count {
            let mut blank = R::default();
            if let Some(secret) = blank.parts().secret {
                *secret = secrets == Secrets::Editable;
            }
            let is_blank = index == count;
            let row = if is_blank {
                &mut blank
            } else {
                &mut rows[index]
            };
            let (edited, remove) = ui
                .push_id(index, |ui| {
                    table_row(ui, row.parts(), is_blank, value_hint, secrets)
                })
                .inner;
            if remove {
                removed = Some(index);
            }
            if is_blank && edited {
                rows.push(blank);
            }
        }
    });
    if let Some(index) = removed {
        rows.remove(index);
    }
}

/// Returns whether the text was edited and whether the row should go away.
fn table_row(
    ui: &mut Ui,
    row: Parts,
    is_blank: bool,
    value_hint: &str,
    secrets: Secrets,
) -> (bool, bool) {
    let mut edited = false;
    let mut remove = false;
    ui.horizontal(|ui| {
        let is_secret = row.secret.as_ref().is_some_and(|secret| **secret);
        if secrets == Secrets::Locked && is_secret {
            ui.disable();
        }
        ui.add_enabled_ui(!is_blank, |ui| {
            ui.checkbox(row.enabled, "").accessible_name("Use this row");
        });
        let secret = row.secret.filter(|_| secrets != Secrets::None);
        let buttons = if secret.is_some() { 66.0 } else { 34.0 };
        let space = ui.available_width() - buttons;
        let name_width = (space * 0.38).floor();
        let value_width = space - name_width - 6.0;
        let secret_hint = if secrets == Secrets::Locked {
            "Locked"
        } else {
            "Value on this computer"
        };
        ui.scope(|ui| {
            if !*row.enabled {
                ui.set_opacity(0.5);
            }
            edited |= text_field(ui, row.name, "Name", name_width).changed();
            edited |= if secret.as_ref().is_some_and(|secret| **secret) {
                secret_field(ui, row.value, secret_hint, value_width).changed()
            } else {
                text_field(ui, row.value, value_hint, value_width).changed()
            };
        });
        if is_blank {
            return;
        }
        if let Some(secret) = secret {
            let icon = if *secret { "🔒" } else { "🔓" };
            let button = Button::selectable(*secret, icon);
            if ui
                .add_enabled(secrets == Secrets::Editable, button)
                .on_hover_text("Secret: the value stays on this computer")
                .on_disabled_hover_text("Unlock your secrets first")
                .clicked()
            {
                *secret = !*secret;
            }
        }
        remove = remove_button(ui, "Remove row");
    });
    (edited, remove)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_names_for_unfinished_variables() {
        let mut scopes = Scopes::default();
        let variables = ["host", "bearer", "ghost"].map(|name| Variable::new(name, "x"));
        scopes.add(Source::Collection, &variables);
        let list = |text: &str, built_ins| {
            let cursor = text.find('|').unwrap();
            let list = suggest(&text.replace('|', ""), cursor, &scopes, built_ins);
            list.map(|list| list.names)
        };
        let names = |text: &str| list(text, true);
        assert_eq!(list("{{ho|", false).unwrap(), ["host", "ghost"]);
        assert_eq!(list("{{$|", false), None);
        let found = ["host", "ghost", "$randomPhoneNumber"];
        assert_eq!(names("a {{ho|").unwrap(), found);
        assert_eq!(names("{{|").unwrap().len(), MAX_SUGGESTIONS);
        assert_eq!(names("{{HO|}}").unwrap(), found);
        assert_eq!(names("{{host|}}"), None);
        assert_eq!(names("{{host}}|"), None);
        assert_eq!(names("{{zzz|"), None);
        assert_eq!(names("{{ho\n|"), None);
    }
}
