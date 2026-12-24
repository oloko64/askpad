//! Input fields shared by all editors.

use askpad_core::{
    json::{self, Token},
    model::KeyValue,
};
use eframe::egui::{
    self, Button, Color32, Response, RichText, TextBuffer, TextEdit, TextFormat, TextStyle, Ui,
    text::LayoutJob,
};

use crate::viewer::token_color;

/// Highlighting runs over the whole text on every change, so it stops here.
const MAX_HIGHLIGHTED_BYTES: usize = 300_000;

pub fn text_field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    ui.add(
        TextEdit::singleline(text)
            .hint_text(RichText::new(hint).weak())
            .font(TextStyle::Monospace)
            .margin(egui::Margin::symmetric(7, 5))
            .desired_width(width - 14.0),
    )
}

pub fn secret_field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    let id = ui.next_auto_id().with("reveal");
    let mut reveal = ui.data(|data| data.get_temp::<bool>(id).unwrap_or(false));
    ui.horizontal(|ui| {
        let response = ui.add(
            TextEdit::singleline(text)
                .hint_text(RichText::new(hint).weak())
                .font(TextStyle::Monospace)
                .margin(egui::Margin::symmetric(7, 5))
                .password(!reveal)
                .desired_width(width - 14.0 - 60.0),
        );
        if ui.selectable_label(reveal, "Show").clicked() {
            reveal = !reveal;
            ui.data_mut(|data| data.insert_temp(id, reveal));
        }
        response
    })
    .inner
}

/// A multi-line editor that fills the available space.
pub fn code_field(ui: &mut Ui, name: &str, text: &mut String, hint: &str, json: bool) -> Response {
    let mut layouter = |ui: &Ui, text: &dyn TextBuffer, wrap_width: f32| {
        let mut job = highlight(ui, text.as_str(), json);
        job.wrap.max_width = wrap_width;
        ui.fonts_mut(|fonts| fonts.layout_job(job))
    };
    egui::ScrollArea::vertical()
        .id_salt(name)
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.add_sized(
                ui.available_size(),
                TextEdit::multiline(text)
                    .hint_text(RichText::new(hint).weak())
                    .font(TextStyle::Monospace)
                    .margin(egui::Margin::same(8))
                    .lock_focus(true)
                    .desired_width(f32::INFINITY)
                    .layouter(&mut layouter),
            )
            .accessible_name(name)
        })
        .inner
}

fn highlight(ui: &Ui, text: &str, json: bool) -> LayoutJob {
    let font = TextStyle::Monospace.resolve(ui.style());
    let plain = ui.visuals().text_color();
    let format = |color: Color32| TextFormat::simple(font.clone(), color);
    if !json || text.len() > MAX_HIGHLIGHTED_BYTES {
        return LayoutJob::single_section(text.to_owned(), format(plain));
    }
    let mut job = LayoutJob::default();
    for (token, range) in json::tokens(text, false) {
        let color = match token {
            Token::Text | Token::Punctuation => plain,
            _ => token_color(token, ui.visuals().dark_mode).unwrap_or(plain),
        };
        job.append(&text[range], 0.0, format(color));
    }
    job
}

pub fn remove_button(ui: &mut Ui, label: &str) -> bool {
    ui.add(Button::new(RichText::new("✕").weak()).frame(false))
        .on_hover_text(label)
        .clicked()
}

/// A table of names and values. The empty row at the end becomes a real one as
/// soon as something is typed into it.
pub fn key_value_table(ui: &mut Ui, id: &str, rows: &mut Vec<KeyValue>, value_hint: &str) -> bool {
    let mut changed = false;
    let mut removed = None;
    ui.push_id(id, |ui| {
        let count = rows.len();
        for index in 0..=count {
            let mut blank = KeyValue::default();
            let is_blank = index == count;
            let row = if is_blank {
                &mut blank
            } else {
                &mut rows[index]
            };
            let edited = ui
                .push_id(index, |ui| {
                    ui.horizontal(|ui| {
                        let mut edited = false;
                        ui.add_enabled_ui(!is_blank, |ui| {
                            edited |= ui
                                .checkbox(&mut row.enabled, "")
                                .accessible_name("Use this row")
                                .changed();
                        });
                        let space = ui.available_width() - 34.0;
                        let name_width = (space * 0.38).floor();
                        ui.scope(|ui| {
                            if !row.enabled {
                                ui.set_opacity(0.5);
                            }
                            edited |= text_field(ui, &mut row.name, "Name", name_width).changed();
                            edited |= text_field(
                                ui,
                                &mut row.value,
                                value_hint,
                                space - name_width - 6.0,
                            )
                            .changed();
                        });
                        if !is_blank && remove_button(ui, "Remove row") {
                            removed = Some(index);
                        }
                        edited
                    })
                    .inner
                })
                .inner;
            changed |= edited;
            if is_blank && edited {
                rows.push(blank);
            }
        }
    });
    if let Some(index) = removed {
        rows.remove(index);
        changed = true;
    }
    changed
}
