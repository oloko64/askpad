//! A response with server-sent events, which are shown while they arrive.

use std::{
    fmt::Write as _,
    sync::{Arc, MutexGuard},
    time::Instant,
};

use tokio::sync::oneshot;

use crate::{
    decode::StreamDecoder,
    http::{Response, Wake, describe},
    log::{Content, Entry, Kind, Log, Shared, State},
    sse::{Event, Item, Parser},
};

/// A running stream. Dropping it closes the connection.
pub struct Stream {
    /// Everything but the body.
    pub response: Response,
    shared: Arc<Shared>,
    stop: Option<oneshot::Sender<()>>,
}

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.response.fmt(f)
    }
}

impl Stream {
    /// Returns the task that reads the events.
    pub(crate) fn new(
        response: Response,
        body: reqwest::Response,
        encoding: &str,
        wake: Wake,
    ) -> (Self, impl Future<Output = ()> + Send + 'static) {
        let shared = Arc::new(Shared::new(wake));
        shared.change(|log| {
            log.state = State::Open {
                since: Instant::now(),
            };
        });
        let (stop, stopped) = oneshot::channel();
        let stream = Self {
            response,
            shared: Arc::clone(&shared),
            stop: Some(stop),
        };
        let decoder = StreamDecoder::new(encoding);
        let task = async move {
            tokio::select! {
                () = read(&shared, body, decoder) => {}
                _ = stopped => shared.note("Stopped"),
            }
            shared.change(|log| log.state = State::Closed);
        };
        (stream, task)
    }

    /// The log, for reading it now. The stream waits while it is held.
    pub fn log(&self) -> MutexGuard<'_, Log> {
        self.shared.read()
    }

    /// Closes the connection. The events stay.
    pub fn stop(&mut self) {
        self.stop = None;
    }

    /// The events that are in the log, as a server sends them.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for entry in &self.shared.lock().entries {
            let (Kind::Received, Content::Text(data)) = (entry.kind, &entry.content) else {
                continue;
            };
            for (field, value) in [("event", &entry.name), ("id", &entry.id)] {
                if let Some(value) = value {
                    let _ = writeln!(out, "{field}: {value}");
                }
            }
            for line in data.split('\n') {
                let _ = writeln!(out, "data: {line}");
            }
            out.push('\n');
        }
        out
    }
}

fn received(event: Event) -> Entry {
    Entry {
        name: event.name.map(Into::into),
        id: event.id.map(Into::into),
        ..Entry::new(Kind::Received, Content::text(event.data))
    }
}

async fn read(
    shared: &Shared,
    mut body: reqwest::Response,
    decoder: Result<StreamDecoder, String>,
) {
    let mut decoder = match decoder {
        Ok(decoder) => decoder,
        Err(error) => return shared.note(error),
    };
    let mut parser = Parser::default();
    let end = loop {
        let chunk = match body.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break "Closed by the server".to_owned(),
            Err(error) => break format!("The connection was lost: {}", describe(&error)),
        };
        let bytes = match decoder.feed(&chunk) {
            Ok(bytes) => bytes,
            Err(error) => break error,
        };
        for item in parser.feed(&bytes) {
            match item {
                Item::Event(event) => shared.push(received(event)),
                Item::TooLong => shared.note("An event was too long and was left out"),
            }
        }
    };
    if let Some(event) = parser.finish() {
        shared.note(format!("The last event was not finished: {}", event.data));
    }
    shared.note(end);
}
