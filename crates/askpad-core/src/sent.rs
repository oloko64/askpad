//! A request as it was sent, for showing it. Every part that can have a secret is kept in
//! two versions: as it was sent, and with dots.

use std::{fmt, sync::Arc};

use url::{Url, form_urlencoded};
use zeroize::Zeroizing;

use crate::{
    document::{Document, Syntax},
    json,
    model::Request,
    prepare::{PreparedBody, PreparedPartValue, PreparedRequest, prepare},
    sync::leaks::{hide_keys, is_secret_header, is_secret_name},
    url::decode,
    variables::{HIDDEN, Problem, UsedSecret, with_dots},
};

/// More of a body is not shown.
pub const MAX_SHOWN_BYTES: usize = 1024 * 1024;
/// Shorter values are also a part of other words.
const MIN_KNOWN_CHARS: usize = 6;
/// Read after the end of the shown part, so that a key at the end is still recognized.
const EXTRA_BYTES: usize = 4096;
const SCHEMES: [&str; 4] = ["basic", "bearer", "digest", "token"];

/// A request as it is given to the connection. `Host` and usually `Content-Length` are added
/// after that.
#[derive(Clone, PartialEq, Eq)]
pub struct FinalRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub has_body: bool,
}

impl fmt::Debug for FinalRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<_> = self.headers.iter().map(|(name, _)| name).collect();
        f.debug_struct("FinalRequest")
            .field("method", &self.method)
            .field("headers", &names)
            .finish_non_exhaustive()
    }
}

/// A text as it was sent and with its secrets hidden.
#[derive(Clone, PartialEq, Eq)]
pub struct Text {
    sent: String,
    hidden: String,
}

impl Text {
    fn is_named(&self, name: &str) -> bool {
        self.sent.eq_ignore_ascii_case(name)
    }

