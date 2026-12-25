//! Shows a response with server-sent events while they arrive.

use askpad_core::{log::State, stream::Stream, variables::Source};
use eframe::egui::{Align, Layout, Ui};

use crate::{
    message_list::{self, MessageList},
    response_panel::{self, Action},
    socket_panel::running_time,
};

pub struct StreamView {
    pub stream: Stream,
    /// What happened to the variables that are taken from the headers.
    captured: Vec<(String, Result<Source, String>)>,
    shows_headers: bool,
    events: MessageList,
}

impl StreamView {
    pub fn new(stream: Stream, captured: Vec<(String, Result<Source, String>)>) -> Self {
        Self {
            stream,
            captured,
            shows_headers: false,
            events: MessageList::default(),
        }
    }
}

pub fn ui(ui: &mut Ui, view: &mut StreamView) -> Option<Action> {
    let StreamView {
        stream,
        captured,
        shows_headers,
        events,
    } = view;
    let response = &stream.response;
    let mut action = None;
    ui.horizontal(|ui| {
        response_panel::status(ui, response);
        let log = stream.log();
        if let State::Open { since } = &log.state {
            ui.strong("Receiving");
            running_time(ui, *since);
        } else {
            ui.strong("Closed");
        }
        message_list::dropped(ui, &log);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .button("Save")
                .on_hover_text("Save the events in this list")
                .clicked()
            {
                action = Some(Action::Save);
            }
        });
    });
    response_panel::captures(ui, captured);
    let is_headers = *shows_headers;
    let tabs = |ui: &mut Ui| {
        ui.selectable_value(shows_headers, false, "Events");
        let headers = format!("Headers {}", response.headers.len());
        ui.selectable_value(shows_headers, true, headers);
    };
    if is_headers {
        ui.horizontal(tabs);
        response_panel::headers(ui, response);
    } else {
        events.bar(ui, || stream.log(), tabs);
        events.ui(ui, stream.log());
    }
    action
}
