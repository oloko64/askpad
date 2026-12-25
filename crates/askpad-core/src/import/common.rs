//! What all importers need.

use std::collections::HashSet;

use serde_json::Value;
use url::Url;

use crate::{
    built_ins::is_built_in,
    bundle::Item,
    model::{Auth, Body, Grant, KeyValue, OAuth2, PartValue, Request, Variable},
    oauth::is_loopback,
    resolve::{active_rows, add_headers},
};

/// Names after this one are only counted.
const MAX_NAMES: usize = 5;

/// Collects what could not be taken over, with the names of the requests.
#[derive(Debug, Default)]
pub struct Notes(Vec<(String, Vec<String>)>);

impl Notes {
    pub fn add(&mut self, what: impl Into<String>, place: &str) {
        let what = what.into();
        let index = self.0.iter().position(|(other, _)| *other == what);
        let index = index.unwrap_or_else(|| {
            self.0.push((what, Vec::new()));
            self.0.len() - 1
        });
        let places = &mut self.0[index].1;
        if !places.iter().any(|other| other == place) {
            places.push(place.to_owned());
        }
    }

    pub fn into_lines(self) -> Vec<String> {
        self.0
            .into_iter()
            .map(|(what, places)| {
                let names = places[..places.len().min(MAX_NAMES)].join(", ");
                match places.len().saturating_sub(MAX_NAMES) {
                    0 => format!("{what}: {names}"),
                    more => format!("{what}: {names} and {more} more"),
                }
            })
            .collect()
    }
}

/// Reads a field as text. Numbers and booleans are written out.
pub fn text(value: &Value, key: &str) -> String {
    as_text(&value[key])
}

pub fn as_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The items of a list. Anything else counts as empty.
pub fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

pub fn is_set(value: &Value, key: &str) -> bool {
    value[key].as_bool().unwrap_or(false)
}

/// Turns a query value into the text that it stands for.
pub fn decoded(row: &KeyValue) -> KeyValue {
    KeyValue {
        name: crate::url::decode(&row.name),
        value: crate::url::decode(&row.value),
        enabled: row.enabled,
    }
}

/// Like [`decoded`], for programs in which "+" is not a space.
pub fn percent_decoded(row: &KeyValue) -> KeyValue {
    let decode = |text: &str| {
        percent_encoding::percent_decode_str(text)
            .decode_utf8()
            .map_or_else(|_| text.to_owned(), Into::into)
    };
    KeyValue {
        name: decode(&row.name),
        value: decode(&row.value),
        enabled: row.enabled,
    }
}

/// What requests get from the folders around them. Folders of askpad have no variables,
/// so these are copied into each request that needs them.
#[derive(Debug, Clone, Default)]
pub struct Parent {
    pub auth: Option<Auth>,
    pub headers: Vec<KeyValue>,
    pub variables: Vec<Variable>,
}

impl Parent {
    /// The settings inside a folder, which win over the ones from outside.
    pub fn child(
        &self,
        auth: Option<Auth>,
        headers: &[KeyValue],
        variables: Vec<Variable>,
    ) -> Self {
        let mut child = Self {
            auth: auth.or_else(|| self.auth.clone()),
            headers: active_rows(headers).cloned().collect(),
            variables,
        };
        add_headers(&mut child.headers, &self.headers);
        for outer in &self.variables {
            if !child.variables.iter().any(|own| own.name == outer.name) {
                child.variables.push(outer.clone());
            }
        }
        child
    }

    pub fn apply_to_items(&self, items: &mut [Item]) {
        for item in items {
            match item {
                Item::Folder {
                    headers,
                    auth,
                    items,
                    ..
                } => {
                    let auth = Some(auth.clone()).filter(|auth| !auth.is_inherited());
                    let inside = self.child(auth, headers, Vec::new());
                    inside.apply_to_items(items);
                }
                Item::Request(request) => self.add_variables(request),
            }
        }
    }

