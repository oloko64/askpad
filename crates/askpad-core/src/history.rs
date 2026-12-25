//! Remembers what was sent. Requests are kept with their variables, not with the
//! values, so that secrets do not end up here.

use std::{sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    http::{Response, ResponseBody, body_text},
    local::LocalStore,
    model::Request,
};

pub const MAX_ENTRIES: usize = 200;
const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// What the list shows. The rest is in a file of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub id: Uuid,
    /// Milliseconds since 1970.
    pub time: i64,
    pub name: String,
    pub method: String,
    pub url: String,
    /// `None` if there was no response.
    pub status: Option<u16>,
    pub milliseconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Details {
    request: Request,
    result: Result<SavedResponse, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedResponse {
    status: u16,
    reason: String,
    http_version: String,
    headers: Vec<(String, String)>,
    url: String,
    first_byte: u64,
    total: u64,
    received: usize,
    body: Option<String>,
}

pub struct History<'a> {
    local: &'a LocalStore,
    dir: String,
}

impl<'a> History<'a> {
    /// Requests outside of a collection share one history.
    pub fn new(local: &'a LocalStore, collection: Option<Uuid>) -> Self {
        let dir = format!("history/{}", collection.unwrap_or_default());
        Self { local, dir }
    }

    fn index(&self) -> String {
        format!("{}/index.json", self.dir)
    }

    fn file(&self, id: Uuid) -> String {
        format!("{}/{id}.json", self.dir)
    }

    /// The newest first.
    pub fn list(&self) -> Vec<Summary> {
        self.local.load(&self.index()).unwrap_or_default()
    }

    pub fn add(
        &self,
        request: &Request,
        time: i64,
        result: Result<&Response, &str>,
    ) -> std::io::Result<()> {
        let summary = Summary {
            id: Uuid::new_v4(),
            time,
            name: request.name.clone(),
            method: request.method_label().to_owned(),
            url: request.url.clone(),
            status: result.ok().map(|response| response.status),
            milliseconds: result.map_or(0, |response| milliseconds(response.total)),
        };
        let details = Details {
            request: request.without_secrets(),
            result: result.map(SavedResponse::new).map_err(str::to_owned),
        };
        if serde_json::to_string(request)?.len() <= MAX_REQUEST_BYTES {
            self.local.save(&self.file(summary.id), &details)?;
        }
        let mut list = self.list();
        list.insert(0, summary);
        for old in list.drain(MAX_ENTRIES.min(list.len())..) {
            self.local.remove(&self.file(old.id));
        }
        self.local.save(&self.index(), &list)
    }

    /// `None` if the request was too large to be kept.
    pub fn load(&self, id: Uuid) -> Option<(Request, Result<Response, String>)> {
        let details: Details = self.local.load(&self.file(id))?;
        Some((details.request, details.result.map(SavedResponse::restore)))
    }

    pub fn clear(&self) -> std::io::Result<()> {
        for entry in self.list() {
            self.local.remove(&self.file(entry.id));
        }
        self.local.save(&self.index(), &Vec::<Summary>::new())
    }
}

fn milliseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl SavedResponse {
    fn new(response: &Response) -> Self {
        let text = response.body.text.as_ref();
        Self {
            status: response.status,
            reason: response.reason.clone(),
            http_version: response.http_version.clone(),
            headers: response.headers.clone(),
            url: response.url.clone(),
            first_byte: milliseconds(response.first_byte),
            total: milliseconds(response.total),
            received: response.body.received,
            body: text
                .map(|text| text.raw.text())
                .filter(|text| text.len() <= MAX_BODY_BYTES)
                .map(str::to_owned),
        }
    }

    fn restore(self) -> Response {
        let is_kept = self.body.is_some() || self.received == 0;
        let text = self.body.unwrap_or_default();
        Response {
            status: self.status,
            reason: self.reason,
            http_version: self.http_version,
            headers: self.headers,
            url: self.url,
            first_byte: Duration::from_millis(self.first_byte),
            total: Duration::from_millis(self.total),
            body: ResponseBody {
                bytes: Arc::new(text.clone().into_bytes()),
                received: self.received,
                truncated: false,
                image: None,
                problem: (!is_kept)
                    .then(|| "The history keeps only text bodies up to 256 KB".to_owned()),
                text: is_kept.then(|| body_text(text)),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Body, Variable};

    fn response(body: &str) -> Response {
        SavedResponse {
            status: 200,
            reason: "OK".into(),
            http_version: "HTTP/1.1".into(),
            headers: vec![("a".into(), "b".into())],
            url: "http://a.io/".into(),
            first_byte: 5,
            total: 7,
            received: body.len(),
            body: Some(body.into()),
        }
        .restore()
    }

    #[test]
    fn keeps_requests_and_responses() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(dir.path());
        let history = History::new(&local, None);
        let mut request = Request {
            url: "{{base}}/x".into(),
            variables: vec![Variable {
                secret: true,
                ..Variable::new("token", "hush")
            }],
            ..Request::default()
        };
        history
            .add(&request, 1, Ok(&response("{\"a\":1}")))
            .unwrap();
        request.variables[0].value.clear();
        history.add(&request, 2, Err("no network")).unwrap();
        let large = "x".repeat(MAX_BODY_BYTES + 1);
        history.add(&request, 3, Ok(&response(&large))).unwrap();
        request.body = Body::Json {
            text: "x".repeat(MAX_REQUEST_BYTES),
        };
        history.add(&request, 4, Err("")).unwrap();

        let list = history.list();
        let times: Vec<_> = list.iter().map(|entry| entry.time).collect();
        assert_eq!(times, [4, 3, 2, 1]);
        assert_eq!((list[3].status, list[3].milliseconds), (Some(200), 7));
        let (first, result) = history.load(list[3].id).unwrap();
        assert_eq!(first.url, "{{base}}/x");
        let body = result.unwrap().body;
        assert_eq!(body.bytes.as_slice(), b"{\"a\":1}");
        assert!(body.problem.is_none());
        assert_eq!(
            history.load(list[2].id).unwrap().1.unwrap_err(),
            "no network"
        );
        let body = history.load(list[1].id).unwrap().1.unwrap().body;
        assert!(body.text.is_none() && body.problem.is_some());
        assert!(history.load(list[0].id).is_none());

        let other = History::new(&local, Some(Uuid::new_v4()));
        assert_eq!(other.list(), []);
        history.clear().unwrap();
        assert_eq!(history.list(), []);
        assert!(history.load(list[3].id).is_none());
    }

    #[test]
    fn old_entries_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(dir.path());
        let history = History::new(&local, None);
        for time in (0..).take(MAX_ENTRIES + 5) {
            history.add(&Request::default(), time, Err("")).unwrap();
        }
        let list = history.list();
        assert_eq!((list.len(), list[MAX_ENTRIES - 1].time), (MAX_ENTRIES, 5));
        let files = std::fs::read_dir(dir.path().join(&history.dir)).unwrap();
        assert_eq!(files.count(), MAX_ENTRIES + 1);
    }
}
