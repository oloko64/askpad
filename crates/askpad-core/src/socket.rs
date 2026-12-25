//! WebSocket connections. A task on the background thread owns the connection
//! and writes to a log that the UI reads.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::{SinkExt, StreamExt};
use jiff::Timestamp;
use reqwest::{RequestBuilder, StatusCode};
use reqwest_websocket::{CloseCode, Message, Upgrade, WebSocket};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::http::{Response, describe, header_list};

pub const MAX_ENTRIES: usize = 10_000;
pub const MAX_BYTES: usize = 50 * 1024 * 1024;
/// How long to wait for the server after asking it to close.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_ERROR_BODY: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(Arc<str>),
    Binary(Arc<[u8]>),
}

impl Content {
    pub fn text(text: impl Into<Arc<str>>) -> Self {
        Self::Text(text.into())
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Binary(bytes) => bytes.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Sent,
    Received,
    /// About the connection, not from a message.
    Note,
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// Counts up from 1, also over entries that were removed.
    pub number: u64,
    pub time: Timestamp,
    pub kind: Kind,
    pub content: Content,
}

#[derive(Debug, Clone, Default)]
pub enum State {
    #[default]
    Connecting,
    Open {
        since: Instant,
    },
    Closed,
    /// The connection was never opened.
    Failed(String),
}

#[derive(Debug, Default)]
pub struct Log {
    pub state: State,
    /// The answer to the handshake.
    pub handshake: Option<Box<Response>>,
    pub entries: VecDeque<Entry>,
    /// Entries that were removed because there were too many.
    pub dropped: u64,
    bytes: usize,
    count: u64,
}

impl Log {
    fn push(&mut self, kind: Kind, content: Content) {
        self.count += 1;
        self.bytes += content.len();
        self.entries.push_back(Entry {
            number: self.count,
            time: Timestamp::now(),
            kind,
            content,
        });
        while self.entries.len() > MAX_ENTRIES || (self.bytes > MAX_BYTES && self.entries.len() > 1)
        {
            if let Some(old) = self.entries.pop_front() {
                self.bytes -= old.content.len();
                self.dropped += 1;
            }
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
        self.dropped = 0;
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, State::Connecting | State::Open { .. })
    }
}

enum Command {
    Send(Content),
    Ping,
    Close(u16, String),
}

struct Shared {
    log: Mutex<Log>,
    /// Set while the UI has something new to read.
    is_new: AtomicBool,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the UI once, however many messages arrive before it reads the log.
    fn change(&self, change: impl FnOnce(&mut Log)) {
        change(&mut self.lock());
        if !self.is_new.swap(true, Ordering::AcqRel) {
            (self.wake)();
        }
    }

    fn push(&self, kind: Kind, content: Content) {
        self.change(|log| log.push(kind, content));
    }

    fn note(&self, text: impl Into<Arc<str>>) {
        self.push(Kind::Note, Content::text(text));
    }
}

/// A connection. Dropping it closes the connection.
pub struct Socket {
    shared: Arc<Shared>,
    commands: UnboundedSender<Command>,
}

impl Socket {
    /// Returns the task that runs the connection.
    pub(crate) fn new(
        request: impl Future<Output = Result<RequestBuilder, String>> + Send + 'static,
        protocols: Vec<String>,
        timeout: Option<Duration>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> (Self, impl Future<Output = ()> + Send + 'static) {
        let shared = Arc::new(Shared {
            log: Mutex::default(),
            is_new: AtomicBool::new(false),
            wake,
        });
        let (commands, receiver) = unbounded_channel();
        let socket = Self {
            shared: Arc::clone(&shared),
            commands,
        };
        (socket, run(shared, request, protocols, timeout, receiver))
    }

    /// The log, for reading it now. The connection waits while it is held.
    pub fn log(&self) -> MutexGuard<'_, Log> {
        self.shared.is_new.store(false, Ordering::Release);
        self.shared.lock()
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
    request: impl Future<Output = Result<RequestBuilder, String>>,
    protocols: Vec<String>,
    timeout: Option<Duration>,
    mut commands: UnboundedReceiver<Command>,
) {
    let opening = async {
        let opening = connect(request, protocols);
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
                log.push(
                    Kind::Note,
                    Content::text(match socket.protocol() {
                        Some(protocol) => format!("Connected, protocol {protocol}"),
                        None => "Connected".to_owned(),
                    }),
                );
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
                Ok(Message::Text(text)) => shared.push(Kind::Received, Content::text(text)),
                Ok(Message::Binary(bytes)) => {
                    shared.push(Kind::Received, Content::Binary(bytes.to_vec().into()));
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
                shared.push(Kind::Sent, content);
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

async fn connect(
    request: impl Future<Output = Result<RequestBuilder, String>>,
    protocols: Vec<String>,
) -> Result<(WebSocket, Response), String> {
    let start = Instant::now();
    let answer = request
        .await?
        .upgrade()
        .protocols(protocols)
        .send()
        .await
        .map_err(|error| explain(&error))?;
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
