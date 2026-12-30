//! The cookies of a collection.

use std::{
    fmt,
    sync::{Mutex, MutexGuard, PoisonError},
};

use cookie_store::{CookieExpiration, CookieStore};
use reqwest::header::HeaderValue;
use serde_json::Value;
use url::Url;
use uuid::Uuid;

pub fn file_name(collection: Uuid) -> String {
    format!("cookies/{collection}.json")
}

/// Shared by all requests of a collection, also while they run.
#[derive(Default)]
pub struct Jar(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    store: CookieStore,
    changed: bool,
}

impl fmt::Debug for Jar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Jar(…)")
    }
}

impl fmt::Debug for Cookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cookie")
            .field("domain", &self.domain)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Cookie {
    pub domain: String,
    pub path: String,
    pub name: String,
    pub value: String,
    /// Seconds since 1970. `None` if the server gave no end.
    pub expires: Option<i64>,
}

impl Jar {
    /// Reads what [`Jar::save`] returned. Cookies that are too old are left out.
    pub fn load(saved: &Value) -> Self {
        let store = cookie_store::serde::json::load(saved.to_string().as_bytes());
        Self(Mutex::new(Inner {
            store: store.unwrap_or_default(),
            changed: false,
        }))
    }

    /// The content for a file, if it changed since the last call. Unlike in a browser,
    /// cookies without an end are kept too, so that a login survives a restart.
    pub fn save(&self) -> Option<Value> {
        let mut inner = self.lock();
        if !std::mem::take(&mut inner.changed) {
            return None;
        }
        let mut text = Vec::new();
        cookie_store::serde::json::save_incl_expired_and_nonpersistent(&inner.store, &mut text)
            .ok()?;
        serde_json::from_slice(&text).ok()
    }

    pub fn list(&self) -> Vec<Cookie> {
        let inner = self.lock();
        let mut cookies: Vec<_> = inner
            .store
            .iter_unexpired()
            .map(|cookie| Cookie {
                domain: String::from(&cookie.domain),
                path: String::from(&cookie.path),
                name: cookie.name().to_owned(),
                value: cookie.value().to_owned(),
                expires: match cookie.expires {
                    CookieExpiration::AtUtc(time) => Some(time.unix_timestamp()),
                    CookieExpiration::SessionEnd => None,
                },
            })
            .collect();
        cookies.sort_by(|a, b| (&a.domain, &a.path, &a.name).cmp(&(&b.domain, &b.path, &b.name)));
        cookies
    }

    pub fn remove(&self, cookie: &Cookie) {
        let mut inner = self.lock();
        inner
            .store
            .remove(&cookie.domain, &cookie.path, &cookie.name);
        inner.changed = true;
    }

    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.store.clear();
        inner.changed = true;
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl reqwest::cookie::CookieStore for Jar {
    fn set_cookies(&self, headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let mut inner = self.lock();
        for header in headers {
            if let Ok(text) = std::str::from_utf8(header.as_bytes())
                && inner.store.parse(text, url).is_ok()
            {
                inner.changed = true;
            }
        }
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let inner = self.lock();
        let pairs: Vec<_> = inner
            .store
            .get_request_values(url)
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        if pairs.is_empty() {
            return None;
        }
        HeaderValue::from_bytes(pairs.join("; ").as_bytes()).ok()
    }
}

#[cfg(test)]
mod tests {
    use reqwest::cookie::CookieStore as _;

    use super::*;

    fn set(jar: &Jar, url: &str, cookies: &[&str]) {
        let headers: Vec<_> = cookies
            .iter()
            .map(|text| HeaderValue::from_str(text).unwrap())
            .collect();
        jar.set_cookies(&mut headers.iter(), &url.parse().unwrap());
    }

    fn sent(jar: &Jar, url: &str) -> Option<String> {
        let header = jar.cookies(&url.parse().unwrap())?;
        Some(header.to_str().unwrap().to_owned())
    }

    #[test]
    fn cookies_go_only_where_they_belong() {
        let jar = Jar::default();
        set(&jar, "https://a.io/x/y", &["own=1", "deep=2; Path=/x"]);
        set(
            &jar,
            "https://api.a.io/",
            &["all=3; Domain=a.io; Path=/", "safe=4; Secure"],
        );
        set(&jar, "https://b.io/", &["wrong=5; Domain=a.io"]);
        assert_eq!(sent(&jar, "https://a.io/").as_deref(), Some("all=3"));
        assert_eq!(sent(&jar, "http://api.a.io/").as_deref(), Some("all=3"));
        assert_eq!(sent(&jar, "https://b.io/"), None);
        assert_eq!(jar.list().len(), 4);
    }

    #[test]
    fn cookies_survive_a_restart_until_they_expire() {
        let jar = Jar::default();
        assert!(jar.save().is_none());
        let cookies = ["session=1", "long=2; Max-Age=1000", "gone=3; Max-Age=0"];
        set(&jar, "http://localhost:80/", &cookies);
        let saved = jar.save().unwrap();
        assert!(jar.save().is_none());
        let jar = Jar::load(&saved);
        let names: Vec<_> = jar.list().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["long", "session"]);

        let list = jar.list();
        assert!(list[0].expires.is_some() && list[1].expires.is_none());
        jar.remove(&list[0]);
        assert_eq!(
            sent(&jar, "http://localhost/").as_deref(),
            Some("session=1")
        );
        jar.clear();
        assert_eq!(jar.list(), []);
        assert_eq!(Jar::load(&Value::Null).list(), []);
    }
}
