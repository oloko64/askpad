//! Shows only a part of a JSON body. It works in the background, because reading a
//! large body takes longer than a frame.

use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::Duration,
};

use serde_json::Value;

use crate::{
    capture,
    document::{Document, Syntax},
    json,
    locate::{Location, Step, ranges_of},
};

const MAX_MATCHES: usize = 10_000;
/// How long to wait for the next key before the work starts.
const PAUSE: Duration = Duration::from_millis(150);

/// What a path matches.
#[derive(Debug)]
pub struct Matches {
    /// The value of a single match, or a list. It is empty if nothing matches.
    pub document: Arc<Document>,
    /// Can be more than the document has.
    pub total: usize,
    locations: Vec<Location>,
}

impl Matches {
    /// How many matches the document has.
    pub fn shown(&self) -> usize {
        self.locations.len()
    }

    /// The path in the whole body for a path in the document. `None` for the list
    /// around several matches, because the body does not have it.
    pub fn location(&self, inner: &Location) -> Option<Location> {
        match (self.locations.as_slice(), inner.steps()) {
            ([only], steps) => Some(only.join(steps)),
            (several, [Step::Index(index), rest @ ..]) => Some(several.get(*index)?.join(rest)),
            _ => None,
        }
    }
}

pub struct Answer {
    pub path: String,
    pub result: Result<Matches, String>,
}

/// A thread that keeps the body as long as the filter is open.
pub struct Filter {
    paths: Sender<String>,
    answers: Receiver<Answer>,
}

impl Filter {
    /// Calls `wake` when there is an answer. The document must be JSON.
    pub fn new(document: Arc<Document>, wake: impl Fn() + Send + 'static) -> Self {
        let (paths, asked) = mpsc::channel();
        let (send, answers) = mpsc::channel();
        thread::spawn(move || answer(&document, &asked, &send, &wake));
        Self { paths, answers }
    }

    /// Explains what is wrong with a path.
    pub fn check(path: &str) -> Result<(), String> {
        capture::parse(path).map(|_| ())
    }

    /// A newer path replaces one that is not answered yet.
    pub fn ask(&self, path: String) {
        // The thread ends only with the filter.
        let _ = self.paths.send(path);
    }

    pub fn poll(&self) -> Option<Answer> {
        self.answers.try_recv().ok()
    }
}

fn answer(
    document: &Document,
    asked: &Receiver<String>,
    answers: &Sender<Answer>,
    wake: &impl Fn(),
) {
    let mut json = None;
    while let Ok(mut path) = asked.recv() {
        loop {
            match asked.recv_timeout(PAUSE) {
                Ok(newer) => path = newer,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        let json = json.get_or_insert_with(|| {
            serde_json::from_str(document.text())
                .map_err(|error| format!("The body cannot be filtered: {error}"))
        });
        let result = match json {
            Ok(json) => run(json, document.text(), &path),
            Err(error) => Err(error.clone()),
        };
        if answers.send(Answer { path, result }).is_err() {
            return;
        }
        wake();
    }
}

/// `text` is what `json` was read from. The matches are cut out of it, because `Value`
/// changes large and exact numbers.
fn run(json: &Value, text: &str, path: &str) -> Result<Matches, String> {
    let (path, _) = capture::parse(path)?;
    let found = path.query_located(json);
    let total = found.len();
    let locations: Vec<Location> = found
        .locations()
        .take(MAX_MATCHES)
        .map(Location::from)
        .collect();
    drop(found);
    let ranges = ranges_of(text.as_bytes(), &locations);
    let parts: Option<Vec<&str>> = ranges.into_iter().map(|range| text.get(range?)).collect();
    let parts = parts.ok_or("The body cannot be filtered")?;
    let shown = match parts.as_slice() {
        [] => String::new(),
        [only] => json::reindent(only),
        several => json::reindent(&format!("[{}]", several.join(","))),
    };
    Ok(Matches {
        document: Arc::new(Document::foldable(shown, Syntax::Json)),
        total,
        locations,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::locate::location_at;

    fn filter(text: &str, path: &str) -> Result<Matches, String> {
        run(&serde_json::from_str(text).unwrap(), text, path)
    }

    const ORDERS: &str = r#"{"orders":[
        {"id":123456789012345678901,"price":1.50},
        {"id":2,"price":1e3,"note":null}
    ]}"#;

    #[test]
    fn matches_are_shown_as_they_were_sent() {
        for (path, total, expected) in [
            ("$.orders[*].id", 2, "[\n  123456789012345678901,\n  2\n]"),
            ("orders[0].price", 1, "1.50"),
            ("$..note", 1, "null"),
            (
                "$.orders[?@.price > 10]",
                1,
                "{\n  \"id\": 2,\n  \"price\": 1e3,\n  \"note\": null\n}",
            ),
            ("$.nope", 0, ""),
        ] {
            let matches = filter(ORDERS, path).unwrap();
            assert_eq!((matches.total, matches.shown()), (total, total), "{path}");
            assert_eq!(matches.document.text(), expected, "{path}");
        }
        assert!(filter(ORDERS, "$.orders[").is_err());
        assert!(Filter::check("$.orders[").is_err());
        assert_eq!(Filter::check("orders[*]"), Ok(()));
    }

    #[test]
    fn a_place_in_the_matches_has_its_path_in_the_body() {
        let path_at = |filter_path: &str, part: &str| {
            let matches = filter(ORDERS, filter_path).unwrap();
            let text = matches.document.text();
            let (inner, _) = location_at(text, text.find(part).unwrap()).unwrap();
            matches
                .location(&inner)
                .map(|location| location.to_string())
        };
        assert_eq!(path_at("$.orders[*].id", "2\n").unwrap(), "$.orders[1].id");
        assert_eq!(path_at("$.orders[*]", "1e3").unwrap(), "$.orders[1].price");
        assert_eq!(path_at("$.orders[1]", "null").unwrap(), "$.orders[1].note");
        assert_eq!(path_at("$.orders[1]", "{").unwrap(), "$.orders[1]");
        assert_eq!(path_at("$.orders[*]", "["), None);
    }

    #[test]
    fn many_matches_are_cut() {
        let text = format!("[{}0]", "1,".repeat(MAX_MATCHES + 4));
        let matches = filter(&text, "$[*]").unwrap();
        assert_eq!(
            (matches.total, matches.shown()),
            (MAX_MATCHES + 5, MAX_MATCHES)
        );
    }

    #[test]
    fn only_the_last_path_is_answered() {
        let (sender, woken) = mpsc::channel();
        let document = Arc::new(Document::pretty(ORDERS.into()));
        let filter = Filter::new(document, move || sender.send(()).unwrap());
        let start = Instant::now();
        for path in ["$.o", "$.or", "$.orders[0].price"] {
            filter.ask(path.into());
        }
        woken.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(start.elapsed() >= PAUSE);
        let answer = filter.poll().unwrap();
        assert_eq!(answer.path, "$.orders[0].price");
        assert_eq!(answer.result.unwrap().document.text(), "1.50");
        assert!(filter.poll().is_none());
    }
}