    /// Copies only variables that the request uses, also through other variables or the
    /// settings of the folders.
    pub fn add_variables(&self, request: &mut Request) {
        let mut full = request.clone();
        if full.auth == Auth::Inherit
            && let Some(auth) = &self.auth
        {
            full.auth = auth.clone();
        }
        add_headers(&mut full.headers, &self.headers);
        loop {
            let mut used = HashSet::new();
            map_request(&mut full, &mut |text| {
                map_variables(text, |name| {
                    used.insert(name.to_owned());
                    None
                })
            });
            let is_new = |variable: &&Variable| {
                used.contains(&variable.name)
                    && !full.variables.iter().any(|own| own.name == variable.name)
            };
            let missing: Vec<_> = self.variables.iter().filter(is_new).cloned().collect();
            if missing.is_empty() {
                break;
            }
            full.variables.splice(0..0, missing);
        }
        request.variables = full.variables;
    }
}

/// Changes the texts that a folder or collection adds to requests.
pub fn map_settings(
    headers: &mut [KeyValue],
    auth: &mut Auth,
    change: &mut dyn FnMut(&mut String),
) {
    for header in headers {
        change(&mut header.name);
        change(&mut header.value);
    }
    map_auth(auth, change);
}

/// Changes every text of a request in which variables can be used.
pub fn map_request(request: &mut Request, map: &mut dyn FnMut(&str) -> String) {
    let mut change = |text: &mut String| *text = map(text);
    change(&mut request.method);
    change(&mut request.url);
    for row in request.params.iter_mut().chain(&mut request.headers) {
        change(&mut row.name);
        change(&mut row.value);
    }
    for variable in &mut request.variables {
        change(&mut variable.value);
    }
    map_auth(&mut request.auth, &mut change);
    match &mut request.body {
        Body::None => {}
        Body::Json { text } => change(text),
        Body::Text { text, content_type } => {
            change(text);
            change(content_type);
        }
        Body::GraphQl { query, variables } => {
            change(query);
            change(variables);
        }
        Body::Form { fields } => {
            for field in fields {
                change(&mut field.name);
                change(&mut field.value);
            }
        }
        Body::Multipart { parts } => {
            for part in parts {
                change(&mut part.name);
                change(&mut part.content_type);
                match &mut part.value {
                    PartValue::Text(text) | PartValue::File(text) => change(text),
                }
            }
        }
        Body::File { path, content_type } => {
            change(path);
            change(content_type);
        }
        Body::WebSocket { messages } => {
            for message in messages {
                change(&mut message.text);
            }
        }
    }
}

pub fn map_auth(auth: &mut Auth, change: &mut dyn FnMut(&mut String)) {
    match auth {
        Auth::Inherit | Auth::None => {}
        Auth::Bearer { token } => change(token),
        Auth::Basic { username, password } => {
            change(username);
            change(password);
        }
        Auth::ApiKey { name, value, .. } => {
            change(name);
            change(value);
        }
        Auth::OAuth2(settings) => {
            for text in [
                &mut settings.token_url,
                &mut settings.authorization_url,
                &mut settings.client_id,
                &mut settings.client_secret,
                &mut settings.scope,
                &mut settings.redirect_url,
            ] {
                change(text);
            }
            for row in &mut settings.extra {
                change(&mut row.name);
                change(&mut row.value);
            }
        }
    }
}

/// Fills in what other programs leave out, and says what must be changed for a login.
pub fn finish_oauth2(settings: &mut OAuth2, place: &str, notes: &mut Notes) {
    let default = OAuth2::default().redirect_url;
    if settings.redirect_url.trim().is_empty() || settings.grant == Grant::ClientCredentials {
        settings.redirect_url = default;
    } else if Url::parse(&settings.redirect_url).is_ok_and(|url| !is_loopback(&url)) {
        notes.add(
            format!(
                "The redirect address of the login must be on this computer, such as {default}. \
                 Change it here and at the provider"
            ),
            place,
        );
    }
}

