//! What happened on a connection. A task on a background thread writes it, and the UI
//! reads it.

use std::{
    collections::VecDeque,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use jiff::Timestamp;

use crate::http::{Response, Wake};

pub const MAX_ENTRIES: usize = 10_000;
pub const MAX_BYTES: usize = 50 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub enum Content {
    Text(Arc<str>),
    Binary(Arc<[u8]>),
}

impl fmt::Debug for Content {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.len())
    }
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
    /// The name and the ID of a server-sent event.
    pub name: Option<Arc<str>>,
    pub id: Option<Arc<str>>,
    pub content: Content,
}

impl Entry {
    /// The number is given when it is added to a log.
    pub fn new(kind: Kind, content: Content) -> Self {
        Self {
            number: 0,
            time: Timestamp::now(),
            kind,
            name: None,
            id: None,
            content,
        }
    }

    fn len(&self) -> usize {
        let length = |text: &Option<Arc<str>>| text.as_ref().map_or(0, |text| text.len());
        self.content.len() + length(&self.name) + length(&self.id)
    }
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
    pub(crate) fn push(&mut self, entry: Entry) {
        self.count += 1;
        self.bytes += entry.len();
        self.entries.push_back(Entry {
            number: self.count,
            ..entry
        });
        while self.entries.len() > MAX_ENTRIES || (self.bytes > MAX_BYTES && self.entries.len() > 1)
        {
            if let Some(old) = self.entries.pop_front() {
                self.bytes -= old.len();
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

pub(crate) struct Shared {
    log: Mutex<Log>,
    /// Set while the UI has something new to read.
    is_new: AtomicBool,
    wake: Wake,
}

impl Shared {
    pub fn new(wake: Wake) -> Self {
        Self {
            log: Mutex::default(),
            is_new: AtomicBool::new(false),
            wake,
        }
    }

    /// The log for the UI, which has seen everything then.
    pub fn read(&self) -> MutexGuard<'_, Log> {
        self.is_new.store(false, Ordering::Release);
        self.lock()
    }

    pub fn lock(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the UI once, however many messages arrive before it reads the log.
    pub fn change(&self, change: impl FnOnce(&mut Log)) {
        change(&mut self.lock());
        if !self.is_new.swap(true, Ordering::AcqRel) {
            (self.wake)();
        }
    }

    pub fn push(&self, entry: Entry) {
        self.change(|log| log.push(entry));
    }

    pub fn note(&self, text: impl Into<Arc<str>>) {
        self.push(Entry::new(Kind::Note, Content::text(text)));
    }
}
