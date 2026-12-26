//! Fills a request with the settings of its collection and the values of its variables.

use base64::{Engine as _, prelude::BASE64_STANDARD};

use crate::{
    json,
    log::Content,
    model::{Auth, Body, Collection, Grant, KeyValue, Message, OAuth2, Part, PartValue, Request},
    typed::{hide_in_collection, hide_in_request, used_names},
    variables::{Problem, Resolver, Scopes, Source, UsedSecret},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// Has no variables left, except those listed in `problems`.
    pub request: Request,
    pub problems: Vec<Problem>,
}

pub fn resolve(request: &Request, collection: Option<&Collection>, scopes: &Scopes) -> Resolved {
    let mut resolved = run(request, collection, &mut Resolver::new(scopes));
    check_json(request, &mut resolved);
    resolved
}

/// A request that is sent, and what is needed to show it later.
pub struct Traced {
    pub resolved: Resolved,
    /// The same request with [`HIDDEN`](crate::variables::HIDDEN) in the place of secrets,
    /// also of those that were typed into a field.
    pub hidden: Request,
    pub secrets: Vec<UsedSecret>,
}

/// Like [`resolve`], for a request that is shown after it was sent.
pub fn trace(request: &Request, collection: Option<&Collection>, scopes: &Scopes) -> Traced {
    let mut values = Resolver::traced(scopes);
    let mut resolved = run(request, collection, &mut values);
    check_json(request, &mut resolved);
    let trace = values.take_trace();

    let mut names: std::collections::BTreeSet<_> = scopes.names().into_iter().collect();
    let mut scopes = scopes.clone();
    let mut collection = collection.cloned();
    if let Some(collection) = &mut collection {
        let mut others = names.clone();
        others.extend(used_names(&(&request.headers, &request.auth)));
        let mut typed = Vec::new();
        hide_in_collection(
            &mut typed,
            &mut collection.headers,
            &mut collection.auth,
            &others,
        );
        names.extend(used_names(&(&collection.headers, &collection.auth)));
        scopes.add(Source::Collection, &typed);
    }
    // The variables are in the scopes already. Only the typed secrets are added here.
    let mut copy = Request {
        variables: Vec::new(),
        ..request.clone()
    };
    // A text can be large, and typed secrets are not looked for in it here.
    let has_rows = matches!(copy.body, Body::Form { .. } | Body::Multipart { .. });
    let text = (!has_rows).then(|| std::mem::replace(&mut copy.body, Body::None));
    hide_in_request(&mut copy, &names);
    if let Some(text) = text {
        copy.body = text;
    }
    scopes.add(Source::Request, &copy.variables);
    let mut hidden = Resolver::repeat_hidden(&scopes, &trace);
    let hidden = run(&copy, collection.as_ref(), &mut hidden).request;
    Traced {
        resolved,
        hidden,
        secrets: trace.secrets,
    }
}

/// Fills in the settings of the collection, but only marks the variables. Returns
/// the marks and the variables they stand for.
pub fn with_placeholders(
    request: &Request,
    collection: Option<&Collection>,
    scopes: &Scopes,
) -> (Request, Vec<(String, String)>) {
    let mut marks = Resolver::placeholders(scopes);
    let resolved = run(request, collection, &mut marks);
    (resolved.request, marks.take_placeholders())
}

/// Like [`resolve`], but gives the same result every time and has no secrets.
pub fn preview(request: &Request, collection: Option<&Collection>, scopes: &Scopes) -> Resolved {
    run(request, collection, &mut Resolver::preview(scopes))
}

fn run(request: &Request, collection: Option<&Collection>, values: &mut Resolver) -> Resolved {
    let mut headers = pairs(values, &request.headers);
    let mut auth = &request.auth;
    if let Some(collection) = collection {
        add_headers(&mut headers, &pairs(values, &collection.headers));
        if *auth == Auth::Inherit {
            auth = &collection.auth;
        }
    }

    let body = resolve_body(values, &request.body);
    let resolved = Request {
        method: values.resolve(&request.method),
        url: values.resolve_url(&request.url),
        params: pairs(values, &request.params),
        headers,
        auth: resolve_auth(values, auth),
        body,
        variables: Vec::new(),
        ..request.clone()
    };
    Resolved {
        request: resolved,
        problems: std::mem::take(&mut values.problems),
    }
}