    pub fn get(&self, with_secrets: bool) -> &str {
        if with_secrets {
            &self.sent
        } else {
            &self.hidden
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Header {
    pub name: Text,
    pub value: Text,
    /// It is not from the request or its collection.
    pub is_added: bool,
}

/// One request on the way through redirects.
pub struct Step {
    pub method: Text,
    pub url: Text,
    pub headers: Vec<Header>,
    pub has_body: bool,
    /// `None` until there is an answer.
    pub status: Option<u16>,
    address: Url,
}

/// How a part of a step differs from the step before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Same,
    Added,
    Removed,
}

pub struct HeaderChange<'a> {
    pub header: &'a Header,
    pub change: Change,
    /// Why it was removed, or that it replaces another value.
    pub reason: Option<&'static str>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SentPart {
    pub name: Text,
    pub value: Text,
    pub is_file: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub enum SentBody {
    Empty,
    Text {
        size: usize,
    },
    Parts(Vec<SentPart>),
    /// The path. The content is not read again.
    File(Text),
}

/// How a body with text is shown.
pub struct BodyDocuments {
    pub sent: Arc<Document>,
    pub hidden: Arc<Document>,
    pub is_cut: bool,
}

pub struct Sent {
    /// The first is what the user sent. Each redirect adds one.
    pub steps: Vec<Step>,
    /// The user name of basic auth, which cannot be read in the header.
    pub user_name: Option<Text>,
    pub body: SentBody,
    pub secrets: Vec<UsedSecret>,
    /// What looks wrong about the values. Has no secrets.
    pub warnings: Vec<String>,
    /// It was given to the connection. That does not mean that the server got it.
    pub is_sent: bool,
    body_text: Text,
    is_form: bool,
    hider: Hider,
}

/// Finds secrets in texts that were prepared for the hidden version.
struct Hider {
    known: Vec<Zeroizing<String>>,
    /// All values, also short ones.
    values: Vec<Zeroizing<String>>,
    /// The hidden version could not be made, so nothing of it is known.
    hides_all: bool,
}

impl Hider {
    /// For the text of a user.
    fn hide(&self, text: &str) -> String {
        if self.hides_all && !text.is_empty() {
            return HIDDEN.to_owned();
        }
        let mut hidden = hide_keys(text);
        for value in &self.known {
            hidden = hidden.replace(value.as_str(), HIDDEN);
        }
        hidden
    }

    fn text(&self, sent: &str, hidden: &str) -> Text {
        Text {
            sent: sent.to_owned(),
            hidden: with_dots(&self.hide(hidden)),
        }
    }

    fn header(&self, name: &str, value: &str, hidden: &str) -> Text {
        if !is_secret_header(name, value) {
            return self.text(value, hidden);
        }
        let scheme = value
            .split_once(' ')
            .map(|(scheme, _)| scheme)
            .filter(|scheme| SCHEMES.contains(&scheme.to_lowercase().as_str()));
        let hidden = match scheme {
            _ if value.trim().is_empty() => String::new(),
            Some(scheme) if value[scheme.len()..].trim().is_empty() => scheme.to_owned(),
            Some(scheme) => format!("{scheme} {HIDDEN}"),
            None => HIDDEN.to_owned(),
        };
        Text {
            sent: value.to_owned(),
            hidden: with_dots(&hidden),
        }
    }

    fn url(&self, url: &Url, hidden: &Url) -> Text {
        let mut hidden = hidden.clone();
        // Without a scheme, it depends on the host, which can be hidden.
        let _ = hidden.set_scheme(url.scheme());
        let pairs = hidden.query().map(hide_pairs);
        hidden.set_query(pairs.as_deref());
        self.text(url.as_str(), hidden.as_str())
    }
}

/// Servers often repeat parts of an address when they redirect.
fn hide_repeated(url: &Url, hider: &Hider) -> Text {
    let mut hidden = url.clone();
    let segments = url.path().split('/').map(|segment| {
        let text = decode(&segment.replace('+', "%2B"));
        let is_secret = hider.values.iter().any(|value| text == value.as_str())
            || hider
                .known
                .iter()
                .any(|value| text.contains(value.as_str()));
        if is_secret { HIDDEN } else { segment }
    });
    hidden.set_path(&segments.collect::<Vec<_>>().join("/"));
    if url.query().is_some_and(|query| !query.is_empty()) {
        hidden.set_query(Some(HIDDEN));
    }
    hider.text(url.as_str(), hidden.as_str())
}

/// Hides the values in `a=1&token=2` whose names say that they are secret.
pub(crate) fn hide_pairs(text: &str) -> String {
    let pairs = text.split('&').map(|pair| match pair.split_once('=') {
        Some((name, value)) if !value.is_empty() && is_secret_name(&decode(name)) => {
            format!("{name}={HIDDEN}")
        }
        _ => pair.to_owned(),
    });
    pairs.collect::<Vec<_>>().join("&")
}

impl Sent {
    /// `hidden`, `secrets` and `problems` are from [`trace`](crate::resolve::trace). There are
    /// only problems if the user sends the request anyway.
    pub fn new(
        request: &PreparedRequest,
        hidden: &Request,
        secrets: Vec<UsedSecret>,
        problems: &[Problem],
    ) -> Self {
        let is_same_kind = |hidden: &PreparedRequest| {
            hidden.headers.len() == request.headers.len()
                && std::mem::discriminant(&hidden.body) == std::mem::discriminant(&request.body)
        };
        let hidden = prepare(hidden).ok().filter(is_same_kind);
        let values: Vec<_> = secrets
            .iter()
            .filter_map(|secret| secret.value.as_ref())
            .map(|value| Zeroizing::new(value.trim().to_owned()))
            .filter(|value| !value.is_empty())
            .collect();
        let mut known: Vec<_> = values
            .iter()
            .filter(|value| value.chars().count() >= MIN_KNOWN_CHARS)
            .cloned()
            .collect();
        // A secret can be a part of another one.
        known.sort_by_key(|value| std::cmp::Reverse(value.len()));
        let hider = Hider {
            known,
            values,
            hides_all: hidden.is_none(),
        };
        let hidden = hidden.as_ref().unwrap_or(request);

        let headers = request.headers.iter().zip(&hidden.headers);
        let headers = headers
            .map(|((name, value), (hidden_name, hidden_value))| Header {
                name: hider.text(name, hidden_name),
                value: hider.header(name, value, hidden_value),
                is_added: false,
            })
            .collect();
        let user_names = request.basic_auth.as_ref().zip(hidden.basic_auth.as_ref());
        let (body, body_text) = body(&hider, &request.body, &hidden.body);
        let is_form = request
            .header("content-type")
            .is_some_and(|value| value.starts_with("application/x-www-form-urlencoded"));
        let first = Step {
            method: hider.text(&request.method, &hidden.method),
            url: hider.url(&request.url, &hidden.url),
            headers,
            has_body: body != SentBody::Empty,
            status: None,
            address: request.url.clone(),
        };
        Self {
            steps: vec![first],
            user_name: user_names.map(|((name, _), (hidden, _))| hider.text(name, hidden)),
            body,
            warnings: warnings(request, &secrets, problems, is_form),
            secrets,
            is_sent: false,
            body_text,
            is_form,
            hider,
        }
    }

    /// Adds a step, or completes the first one with the headers that are really used.
    pub fn sending(&mut self, request: FinalRequest) {
        let is_first = !std::mem::replace(&mut self.is_sent, true);
        let last = self.steps.last_mut().expect("there is always one");
        let mut own = if is_first {
            std::mem::take(&mut last.headers)
        } else {
            last.headers.clone()
        };
        let headers = request.headers.into_iter().map(|(name, value)| {
            let is_same = |own: &Header| {
                own.name.sent.eq_ignore_ascii_case(&name) && (is_first || own.value.sent == value)
            };
            let own = own.iter().position(is_same).map(|index| own.remove(index));
            let is_added = own.as_ref().is_none_or(|own| own.is_added);
            let (name, hidden) = match own {
                Some(own) => (own.name, own.value.hidden),
                None => (self.hider.text(&name, &name), value.clone()),
            };
            let value = self.hider.header(&name.sent, &value, &hidden);
            Header {
                name,
                value,
                is_added,
            }
        });
        let headers = headers.collect();
        if is_first {
            last.headers = headers;
            return;
        }
        self.steps.push(Step {
            method: self.hider.text(&request.method, &request.method),
            url: hide_repeated(&request.url, &self.hider),
            headers,
            has_body: request.has_body,
            status: None,
            address: request.url,
        });
    }

    /// The last step has an answer.
    pub fn answered(&mut self, status: u16) {
        if let Some(step) = self.steps.last_mut() {
            step.status = Some(status);
        }
    }

    /// The headers of a step and those that the step before had. The first step has no
    /// changes.
    pub fn header_changes(&self, step: usize) -> Vec<HeaderChange<'_>> {
        let current = &self.steps[step];
        let row = |header, change, reason| HeaderChange {
            header,
            change,
            reason,
        };
        let Some(previous) = step.checked_sub(1).map(|index| &self.steps[index]) else {
            let headers = current.headers.iter();
            return headers
                .map(|header| row(header, Change::Same, None))
                .collect();
        };
        let is_other_server = previous.address.origin() != current.address.origin();
        let lost_body = previous.has_body && !current.has_body;
        let mut left: Vec<_> = current.headers.iter().collect();
        let mut take = |is_wanted: &dyn Fn(&Header) -> bool| {
            let index = left.iter().position(|header| is_wanted(header))?;
            Some(left.remove(index))
        };
        let mut rows = Vec::new();
        // Unchanged ones go first, so that they are not taken for a new value.
        let same: Vec<_> = previous
            .headers
            .iter()
            .map(|old| {
                take(&|new| new.name.is_named(&old.name.sent) && new.value.sent == old.value.sent)
            })
            .collect();
        for (old, same) in previous.headers.iter().zip(same) {
            if let Some(same) = same {
                rows.push(row(same, Change::Same, None));
                continue;
            }
            let name = old.name.sent.to_lowercase();
            if let Some(new) = take(&|new| new.name.is_named(&name)) {
                rows.push(row(old, Change::Removed, None));
                rows.push(row(new, Change::Added, Some("Value changed")));
                continue;
            }
            let reason = if lost_body && name.starts_with("content-") {
                Some("Belongs to the body")
            } else if is_other_server {
                Some("Not sent to another server")
            } else {
                None
            };
            rows.push(row(old, Change::Removed, reason));
        }
        rows.extend(
            left.into_iter()
                .map(|header| row(header, Change::Added, None)),
        );
        rows
    }

    /// Takes time for a large body, so it is only made when it is shown.
    pub fn documents(&self) -> BodyDocuments {
        let Text { sent, hidden } = &self.body_text;
        let known = self.hider.known.iter().map(|value| value.len());
        let extra = known.max().unwrap_or(0).max(EXTRA_BYTES);
        let hidden = start_of(hidden, MAX_SHOWN_BYTES + extra);
        let hidden = if self.is_form {
            self.hider.hide(&hide_pairs(hidden))
        } else {
            self.hider.hide(hidden)
        };
        let is_json = json::check_template(start_of(sent, MAX_SHOWN_BYTES)).is_ok();
        let syntax = if is_json { Syntax::Json } else { Syntax::Plain };
        let document = |text: &str| {
            let text = start_of(text, MAX_SHOWN_BYTES).to_owned();
            Arc::new(Document::new(text, syntax))
        };
        BodyDocuments {
            sent: document(sent),
            hidden: document(&with_dots(&hidden)),
            is_cut: sent.len() > MAX_SHOWN_BYTES,
        }
    }
}

fn start_of(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes)]
}

