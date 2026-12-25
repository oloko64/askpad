//! Reads server-sent events (`text/event-stream`) while they arrive, as the HTML
//! standard describes it.

const BOM: &[u8] = b"\xef\xbb\xbf";
/// A server that never ends an event must not fill the memory.
const MAX_EVENT_BYTES: usize = 10 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq, Default)]
#[cfg_attr(test, derive(Debug))]
pub struct Event {
    pub name: Option<String>,
    pub id: Option<String>,
    pub data: String,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Item {
    Event(Event),
    /// An event was longer than the limit and was left out.
    TooLong,
}

#[derive(Default)]
pub struct Parser {
    /// The start of a line whose end did not arrive yet.
    line: Vec<u8>,
    /// The last line ended with `\r`, so a `\n` that follows belongs to it.
    skip_newline: bool,
    is_started: bool,
    name: Option<String>,
    id: Option<String>,
    data: Option<String>,
    /// The rest of the event is thrown away.
    is_too_long: bool,
}

impl Parser {
    /// Returns the events that ended in this part.
    pub fn feed(&mut self, mut bytes: &[u8]) -> Vec<Item> {
        let mut items = Vec::new();
        while !bytes.is_empty() {
            if std::mem::take(&mut self.skip_newline) && bytes[0] == b'\n' {
                bytes = &bytes[1..];
                continue;
            }
            let Some(end) = bytes.iter().position(|b| matches!(b, b'\n' | b'\r')) else {
                self.extend(bytes);
                break;
            };
            self.extend(&bytes[..end]);
            self.skip_newline = bytes[end] == b'\r';
            bytes = &bytes[end + 1..];
            items.extend(self.end_line());
        }
        items
    }

    /// The event that was not finished when the connection ended. Browsers drop it.
    pub fn finish(mut self) -> Option<Event> {
        if !self.line.is_empty() {
            self.end_line();
        }
        if self.is_too_long {
            return None;
        }
        self.data.map(|data| Event {
            name: self.name,
            id: self.id,
            data,
        })
    }

    fn extend(&mut self, bytes: &[u8]) {
        let data = self.data.as_ref().map_or(0, String::len);
        if self.line.len() + bytes.len() + data > MAX_EVENT_BYTES {
            self.is_too_long = true;
            self.data = None;
            // Not empty, or the end of this line would look like the end of the event.
            self.line = b":".to_vec();
        } else if !self.is_too_long || self.line.is_empty() {
            self.line.extend_from_slice(bytes);
        }
    }

    fn end_line(&mut self) -> Option<Item> {
        let mut line = std::mem::take(&mut self.line);
        if !std::mem::replace(&mut self.is_started, true) && line.starts_with(BOM) {
            line.drain(..BOM.len());
        }
        if line.is_empty() {
            let (name, id, data) = (self.name.take(), self.id.take(), self.data.take());
            if std::mem::take(&mut self.is_too_long) {
                return Some(Item::TooLong);
            }
            return data.map(|data| Item::Event(Event { name, id, data }));
        }
        if self.is_too_long {
            return None;
        }
        let line = String::from_utf8_lossy(&line);
        let (field, value) = line.split_once(':').unwrap_or((&line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.name = Some(value.to_owned()).filter(|name| !name.is_empty()),
            "id" if !value.contains('\0') => self.id = Some(value.to_owned()),
            "data" => match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_owned()),
            },
            // Comments start with ":". They only keep the connection open.
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(name: &str, id: &str, data: &str) -> Item {
        let some = |text: &str| Some(text.to_owned()).filter(|text| !text.is_empty());
        Item::Event(Event {
            name: some(name),
            id: some(id),
            data: data.into(),
        })
    }

    fn all(text: &str) -> Vec<Item> {
        Parser::default().feed(text.as_bytes())
    }

    #[test]
    fn reads_events_with_every_line_ending_and_split() {
        let text =
            "\u{feff}: hello\ndata: one\n\nevent: tick\nid: 7\ndata:a\ndata:  é日\nretry: 5\n\n";
        let expected = [event("", "", "one"), event("tick", "7", "a\n é日")];
        for end in ["\n", "\r\n", "\r"] {
            let text = text.replace('\n', end);
            assert_eq!(all(&text), expected);
            for split in 0..text.len() {
                let mut parser = Parser::default();
                let (first, second) = text.as_bytes().split_at(split);
                let mut items = parser.feed(first);
                items.extend(parser.feed(second));
                assert_eq!(items, expected, "{end:?} at {split}");
            }
            let mut parser = Parser::default();
            let bytes = text.as_bytes().chunks(1);
            let items: Vec<_> = bytes.flat_map(|byte| parser.feed(byte)).collect();
            assert_eq!(items, expected);
        }
    }

    #[test]
    fn unusual_lines_follow_the_standard() {
        assert_eq!(all("data\n\n"), [event("", "", "")]);
        assert_eq!(all("event: x\n\ndata: y\n\n"), [event("", "", "y")]);
        assert_eq!(
            all("data:a:b\nother: c\n Data: d\n\n"),
            [event("", "", "a:b")]
        );
        assert_eq!(all(": only a comment\n\n\n"), []);
        assert_eq!(all("id: a\0b\ndata: c\n\n"), [event("", "", "c")]);
    }

    #[test]
    fn an_unfinished_event_is_returned_at_the_end() {
        let rest = |text: &str| {
            let mut parser = Parser::default();
            parser.feed(text.as_bytes());
            parser.finish().map(|event| event.data)
        };
        assert_eq!(rest("data: a\ndata: b"), Some("a\nb".into()));
        assert_eq!(rest("data: a\n"), Some("a".into()));
        assert_eq!(rest("data: a\n\n"), None);
        assert_eq!(rest("event: a"), None);
    }

    #[test]
    fn an_endless_event_is_left_out() {
        let part = vec![b'x'; 1024 * 1024];
        for separator in [&b""[..], b"\ndata: "] {
            let mut parser = Parser::default();
            parser.feed(b"data: ");
            for _ in 0..30 {
                assert_eq!(parser.feed(&part), []);
                parser.feed(separator);
                assert!(parser.line.len() <= MAX_EVENT_BYTES);
            }
            assert_eq!(
                parser.feed(b"\n\ndata: next\n\n"),
                [Item::TooLong, event("", "", "next")]
            );
        }
    }
}