/// Adds a problem if the body must be JSON and is not. What is sent decides, but the reason
/// comes from the text with the names of the variables, so it cannot show a value.
fn check_json(request: &Request, resolved: &mut Resolved) {
    let Some(sent) = resolved.request.body.json() else {
        return;
    };
    let (Body::Json { text } | Body::Text { text, .. }) = &request.body else {
        return;
    };
    let is_complete = resolved.problems.is_empty();
    if text.trim().is_empty() || is_complete && json::is_valid(sent) {
        return;
    }
    match json::check_template(text) {
        Err(problem) => resolved
            .problems
            .push(Problem::InvalidJson(problem.to_string())),
        Ok(()) if is_complete => resolved.problems.push(Problem::BrokenJson),
        // Without all values, nobody knows.
        Ok(()) => {}
    }
}

/// The settings that a request gets its token with, if it has some.
pub fn oauth2(
    request: &Request,
    collection: Option<&Collection>,
    scopes: &Scopes,
) -> Option<(OAuth2, Vec<Problem>)> {
    let auth = match (&request.auth, collection) {
        (Auth::Inherit, Some(collection)) => &collection.auth,
        (auth, _) => auth,
    };
    if !matches!(auth, Auth::OAuth2(_)) {
        return None;
    }
    let mut values = Resolver::new(scopes);
    match resolve_auth(&mut values, auth) {
        Auth::OAuth2(settings) => Some((*settings, values.problems)),
        _ => None,
    }
}

/// Fills in the variables of a WebSocket message.
pub fn resolve_message(message: &Message, scopes: &Scopes) -> Result<Content, String> {
    let mut values = Resolver::new(scopes);
    let text = values.resolve(&message.text);
    if let Some(problem) = values.problems.first() {
        return Err(problem.to_string());
    }
    if !message.binary {
        return Ok(Content::text(text));
    }
    let compact: String = text.split_whitespace().collect();
    BASE64_STANDARD
        .decode(compact)
        .map(|bytes| Content::Binary(bytes.into()))
        .map_err(|error| format!("The message is not valid Base64: {error}"))
}

/// Adds the headers from outside that are not there yet.
pub(crate) fn add_headers(headers: &mut Vec<KeyValue>, outer: &[KeyValue]) {
    let is_missing = |outer: &&KeyValue| {
        let name = outer.name.trim();
        !headers
            .iter()
            .any(|own| own.name.trim().eq_ignore_ascii_case(name))
    };
    let missing: Vec<_> = outer.iter().filter(is_missing).cloned().collect();
    headers.splice(0..0, missing);
}

/// The rows that are sent.
pub(crate) fn active_rows(rows: &[KeyValue]) -> impl Iterator<Item = &KeyValue> {
    rows.iter()
        .filter(|row| row.enabled && !row.name.trim().is_empty())
}

/// Leaves out disabled rows, so that their variables do not matter.
fn pairs(values: &mut Resolver, rows: &[KeyValue]) -> Vec<KeyValue> {
    active_rows(rows)
        .map(|row| KeyValue::new(values.resolve(&row.name), values.resolve(&row.value)))
        .collect()
}

fn resolve_auth(values: &mut Resolver, auth: &Auth) -> Auth {
    match auth {
        Auth::Inherit | Auth::None => Auth::None,
        Auth::Bearer { token } => Auth::Bearer {
            token: values.resolve(token),
        },
        Auth::Basic { username, password } => Auth::Basic {
            username: values.resolve(username),
            password: values.resolve(password),
        },
        Auth::ApiKey {
            name,
            value,
            placement,
        } => Auth::ApiKey {
            name: values.resolve(name),
            value: values.resolve(value),
            placement: *placement,
        },
        Auth::OAuth2(settings) => {
            // The rest does not matter, so its variables do not either.
            let mut login = |text: &str| match settings.grant {
                Grant::AuthorizationCode => values.resolve(text),
                Grant::ClientCredentials => String::new(),
            };
            let (authorization_url, redirect_url) = (
                login(&settings.authorization_url),
                login(&settings.redirect_url),
            );
            Auth::OAuth2(Box::new(OAuth2 {
                grant: settings.grant,
                token_url: values.resolve(&settings.token_url),
                authorization_url,
                client_id: values.resolve(&settings.client_id),
                client_secret: values.resolve(&settings.client_secret),
                scope: values.resolve(&settings.scope),
                client_auth: settings.client_auth,
                redirect_url,
                extra: pairs(values, &settings.extra),
            }))
        }
    }
}