fn body(hider: &Hider, sent: &PreparedBody, hidden: &PreparedBody) -> (SentBody, Text) {
    let mut text = Text {
        sent: String::new(),
        hidden: String::new(),
    };
    let body = match (sent, hidden) {
        (PreparedBody::Text(sent), PreparedBody::Text(hidden)) => {
            text.sent.clone_from(sent);
            text.hidden.clone_from(hidden);
            SentBody::Text { size: sent.len() }
        }
        (PreparedBody::File(sent), PreparedBody::File(hidden)) => {
            SentBody::File(hider.text(&sent.display().to_string(), &hidden.display().to_string()))
        }
        (PreparedBody::Multipart(sent), PreparedBody::Multipart(hidden)) => {
            let parts = sent.iter().zip(hidden).map(|(sent, hidden)| {
                let as_text = |value: &PreparedPartValue| match value {
                    PreparedPartValue::Text(text) => (text.clone(), false),
                    PreparedPartValue::File(path) => (path.display().to_string(), true),
                };
                let (value, is_file) = as_text(&sent.value);
                let (hidden_value, _) = as_text(&hidden.value);
                let is_secret = !is_file && !value.is_empty() && is_secret_name(&sent.name);
                let hidden_value = if is_secret { HIDDEN } else { &hidden_value };
                SentPart {
                    name: hider.text(&sent.name, &hidden.name),
                    value: hider.text(&value, hidden_value),
                    is_file,
                }
            });
            SentBody::Parts(parts.collect())
        }
        _ => SentBody::Empty,
    };
    (body, text)
}

