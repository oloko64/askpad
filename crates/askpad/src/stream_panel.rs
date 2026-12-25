//! Shows a response with server-sent events while they arrive.

use askpad_core::{log::State, stream::Stream, variables::Source};
use eframe::egui::{Align, Layout, Ui};

use crate::{
    message_list::{self, MessageList},
    response_panel::{self, Action},
    sent_panel::{self, SentView},
    socket_panel::running_time,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Events,
    Headers,
    /// The request that was sent.
    Request,
}

pub struct StreamView {
    pub stream: Stream,
    /// What happened to the variables that are taken from the headers.
    captured: Vec<(String, Result<Source, String>)>,
    section: Section,
    events: MessageList,
}

impl StreamView {
    pub fn new(stream: Stream, captured: Vec<(String, Result<Source, String>)>) -> Self {
        Self {
            stream,
            captured,
            section: Section::Events,
            events: MessageList::default(),
        }
    }
}

pub fn ui(
    ui: &mut Ui,
    view: &mut StreamView,
    sent: Option<&mut SentView>,
    is_saved: bool,
) -> Option<Action> {
    let StreamView {
        stream,
        captured,
        section,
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
            if response_panel::history_button(ui, is_saved) {
                action = Some(Action::History);
            }
        });
    });
    response_panel::captures(ui, captured);
    let shown = *section;
    let has_request = sent.is_some();
    let tabs = |ui: &mut Ui| {
        ui.selectable_value(section, Section::Events, "Events");
        let headers = format!("Headers {}", response.headers.len());
        ui.selectable_value(section, Section::Headers, headers);
        if has_request {
            ui.selectable_value(section, Section::Request, "Request")
                .on_hover_text("What was sent");
        }
    };
    match (shown, sent) {
        (Section::Headers, _) => {
            ui.horizontal(tabs);
            response_panel::headers(ui, response);
        }
        (Section::Request, Some(view)) => {
            ui.horizontal(tabs);
            sent_panel::ui(ui, view, false);
        }
        _ => {
            events.bar(ui, || stream.log(), tabs);
            events.ui(ui, stream.log());
        }
    }
    action
}