fn resolve_body(values: &mut Resolver, body: &Body) -> Body {
    match body {
        Body::None => Body::None,
        // Messages are resolved when they are sent.
        Body::WebSocket { .. } => Body::WebSocket {
            messages: Vec::new(),
        },
        Body::Json { text } => Body::Json {
            text: values.resolve(text),
        },
        Body::Text { text, content_type } => Body::Text {
            text: values.resolve(text),
            content_type: values.resolve(content_type),
        },
        Body::GraphQl { query, variables } => Body::GraphQl {
            query: values.resolve(query),
            variables: values.resolve(variables),
        },
        Body::Form { fields } => Body::Form {
            fields: pairs(values, fields),
        },
        Body::Multipart { parts } => Body::Multipart {
            parts: parts
                .iter()
                .filter(|part| part.enabled && !part.name.is_empty())
                .map(|part| Part {
                    name: values.resolve(&part.name),
                    value: match &part.value {
                        PartValue::Text(text) => PartValue::Text(values.resolve(text)),
                        PartValue::File(path) => PartValue::File(values.resolve(path)),
                    },
                    content_type: values.resolve(&part.content_type),
                    enabled: true,
                })
                .collect(),
        },
        Body::File { path, content_type } => Body::File {
            path: values.resolve(path),
            content_type: values.resolve(content_type),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::Variable,
        prepare::{PreparedBody, prepare},
        variables::Source,
    };

    fn scopes(pairs: &[(&str, &str)]) -> Scopes {
        let variables: Vec<_> = pairs.iter().map(|(n, v)| Variable::new(*n, *v)).collect();
        let mut scopes = Scopes::default();
        scopes.add(Source::Collection, &variables);
        scopes
    }

    fn collection() -> Collection {
        Collection {
            headers: vec![
                KeyValue::new("Accept", "text/plain"),
                KeyValue::new("X-Team", "{{team}}"),
            ],
            auth: Auth::Bearer {
                token: "{{bearer}}".into(),
            },
            ..Collection::new("c")
        }
    }

    #[test]
    fn variables_work_everywhere() {
        let request = Request {
            url: "{{host}}/users/{{id}}".into(),
            params: vec![KeyValue::new("{{key}}", "{{text}}")],
            headers: vec![KeyValue::new("X-{{key}}", "{{id}}")],
            body: Body::Json {
                text: r#"{"id":{{id}},"text":"{{text}}"}"#.into(),
            },
            ..Request::default()
        };
        let scopes = scopes(&[
            ("host", "a.io"),
            ("id", "7"),
            ("key", "k"),
            ("text", "a&b"),
            ("team", "t"),
            ("bearer", "abc\n"),
        ]);
        let resolved = resolve(&request, Some(&collection()), &scopes);
        assert_eq!(resolved.problems, []);
        let prepared = prepare(&resolved.request).unwrap();
        assert_eq!(prepared.url.as_str(), "https://a.io/users/7?k=a%26b");
        assert_eq!(prepared.header("X-k"), Some("7"));
        assert_eq!(prepared.header("X-Team"), Some("t"));
        assert_eq!(prepared.header("Authorization"), Some("Bearer abc"));
        let body = PreparedBody::Text(r#"{"id":7,"text":"a&b"}"#.into());
        assert_eq!(prepared.body, body);
    }

    #[test]
    fn the_request_wins_over_the_collection() {
        let request = Request {
            url: "a.io".into(),
            headers: vec![KeyValue::new("accept", "text/html")],
            auth: Auth::None,
            ..Request::default()
        };
        let scopes = scopes(&[("team", "t")]);
        let resolved = resolve(&request, Some(&collection()), &scopes);
        let prepared = prepare(&resolved.request).unwrap();
        let expected = [("X-Team", "t"), ("accept", "text/html")];
        assert_eq!(
            prepared.headers,
            expected.map(|(n, v)| (n.to_owned(), v.to_owned()))
        );
        assert_eq!(resolved.problems, []);

        // A disabled header does not replace anything.
        let off = KeyValue {
            enabled: false,
            ..KeyValue::new("Accept", "{{nope}}")
        };
        let request = Request {
            headers: vec![off],
            ..request
        };
        let resolved = resolve(&request, Some(&collection()), &scopes);
        assert_eq!(resolved.request.headers[0].value, "text/plain");
        assert_eq!(resolved.problems, []);
    }

    #[test]
    fn reports_problems_once() {
        let request = Request {
            url: "a.io/{{x}}/{{x}}".into(),
            ..Request::default()
        };
        let resolved = resolve(&request, Some(&collection()), &Scopes::default());
        let names = ["team", "x", "bearer"].map(|name| Problem::Missing(name.into()));
        assert_eq!(resolved.problems, names);
    }

    #[test]
    fn notices_values_that_break_json() {
        let request = Request {
            body: Body::Json {
                text: r#"{"a":"{{a}}"}"#.into(),
            },
            ..Request::default()
        };
        let problems = |value| resolve(&request, None, &scopes(&[("a", value)])).problems;
        assert_eq!(problems("fine"), []);
        assert_eq!(problems(r#"say "hi""#), [Problem::BrokenJson]);
    }

    #[test]
    fn notices_json_that_was_typed_wrong() {
        let problems = |body: Body| {
            let request = Request {
                body,
                ..Request::default()
            };
            let scopes = scopes(&[("a", "hush-1"), ("rest", ", 2]"), ("type", "text/json")]);
            let resolved = resolve(&request, None, &scopes);
            let traced = trace(&request, None, &scopes);
            assert_eq!(traced.resolved, resolved);
            let problems = resolved.problems.iter().map(ToString::to_string);
            problems.collect::<Vec<_>>()
        };
        let json = |text: &str| problems(Body::Json { text: text.into() });
        let text = |text: &str, content_type: &str| {
            problems(Body::Text {
                text: text.into(),
                content_type: content_type.into(),
            })
        };
        let wrong = "[\n  \"{{a}}\",,\n  3\n]";
        let reason = "The JSON body is not valid. Line 2: expected value";
        assert_eq!(json(wrong), [reason]);
        for content_type in [
            "application/json",
            "Application/Problem+JSON; charset=utf-8",
            "{{type}}",
        ] {
            assert_eq!(text(wrong, content_type), [reason], "{content_type}");
        }
        for content_type in ["text/plain", "application/x-ndjson", "application/yaml", ""] {
            assert!(text(wrong, content_type).is_empty(), "{content_type}");
        }
        for valid in ["", " \n", "[1]", "[\"{{a}}\"]", "[1 {{rest}}"] {
            assert!(json(valid).is_empty(), "{valid}");
        }

        // Both are listed, because "Send anyway" is for all of them.
        let missing = "{{nope}} is not defined";
        assert_eq!(json("[{{nope}}]"), [missing]);
        assert_eq!(
            json("[{{nope}},]"),
            [
                missing,
                "The JSON body is not valid. Line 1: expected value"
            ]
        );
    }

    #[test]
    fn fills_messages() {
        let scopes = scopes(&[("id", "7"), ("data", "AQI=")]);
        let message = |text: &str, binary| Message {
            text: text.into(),
            binary,
            ..Message::default()
        };
        let resolve = |text, binary| resolve_message(&message(text, binary), &scopes);
        assert_eq!(
            resolve("{\"id\":{{id}}}", false),
            Ok(Content::text("{\"id\":7}"))
        );
        assert_eq!(
            resolve("{{data}}", true),
            Ok(Content::Binary(vec![1, 2].into()))
        );
        assert!(resolve("{{nope}}", false).is_err());
        assert!(resolve("?", true).is_err());
    }
}
