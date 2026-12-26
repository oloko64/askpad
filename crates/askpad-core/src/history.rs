//! Remembers what was sent. Requests are kept with their variables, not with the
//! values, so that secrets do not end up here.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    http::{Response, ResponseBody, body_text},
    local::LocalStore,
    model::Request,
    storage::moved_path,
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
    /// The file that the request was sent from, in its collection. `None` if it was not
    /// saved, was deleted since, or was sent with an older version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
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
        path: Option<&Path>,
        time: i64,
        result: Result<&Response, &str>,
    ) -> io::Result<()> {
        let summary = Summary {
            id: Uuid::new_v4(),
            time,
            name: request.name.clone(),
            method: request.method_label().to_owned(),
            url: request.url.clone(),
            status: result.ok().map(|response| response.status),
            milliseconds: result.map_or(0, |response| milliseconds(response.total)),
            path: path.map(Path::to_owned),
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

    /// Makes entries follow a request, or all requests in a folder, to a new path.
    pub fn move_path(&self, old: &Path, new: &Path) -> io::Result<()> {
        self.change_paths(|path| match moved_path(path, old, new) {
            Some(moved) => Some(moved),
            // Left there by an older request.
            None if path.starts_with(new) => None,
            None => Some(path.to_owned()),
        })
    }

    /// Separates entries from a request, or from all requests in a folder, so that a new
    /// request with the same path does not get them.
    pub fn forget_path(&self, gone: &Path) -> io::Result<()> {
        self.change_paths(|path| (!path.starts_with(gone)).then(|| path.to_owned()))
    }

    fn change_paths(&self, change: impl Fn(&Path) -> Option<PathBuf>) -> io::Result<()> {
        // An index that is locked or cannot be read must not become an empty one.
        let Some(old) = self.local.load::<Vec<Summary>>(&self.index()) else {
            return Ok(());
        };
        let mut new = old.clone();
        for entry in &mut new {
            entry.path = entry.path.as_deref().and_then(&change);
        }
        if new == old {
            return Ok(());
        }
        self.local.save(&self.index(), &new)
    }

    pub fn clear(&self) -> io::Result<()> {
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
        let is_type = |(name, _): &&(String, String)| name.eq_ignore_ascii_case("content-type");
        let content_type = self.headers.iter().find(is_type);
        let content_type = content_type.map(|(_, value)| value.as_str());
        let bytes = Arc::new(text.clone().into_bytes());
        let body_text = is_kept.then(|| body_text(text, content_type));
        Response {
            status: self.status,
            reason: self.reason,
            http_version: self.http_version,
            headers: self.headers,
            url: self.url,
            first_byte: Duration::from_millis(self.first_byte),
            total: Duration::from_millis(self.total),
            body: ResponseBody {
                bytes,
                received: self.received,
                truncated: false,
                image: None,
                problem: (!is_kept)
                    .then(|| "The history keeps only text bodies up to 256 KB".to_owned()),
                text: body_text,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        key_store::MemoryKeyStore,
        model::{Body, Variable},
    };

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
            .add(&request, None, 1, Ok(&response("{\"a\":1}")))
            .unwrap();
        request.variables[0].value.clear();
        history.add(&request, None, 2, Err("no network")).unwrap();
        let large = "x".repeat(MAX_BODY_BYTES + 1);
        history
            .add(&request, None, 3, Ok(&response(&large)))
            .unwrap();
        request.body = Body::Json {
            text: "x".repeat(MAX_REQUEST_BYTES),
        };
        history.add(&request, None, 4, Err("")).unwrap();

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
    fn yaml_can_still_be_folded() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(dir.path());
        let history = History::new(&local, None);
        let mut yaml = response("a:\n  b: 1");
        yaml.headers = vec![("Content-Type".into(), "application/yaml".into())];
        let request = Request::default();
        history.add(&request, None, 1, Ok(&yaml)).unwrap();
        let (_, result) = history.load(history.list()[0].id).unwrap();
        let text = result.unwrap().body.text.unwrap();
        assert_eq!(text.pretty.parts().len(), 1);
    }

    fn paths(history: &History) -> Vec<Option<String>> {
        let list = history.list().into_iter();
        list.map(|entry| Some(entry.path?.to_str()?.replace('\\', "/")))
            .collect()
    }

    fn history_of<'a>(local: &'a LocalStore, paths: &[&str]) -> History<'a> {
        let history = History::new(local, None);
        for path in paths.iter().rev() {
            let path = Some(Path::new(path));
            history.add(&Request::default(), path, 1, Err("")).unwrap();
        }
        history
    }

    #[test]
    fn an_index_of_an_older_version_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(dir.path());
        let history = History::new(&local, None);
        let old = serde_json::json!([{
            "id": Uuid::new_v4(), "time": 1, "name": "Users", "method": "GET",
            "url": "http://a.io", "status": 200, "milliseconds": 7,
        }]);
        local.save(&history.index(), &old).unwrap();
        assert_eq!(paths(&history), [None]);
        history
            .move_path("users.json".as_ref(), "all.json".as_ref())
            .unwrap();
        assert_eq!(history.list()[0].name, "Users");
    }

    #[test]
    fn entries_follow_their_request() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(dir.path());
        let history = history_of(
            &local,
            &[
                "users.json",
                "users-old.json",
                "a/x.json",
                "a/b/x.json",
                "ab/x.json",
            ],
        );
        let change = |old: &str, new: &str| {
            history.move_path(old.as_ref(), new.as_ref()).unwrap();
            paths(&history).into_iter().flatten().collect::<Vec<_>>()
        };
        assert_eq!(
            change("users-old.json", "a/old.json"),
            [
                "users.json",
                "a/old.json",
                "a/x.json",
                "a/b/x.json",
                "ab/x.json"
            ]
        );
        assert_eq!(
            change("a", "c/a"),
            [
                "users.json",
                "c/a/old.json",
                "c/a/x.json",
                "c/a/b/x.json",
                "ab/x.json"
            ]
        );
        // What an older request left at the new path does not belong to the moved one.
        assert_eq!(
            change("ab/x.json", "users.json"),
            ["c/a/old.json", "c/a/x.json", "c/a/b/x.json", "users.json"]
        );
        assert_eq!(history.list().len(), 5);
    }

    #[test]
    fn entries_of_deleted_requests_stay_without_a_path() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(dir.path());
        let history = history_of(&local, &["a/x.json", "ab/x.json", "users.json"]);
        history.forget_path("a".as_ref()).unwrap();
        history.forget_path("users.json".as_ref()).unwrap();
        assert_eq!(paths(&history), [None, Some("ab/x.json".into()), None]);
        assert!(history.load(history.list()[0].id).is_some());
    }

    #[test]
    fn an_index_that_cannot_be_read_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(MemoryKeyStore::default());
        let locked = LocalStore::new(dir.path(), keys).unwrap();
        let local = locked.open().unwrap().store;
        let history = history_of(&local, &["users.json"]);
        assert!(locked.is_locked());
        let without_key = History::new(&locked, None);
        without_key
            .move_path("users.json".as_ref(), "all.json".as_ref())
            .unwrap();
        without_key.forget_path("users.json".as_ref()).unwrap();
        assert_eq!(paths(&history), [Some("users.json".into())]);

        let index = dir.path().join(history.index()).with_extension("enc");
        std::fs::write(&index, "damaged").unwrap();
        history.forget_path("users.json".as_ref()).unwrap();
        assert!(!index.exists());
        let kept = std::fs::read(index.with_extension("damaged.enc")).unwrap();
        assert_eq!(kept, b"damaged");
    }

    #[test]
    fn old_entries_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(dir.path());
        let history = History::new(&local, None);
        for time in (0..).take(MAX_ENTRIES + 5) {
            history
                .add(&Request::default(), None, time, Err(""))
                .unwrap();
        }
        let list = history.list();
        assert_eq!((list.len(), list[MAX_ENTRIES - 1].time), (MAX_ENTRIES, 5));
        let files = std::fs::read_dir(dir.path().join(&history.dir)).unwrap();
        assert_eq!(files.count(), MAX_ENTRIES + 1);
    }
}