/// Mistakes that are hard to see, also with the secrets on the screen.
fn warnings(
    request: &PreparedRequest,
    secrets: &[UsedSecret],
    problems: &[Problem],
    is_form: bool,
) -> Vec<String> {
    let mut found = Vec::new();
    let has_edges = |text: &str| text != text.trim();
    if let Some((name, password)) = &request.basic_auth {
        for (what, value) in [("user name", name), ("password", password)] {
            if has_edges(value) {
                found.push(format!(
                    "The {what} starts or ends with a space or a line break"
                ));
            }
        }
    }
    if let Some(value) = request.header("authorization") {
        let mut words = value.split_whitespace().map(str::to_lowercase);
        let scheme = words.next().filter(|word| SCHEMES.contains(&word.as_str()));
        match (scheme, words.next()) {
            (Some(scheme), Some(next)) if scheme == next => {
                found.push(format!("Authorization has \"{scheme}\" twice"));
            }
            (Some(_), None) => found.push("Authorization has no value".into()),
            _ => {}
        }
    }
    let form = match &request.body {
        PreparedBody::Text(text) if is_form => text.as_str(),
        _ => "",
    };
    // Everywhere else, spaces around a value are removed before it is sent.
    let is_sent = |value: &str| {
        let form = form_urlencoded::parse(form.as_bytes());
        let mut pairs = request.url.query_pairs().chain(form);
        pairs.any(|(_, sent)| sent.contains(value)) || match &request.body {
            PreparedBody::Text(text) => text.contains(value),
            PreparedBody::Multipart(parts) => parts.iter().any(
                |part| matches!(&part.value, PreparedPartValue::Text(text) if text.contains(value)),
            ),
            PreparedBody::Empty | PreparedBody::File(_) => false,
        }
    };
    let as_text = |name: &str| format!("{{{{{name}}}}} has no value and was sent as text");
    for problem in problems {
        if let Problem::Empty(name) = problem {
            found.push(as_text(name));
        }
    }
    for secret in secrets {
        let name = &secret.name;
        match &secret.value {
            None => found.push(as_text(name)),
            Some(value) if has_edges(value) && is_sent(value) => found.push(format!(
                "The value of {{{{{name}}}}} starts or ends with a space or a line break"
            )),
            Some(_) => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{ApiKeyPlacement, Auth, Body, Collection, KeyValue, Part, PartValue, Variable},
        resolve::trace,
        variables::{Scopes, Source},
    };

    fn scopes(secrets: &[(&str, &str)], plain: &[(&str, &str)]) -> Scopes {
        let secrets = secrets.iter().map(|(name, value)| Variable {
            secret: true,
            ..Variable::new(*name, *value)
        });
        let plain = plain
            .iter()
            .map(|(name, value)| Variable::new(*name, *value));
        let mut scopes = Scopes::default();
        scopes.add(
            Source::Environment("Staging".into()),
            &secrets.chain(plain).collect::<Vec<_>>(),
        );
        scopes
    }

    fn sent_from(request: &Request, collection: Option<&Collection>, scopes: &Scopes) -> Sent {
        let traced = trace(request, collection, scopes);
        let prepared = prepare(&traced.resolved.request).unwrap();
        Sent::new(
            &prepared,
            &traced.hidden,
            traced.secrets,
            &traced.resolved.problems,
        )
    }

    fn sent(request: &Request, scopes: &Scopes) -> Sent {
        sent_from(request, None, scopes)
    }

    fn request() -> Request {
        Request {
            url: "https://a.io/x".into(),
            ..Request::default()
        }
    }

    fn final_request(method: &str, url: &str, headers: &[(&str, &str)]) -> FinalRequest {
        let headers = headers.iter();
        FinalRequest {
            method: method.into(),
            url: url.parse().unwrap(),
            headers: headers
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            has_body: !matches!(method, "GET" | "HEAD"),
        }
    }

    fn json(text: &str) -> Body {
        Body::Json { text: text.into() }
    }

    /// Everything that is on the screen.
    fn all(sent: &Sent, with_secrets: bool) -> String {
        let mut out = Vec::new();
        for step in &sent.steps {
            out.extend([step.method.get(with_secrets), step.url.get(with_secrets)]);
            for header in &step.headers {
                out.extend([
                    header.name.get(with_secrets),
                    header.value.get(with_secrets),
                ]);
            }
        }
        out.extend(sent.user_name.as_ref().map(|name| name.get(with_secrets)));
        match &sent.body {
            SentBody::Parts(parts) => {
                for part in parts {
                    out.extend([part.name.get(with_secrets), part.value.get(with_secrets)]);
                }
            }
            SentBody::File(path) => out.push(path.get(with_secrets)),
            SentBody::Empty | SentBody::Text { .. } => {}
        }
        out.extend(sent.warnings.iter().map(String::as_str));
        let documents = sent.documents();
        let body = if with_secrets {
            documents.sent
        } else {
            documents.hidden
        };
        out.push(body.text());
        out.join("\n")
    }

    #[test]
    fn secrets_are_hidden_everywhere() {
        let scopes = scopes(
            &[("token", "hush&1"), ("n", "123")],
            &[("plain", "seen"), ("outer", "a-{{token}}")],
        );
        let request = Request {
            method: "POST".into(),
            url: "https://a.io/{{token}}/{{plain}}".into(),
            params: vec![
                KeyValue::new("q", "{{outer}}"),
                KeyValue::new("api_key", "hush-param"),
                KeyValue::new("access_token", "{{plain}}-hush"),
            ],
            headers: vec![
                KeyValue::new("X-Some", "v {{token}} {{plain}}"),
                KeyValue::new("X-Api-Key", "hush-header"),
            ],
            auth: Auth::Bearer {
                token: "hush-bearer".into(),
            },
            body: json(
                r#"{"a":"{{token}}","b":{{n}},"password":"hush-typed","c":"{{plain}}","d":"hush&1"}"#,
            ),
            ..request()
        };
        let sent = sent(&request, &scopes);
        let hidden = all(&sent, false);
        assert!(
            !hidden.contains("hush") && !hidden.contains("123"),
            "{hidden}"
        );
        assert!(!hidden.contains(HIDDEN), "{hidden}");
        assert!(hidden.contains("https://a.io/•••/seen?q=a-•••&api_key=•••"));
        assert!(hidden.contains("v ••• seen") && hidden.contains("Bearer •••"));
        assert!(hidden.contains(r#"{"a":"•••","b":•••,"password":"•••","c":"seen","d":"•••"}"#));
        let shown = all(&sent, true);
        for part in [
            "hush%261",
            "hush-param",
            "hush-header",
            "hush-bearer",
            "hush-typed",
        ] {
            assert!(shown.contains(part), "{part} is missing in {shown}");
        }
        assert!(!shown.contains("•••"));
        let used: Vec<_> = sent.secrets.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(used, ["token", "n"]);
        assert_eq!(sent.secrets[0].source.to_string(), "environment Staging");
        assert!(!format!("{:?}", sent.secrets).contains("hush"));
    }

    #[test]
    fn forms_parts_and_basic_auth_are_hidden() {
        let scopes = scopes(&[("token", "hush token")], &[]);
        let form = Request {
            auth: Auth::Basic {
                username: "me".into(),
                password: "{{token}}".into(),
            },
            body: Body::Form {
                fields: vec![
                    KeyValue::new("a", "{{token}}"),
                    KeyValue::new("password", "hush-typed"),
                    KeyValue::new("b", "1"),
                ],
            },
            ..request()
        };
        let sent = sent(&form, &scopes);
        let hidden = all(&sent, false);
        let encoded = "bWU6aHVzaCB0b2tlbg==";
        assert!(
            !hidden.contains("hush") && !hidden.contains(encoded),
            "{hidden}"
        );
        assert!(hidden.contains("Basic •••") && hidden.contains("a=•••&password=•••&b=1"));
        assert_eq!(sent.user_name.as_ref().unwrap().get(false), "me");
        assert!(all(&sent, true).contains(encoded));

        let part = |name: &str, value| Part {
            name: name.into(),
            value,
            ..Part::default()
        };
        let parts = Request {
            body: Body::Multipart {
                parts: vec![
                    part("a", PartValue::Text("{{token}}".into())),
                    part("secret", PartValue::Text("hush-typed".into())),
                    part("file", PartValue::File("/tmp/a.png".into())),
                ],
            },
            ..request()
        };
        let hidden = all(&super::tests::sent(&parts, &scopes), false);
        assert!(
            !hidden.contains("hush") && hidden.contains("/tmp/a.png"),
            "{hidden}"
        );
    }

    #[test]
    fn a_collection_gives_no_secrets_away() {
        let collection = Collection {
            headers: vec![
                KeyValue::new("X-Token", "hush-header"),
                KeyValue::new("X-Team", "blue"),
            ],
            auth: Auth::ApiKey {
                name: "key".into(),
                value: "hush-key".into(),
                placement: ApiKeyPlacement::Query,
            },
            ..Collection::new("c")
        };
        let sent = sent_from(&request(), Some(&collection), &Scopes::default());
        let hidden = all(&sent, false);
        assert!(
            !hidden.contains("hush") && hidden.contains("blue"),
            "{hidden}"
        );
        assert!(all(&sent, true).contains("key=hush-key"));
    }

    #[test]
    fn without_secrets_both_versions_are_the_same() {
        let request = Request {
            url: "https://a.io/{{$uuid}}/{{$uuid}}?a={{$randomInt}}".into(),
            headers: vec![KeyValue::new("X-Id", "{{id}}")],
            body: json(r#"{"id":"{{$uuid}}","name":"{{$randomFullName}}"}"#),
            ..request()
        };
        let sent = sent(&request, &scopes(&[], &[("id", "{{$randomString}}")]));
        assert_eq!(all(&sent, false), all(&sent, true));
        // Values inside of a secret do not mix up those after it.
        let request = Request {
            url: "https://a.io/{{id}}/{{$uuid}}".into(),
            ..request
        };
        let sent = super::tests::sent(&request, &scopes(&[("id", "{{$uuid}}")], &[]));
        let last = |text: &Text, shown| text.get(shown).rsplit('/').next().unwrap().to_owned();
        assert_eq!(
            last(&sent.steps[0].url, false),
            last(&sent.steps[0].url, true)
        );
        assert!(
            sent.steps[0]
                .url
                .get(false)
                .starts_with("https://a.io/•••/")
        );
    }

    #[test]
    fn what_cannot_be_hidden_in_part_is_hidden_as_a_whole() {
        let scopes = scopes(&[("port", "8080"), ("id", "424242")], &[]);
        let port = Request {
            url: "http://a.io:{{port}}/x".into(),
            headers: vec![KeyValue::new("X-Some", "plain")],
            ..request()
        };
        let hidden = all(&sent(&port, &scopes), false);
        assert!(
            !hidden.contains("8080") && !hidden.contains("a.io"),
            "{hidden}"
        );
        assert!(!hidden.contains("plain"), "{hidden}");
        let graphql = Request {
            body: Body::GraphQl {
                query: "{ me }".into(),
                variables: r#"{"id":{{id}}}"#.into(),
            },
            ..request()
        };
        let sent = sent(&graphql, &scopes);
        assert!(!all(&sent, false).contains("424242"));
        assert!(all(&sent, true).contains("424242"));
    }

    #[test]
    fn a_hidden_host_keeps_the_scheme_that_was_used() {
        let request = Request {
            url: "{{host}}/x".into(),
            ..request()
        };
        let sent = sent(&request, &scopes(&[("host", "localhost:9")], &[]));
        assert_eq!(sent.steps[0].url.get(true), "http://localhost:9/x");
        assert_eq!(sent.steps[0].url.get(false), "http://•••/x");
    }

    #[test]
    fn the_headers_of_the_engine_replace_the_prepared_ones() {
        let request = Request {
            headers: vec![
                KeyValue::new("X-A", "{{token}}"),
                KeyValue::new("X-B", "1"),
                KeyValue::new("X-A", "2"),
            ],
            ..request()
        };
        let mut sent = sent(&request, &scopes(&[("token", "hush-1")], &[]));
        assert!(!sent.is_sent);
        let headers = [
            ("x-a", "hush-1"),
            ("x-a", "2"),
            ("x-b", "1"),
            ("user-agent", "askpad"),
            ("cookie", "sid=hush"),
            ("authorization", "Bearer hush-access"),
        ];
        sent.sending(final_request("GET", "https://a.io/x", &headers));
        assert!(sent.is_sent);
        assert_eq!(sent.steps.len(), 1);
        let rows: Vec<_> = sent.steps[0]
            .headers
            .iter()
            .map(|h| (h.name.get(false), h.value.get(false), h.is_added))
            .collect();
        let expected = [
            ("X-A", "•••", false),
            ("X-A", "2", false),
            ("X-B", "1", false),
            ("user-agent", "askpad", true),
            ("cookie", "•••", true),
            ("authorization", "Bearer •••", true),
        ];
        assert_eq!(rows, expected);
    }

    #[test]
    fn mistakes_are_reported_only_when_they_are_sent() {
        let scopes = scopes(&[("token", "hush ")], &[("empty", "")]);
        let warnings = |request: Request| sent(&request, &scopes).warnings.join("; ");
        let bearer = |token: &str| Request {
            auth: Auth::Bearer {
                token: token.into(),
            },
            ..request()
        };
        assert_eq!(warnings(bearer("{{token}}")), "");
        assert!(warnings(bearer("Bearer {{token}}")).contains("\"bearer\" twice"));
        assert_eq!(
            warnings(bearer("{{empty}}")),
            "{{empty}} has no value and was sent as text"
        );
        let basic = Request {
            auth: Auth::Basic {
                username: "me".into(),
                password: "{{token}}".into(),
            },
            ..request()
        };
        assert_eq!(
            warnings(basic),
            "The password starts or ends with a space or a line break"
        );
        for request in [
            Request {
                params: vec![KeyValue::new("a", "{{token}}")],
                ..request()
            },
            Request {
                body: json(r#"{"a":"{{token}}"}"#),
                ..request()
            },
            Request {
                body: Body::Form {
                    fields: vec![KeyValue::new("a", "{{token}}")],
                },
                ..request()
            },
        ] {
            assert!(warnings(request).contains("The value of {{token}} starts or ends"));
        }
        let mut locked = Scopes::default();
        let no_value = Variable {
            secret: true,
            ..Variable::new("token", "")
        };
        locked.add(Source::Collection, &[no_value]);
        let sent = super::tests::sent(&bearer("{{token}}"), &locked);
        assert!(sent.warnings[0].contains("{{token}} has no value"));
    }

    #[test]
    fn a_large_body_is_cut_without_showing_a_part_of_a_key() {
        let start = format!(
            "{{\"a\":\"{}\",\"token\":\"",
            "x".repeat(MAX_SHOWN_BYTES - 40)
        );
        let text = format!("{start}{}\"}}", "hush".repeat(10_000));
        let request = Request {
            body: json(&text),
            ..request()
        };
        let documents = sent(&request, &Scopes::default()).documents();
        assert!(documents.is_cut);
        assert!(documents.sent.text().contains("hush"));
        assert!(!documents.hidden.text().contains("hush"));

        let key = "-----BEGIN PRIVATE KEY-----\nhush\nhush\n-----END PRIVATE KEY-----\nafter";
        let request = Request {
            body: Body::Text {
                text: key.into(),
                content_type: String::new(),
            },
            ..request
        };
        let documents = sent(&request, &Scopes::default()).documents();
        assert_eq!(documents.hidden.text(), "•••\nafter");
    }

    #[test]
    #[ignore = "measures time, run with --release"]
    fn a_huge_body_does_not_block() {
        let row = r#"{"id":1,"name":"some text","token":"hush-hush"},"#;
        let rows = row.repeat(50 * 1024 * 1024 / row.len());
        let request = Request {
            body: json(&format!("[{rows}{{\"a\":\"{{{{token}}}}\"}}]")),
            ..request()
        };
        let scopes = scopes(&[("token", "hush-1")], &[]);
        let measure = |name: &str, start: std::time::Instant| {
            let time = start.elapsed();
            println!("{name}: {time:?}");
            time
        };
        let start = std::time::Instant::now();
        let resolved = crate::resolve::resolve(&request, None, &scopes);
        prepare(&resolved.request).unwrap();
        let before = measure("only sending", start);
        let start = std::time::Instant::now();
        let sent = sent(&request, &scopes);
        let after = measure("with the sent request", start);
        assert!(after < before * 5, "{after:?} instead of {before:?}");
        let start = std::time::Instant::now();
        let documents = sent.documents();
        assert!(measure("opening it", start).as_millis() < 500);
        assert!(!documents.hidden.text().contains("hush"));
    }

    /// The rows of a step as `sign name: value (reason)`.
    fn rows(sent: &Sent, step: usize) -> Vec<String> {
        let changes = sent.header_changes(step).into_iter().map(|row| {
            let sign = match row.change {
                Change::Same => ' ',
                Change::Added => '+',
                Change::Removed => '-',
            };
            let reason = row
                .reason
                .map_or(String::new(), |text| format!(" ({text})"));
            let (name, value) = (row.header.name.get(false), row.header.value.get(false));
            format!("{sign} {name}: {value}{reason}")
        });
        changes.collect()
    }

    #[test]
    fn every_redirect_adds_a_step_with_its_changes() {
        let request = Request {
            method: "POST".into(),
            headers: vec![KeyValue::new("X-Id", "{{id}}")],
            auth: Auth::Bearer {
                token: "hush-bearer".into(),
            },
            body: json("{}"),
            ..request()
        };
        let mut sent = sent(&request, &scopes(&[("id", "abc")], &[]));
        let id = ("x-id", "abc");
        sent.sending(final_request(
            "POST",
            "https://a.io/x",
            &[
                id,
                ("authorization", "Bearer hush-bearer"),
                ("content-type", "application/json"),
                ("cookie", "sid=hush-1"),
            ],
        ));
        sent.answered(302);
        sent.sending(final_request(
            "GET",
            "https://a.io/abc/y?code=hush-code",
            &[
                id,
                ("authorization", "Bearer hush-bearer"),
                ("cookie", "sid=hush-2"),
            ],
        ));
        sent.answered(307);
        sent.sending(final_request(
            "GET",
            "https://b.io/y",
            &[id, ("x-new", "1")],
        ));
        assert_eq!(
            sent.steps
                .iter()
                .map(|step| step.status)
                .collect::<Vec<_>>(),
            [Some(302), Some(307), None]
        );
        // A short secret is known by its place, or because it is a whole part of a path.
        assert_eq!(sent.steps[1].url.get(false), "https://a.io/•••/y?•••");
        assert_eq!(
            sent.steps[1].url.get(true),
            "https://a.io/abc/y?code=hush-code"
        );
        assert_eq!(
            rows(&sent, 0),
            [
                "  X-Id: •••",
                "  Authorization: Bearer •••",
                "  Content-Type: application/json",
                "  cookie: •••",
            ]
        );
        assert_eq!(
            rows(&sent, 1),
            [
                "  X-Id: •••",
                "  Authorization: Bearer •••",
                "- Content-Type: application/json (Belongs to the body)",
                "- cookie: •••",
                "+ cookie: ••• (Value changed)",
            ]
        );
        assert_eq!(
            rows(&sent, 2),
            [
                "  X-Id: •••",
                "- Authorization: Bearer ••• (Not sent to another server)",
                "- cookie: ••• (Not sent to another server)",
                "+ x-new: 1",
            ]
        );
        let hidden = all(&sent, false);
        assert!(
            !hidden.contains("hush") && !hidden.contains("abc"),
            "{hidden}"
        );
    }

    #[test]
    fn two_headers_with_one_name_are_compared_by_their_values() {
        let mut sent = sent(&request(), &Scopes::default());
        sent.sending(final_request(
            "GET",
            "https://a.io/",
            &[("a", "1"), ("a", "2")],
        ));
        sent.sending(final_request(
            "GET",
            "https://a.io/",
            &[("a", "2"), ("a", "3")],
        ));
        assert_eq!(
            rows(&sent, 1),
            ["- a: 1", "+ a: 3 (Value changed)", "  a: 2"]
        );
    }
}