/// Replaces the content of every `{{…}}`. The function gets the trimmed content
/// and returns `None` to keep the original text.
pub fn map_variables(text: &str, mut map: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let Some(length) = rest[start + 2..].find("}}") else {
            break;
        };
        let end = start + 2 + length + 2;
        let content = &rest[start + 2..end - 2];
        out.push_str(&rest[..start]);
        match map(content.trim()) {
            Some(new) => out.push_str(&new),
            None => out.push_str(&rest[start..end]),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Turns the generated values of Postman and Bruno into the ones of askpad.
pub fn convert_generated(text: &str, place: &str, notes: &mut Notes) -> String {
    map_variables(text, |name| match name {
        "$guid" | "$randomUUID" => Some("{{$uuid}}".into()),
        name if name.starts_with('$') && !is_built_in(name) => {
            notes.add(format!("The generated value {{{{{name}}}}}"), place);
            None
        }
        _ => None,
    })
}

/// Turns path parameters such as `/users/:id` into variables. The value comes
/// from the parameters of the request. The URL must not have a query.
pub fn path_params(request: &mut Request, values: &[(String, String)]) {
    let start = request.url.find("://").map_or(0, |index| index + 3);
    let (origin, rest) = request.url.split_at(start);
    let mut names = Vec::new();
    let segments: Vec<_> = rest
        .split('/')
        .enumerate()
        .map(|(index, segment)| match segment.strip_prefix(':') {
            Some(name) if index > 0 && !name.is_empty() => {
                names.push(name.to_owned());
                format!("{{{{{name}}}}}")
            }
            _ => segment.to_owned(),
        })
        .collect();
    request.url = format!("{origin}{}", segments.join("/"));
    for name in names {
        let value = values.iter().find(|(other, _)| *other == name);
        let value = value.map_or("", |(_, value)| value);
        // The parameter only passes on a variable with the same name.
        let is_same = map_variables(value, |inner| (inner == name).then(String::new)) != value;
        if !is_same && !request.variables.iter().any(|v| v.name == name) {
            let variable = Variable::new(name, value);
            request.variables.push(variable);
        }
    }
}

/// A body from text and a content type.
pub fn text_body(text: String, content_type: &str) -> Body {
    let essence = content_type.split(';').next().unwrap_or_default().trim();
    if essence.eq_ignore_ascii_case("application/json") {
        return Body::Json { text };
    }
    Body::Text {
        text,
        content_type: content_type.trim().to_owned(),
    }
}

/// Removes the header if the body adds the same one anyway.
pub fn drop_content_type(request: &mut Request) {
    let expected = match &request.body {
        Body::Json { .. } | Body::GraphQl { .. } => "application/json",
        Body::Form { .. } => "application/x-www-form-urlencoded",
        // The header needs a boundary that is chosen while sending.
        Body::Multipart { .. } => "multipart/form-data",
        Body::Text { content_type, .. } => content_type,
        _ => return,
    }
    .to_owned();
    request.headers.retain(|header| {
        !header.name.trim().eq_ignore_ascii_case("content-type")
            || !header.value.trim().eq_ignore_ascii_case(&expected)
    });
}

pub fn content_type(headers: &[KeyValue]) -> Option<&str> {
    headers
        .iter()
        .find(|header| header.enabled && header.name.trim().eq_ignore_ascii_case("content-type"))
        .map(|header| header.value.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_grouped() {
        let mut notes = Notes::default();
        for name in ["a", "a", "b", "c", "d", "e", "f", "g"] {
            notes.add("Scripts", name);
        }
        notes.add("Other", "x");
        assert_eq!(
            notes.into_lines(),
            ["Scripts: a, b, c, d, e and 2 more", "Other: x"]
        );
    }

    #[test]
    fn path_parameters_become_variables() {
        let mut request = Request {
            url: "https://a.io:80/:id/x/:own/:none".into(),
            ..Request::default()
        };
        let values = [("id", "7"), ("own", "{{ own }}")].map(|(a, b)| (a.into(), b.into()));
        path_params(&mut request, &values);
        assert_eq!(request.url, "https://a.io:80/{{id}}/x/{{own}}/{{none}}");
        let names: Vec<_> = request.variables.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["id", "none"]);
    }

    #[test]
    fn variables_are_replaced() {
        let map = |text: &str| map_variables(text, |name| (name == "a").then(|| "{{b}}".into()));
        assert_eq!(map("x{{ a }}{{c}} {{ {{a}}"), "x{{b}}{{c}} {{ {{a}}");
        assert_eq!(map("{{"), "{{");
    }
}
