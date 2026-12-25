//! WebSocket connections. A task on the background thread owns the connection
//! and writes to a log that the UI reads.

use std::{
    sync::{Arc, MutexGuard},
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use reqwest::StatusCode;
use reqwest_websocket::{CloseCode, Message, Upgrade, WebSocket};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::{
    http::{Response, Trip, Wake, describe, header_list},
    log::{Content, Entry, Kind, Log, Shared, State},
};

/// How long to wait for the server after asking it to close.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ERROR_BODY: usize = 2000;

enum Command {
    Send(Content),
    Ping,
    Close(u16, String),
}

/// A connection. Dropping it closes the connection.
pub struct Socket {
    shared: Arc<Shared>,
    commands: UnboundedSender<Command>,
}

impl Socket {
    /// Returns the task that runs the connection.
    pub(crate) fn new(
        trip: Trip,
        timeout: Option<Duration>,
        wake: Wake,
    ) -> (Self, impl Future<Output = ()> + Send + 'static) {
        let shared = Arc::new(Shared::new(wake));
        let (commands, receiver) = unbounded_channel();
        let socket = Self {
            shared: Arc::clone(&shared),
            commands,
        };
        (socket, run(shared, trip, timeout, receiver))
    }

    /// The log, for reading it now. The connection waits while it is held.
    pub fn log(&self) -> MutexGuard<'_, Log> {
        self.shared.read()
    }

    pub fn send(&self, content: Content) {
        let _ = self.commands.send(Command::Send(content));
    }

    pub fn ping(&self) {
        let _ = self.commands.send(Command::Ping);
    }

    pub fn close(&self, code: u16, reason: &str) {
        let _ = self.commands.send(Command::Close(code, reason.to_owned()));
    }
}

async fn run(
    shared: Arc<Shared>,
    trip: Trip,
    timeout: Option<Duration>,
    mut commands: UnboundedReceiver<Command>,
) {
    let opening = async {
        let opening = connect(trip);
        match timeout {
            Some(timeout) => tokio::time::timeout(timeout, opening)
                .await
                .unwrap_or_else(|_| Err("The server did not answer in time".into())),
            None => opening.await,
        }
    };
    let opened = tokio::select! {
        opened = opening => opened,
        () = stopped(&mut commands) => Err("Canceled".into()),
    };
    let socket = match opened {
        Ok((socket, handshake)) => {
            shared.change(|log| {
                log.state = State::Open {
                    since: Instant::now(),
                };
                log.push(Entry::new(
                    Kind::Note,
                    Content::text(match socket.protocol() {
                        Some(protocol) => format!("Connected, protocol {protocol}"),
                        None => "Connected".to_owned(),
                    }),
                ));
                log.handshake = Some(Box::new(handshake));
            });
            socket
        }
        Err(error) => {
            shared.change(|log| log.state = State::Failed(error));
            return;
        }
    };

    let (mut sink, mut stream) = socket.split();
    let reading = async {
        while let Some(message) = stream.next().await {
            match message {
                Ok(Message::Text(text)) => {
                    shared.push(Entry::new(Kind::Received, Content::text(text)));
                }
                Ok(Message::Binary(bytes)) => {
                    let content = Content::Binary(bytes.to_vec().into());
                    shared.push(Entry::new(Kind::Received, content));
                }
                Ok(Message::Ping(_)) => shared.note("Ping from the server"),
                Ok(Message::Pong(_)) => shared.note("Pong from the server"),
                Ok(Message::Close { code, reason }) => {
                    shared.note(closed("Closed by the server", code.into(), &reason));
                }
                Err(error) => {
                    shared.note(format!("The connection was lost: {}", explain(&error)));
                    return;
                }
            }
        }
    };
    let writing = async {
        loop {
            // The UI dropped the socket when there is no next command.
            let command = commands
                .recv()
                .await
                .unwrap_or(Command::Close(1000, String::new()));
            let is_close = matches!(command, Command::Close(..));
            let (message, content) = match command {
                Command::Send(Content::Text(text)) => {
                    (Message::Text(text.to_string()), Some(Content::Text(text)))
                }
                Command::Send(Content::Binary(bytes)) => (
                    Message::Binary(bytes.to_vec().into()),
                    Some(Content::Binary(bytes)),
                ),
                Command::Ping => (Message::Ping(Vec::new().into()), None),
                Command::Close(code, reason) => {
                    shared.note(closed("Closing", code, &reason));
                    let code = CloseCode::from(code);
                    (Message::Close { code, reason }, None)
                }
            };
            // The reader reports why the connection ended.
            if sink.send(message).await.is_ok()
                && let Some(content) = content
            {
                shared.push(Entry::new(Kind::Sent, content));
            }
            if is_close {
                tokio::time::sleep(CLOSE_TIMEOUT).await;
                shared.note("The server did not confirm the end of the connection");
                return;
            }
        }
    };
    tokio::select! {
        () = reading => {}
        () = writing => {}
    }
    shared.change(|log| log.state = State::Closed);
}

/// Waits until the user gives up. Messages cannot be sent before the start.
async fn stopped(commands: &mut UnboundedReceiver<Command>) {
    while let Some(command) = commands.recv().await {
        if matches!(command, Command::Close(..)) {
            return;
        }
    }
}

async fn connect(mut trip: Trip) -> Result<(WebSocket, Response), String> {
    trip.authorize().await?;
    let start = Instant::now();
    let answer = loop {
        let request = trip.request().await?.upgrade();
        let answer = request.protocols(trip.protocols.clone()).send().await;
        let answer = answer.map_err(|error| match &error {
            reqwest_websocket::Error::Reqwest(error) => trip.describe(error),
            error => explain(error),
        })?;
        if let Some(error) = trip.refusal(answer.status().as_u16()) {
            return Err(error);
        }
        if !trip.follow(answer.status(), answer.headers())? {
            break answer;
        }
    };
    let status = answer.status();
    let handshake = Response {
        status: status.as_u16(),
        reason: status.canonical_reason().unwrap_or_default().to_owned(),
        http_version: format!("{:?}", answer.version()),
        headers: header_list(answer.headers()),
        url: answer.url().to_string(),
        body: crate::http::ResponseBody::empty(),
        first_byte: start.elapsed(),
        total: start.elapsed(),
    };
    if status != StatusCode::SWITCHING_PROTOCOLS {
        let mut error = format!("The server did not open a WebSocket. It answered {status}");
        let mut body = Vec::new();
        let mut answer = answer.into_inner();
        while let Ok(Some(chunk)) = answer.chunk().await {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_ERROR_BODY {
                body.truncate(MAX_ERROR_BODY);
                break;
            }
        }
        if let Ok(body) = std::str::from_utf8(&body)
            && !body.trim().is_empty()
        {
            error = format!("{error}\n\n{}", body.trim());
        }
        return Err(error);
    }
    let socket = answer
        .into_websocket()
        .await
        .map_err(|error| explain(&error))?;
    Ok((socket, handshake))
}

fn closed(start: &str, code: u16, reason: &str) -> String {
    // 1005 stands for a missing code.
    match (code, reason) {
        (1005, "") => start.to_owned(),
        (code, "") => format!("{start}: {code}"),
        (code, reason) => format!("{start}: {code} {reason}"),
    }
}

fn explain(error: &reqwest_websocket::Error) -> String {
    match error {
        reqwest_websocket::Error::Reqwest(error) => describe(error),
        reqwest_websocket::Error::Handshake(error) => format!("The handshake failed: {error}"),
        reqwest_websocket::Error::Tungstenite(error) => error.to_string(),
        other => other.to_string(),
    }
}
