//! Shows a WebSocket connection and its messages.

use std::time::{Duration, Instant};

use askpad_core::{
    log::{Log, State},
    socket::Socket,
};
use eframe::egui::{RichText, Ui};

use crate::{
    message_list::{self, MessageList},
    response_panel, theme,
};

pub struct SocketView {
    pub socket: Socket,
    /// Whether the connection is in the history.
    pub is_recorded: bool,
    messages: MessageList,
}

impl SocketView {
    pub fn new(socket: Socket) -> Self {
        Self {
            socket,
            is_recorded: false,
            messages: MessageList::default(),
        }
    }
}

pub fn ui(ui: &mut Ui, view: &mut SocketView) {
    let SocketView {
        socket, messages, ..
    } = view;
    if let State::Failed(error) = &socket.log().state {
        response_panel::failure(ui, error);
        return;
    }
    messages.bar(ui, || socket.log(), |ui| status(ui, &socket.log()));
    messages.ui(ui, socket.log());
}

/// How long a connection is open.
pub fn running_time(ui: &mut Ui, since: Instant) {
    let seconds = since.elapsed().as_secs();
    ui.weak(format!("{}:{:02}", seconds / 60, seconds % 60));
    ui.request_repaint_after(Duration::from_secs(1));
}

fn status(ui: &mut Ui, log: &Log) {
    let dark = ui.visuals().dark_mode;
    match &log.state {
        State::Connecting => {
            ui.spinner();
            ui.weak("Connecting");
        }
        State::Open { since } => {
            ui.strong(RichText::new("Connected").color(theme::success(dark)));
            running_time(ui, *since);
        }
        State::Closed | State::Failed(_) => {
            ui.strong("Closed");
        }
    }
    message_list::dropped(ui, log);
}
