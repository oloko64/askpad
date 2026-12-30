//! Writes a collection in the format of Postman (v2.1).

use std::{
    fmt::Write as _,
    fs,
    io::{self, ErrorKind, Write as _},
    path::{Path, PathBuf},
};

use serde_json::{Map, Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    bundle::{Bundle, Converted, Encrypted, Item},
    files,
    import::common::{Notes, map_request, map_variables},
    library::resolved,
    model::{
        ApiKeyPlacement, Auth, Body, ClientAuth, Environment, Grant, KeyValue, PartValue, Request,
        Variable,
    },
    resolve::{active_rows, add_headers},
    storage::COLLECTION_FILE,
    url::encode_pairs,
    vault,
};

const SCHEMA: &str = "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";

/// Built-in variables that Postman does not have.
const ONLY_ASKPAD: [&str; 3] = ["$timestampMs", "$date", "$randomString"];

/// Returns the collection and the names of what was left out. The name is used
/// for a bundle that is only a part of a collection.
pub fn postman_collection(converted: Converted, name: &str) -> (String, Vec<String>) {
    let Converted { bundle, mut notes } = converted;
    let mut missing = Notes::default();
    let settings = bundle.collection.unwrap_or_default();
    let mut json = json!({
        "info": {
            "_postman_id": Uuid::new_v4(),
            "name": if settings.name.is_empty() { name } else { &settings.name },
            "schema": SCHEMA,
        },
        "item": items(&bundle.items, &settings.headers, &mut missing),
    });
    if !settings.variables.is_empty() {
        json["variable"] = settings.variables.iter().map(variable).collect();
    }
    if let Some(auth) = auth(&settings.auth) {
        json["auth"] = auth;
    }
    notes.extend(missing.into_lines());
    (pretty(&json), notes)
}

pub fn postman_environment(environment: &Environment) -> String {
    let values: Value = environment
        .variables
        .iter()
        .map(|row| {
            json!({
                "key": row.name,
                "value": guid(&row.value),
                "type": if row.secret { "secret" } else { "default" },
                "enabled": row.enabled,
            })
        })
        .collect();
    pretty(&json!({
        "id": Uuid::new_v4(),
        "name": environment.name,
        "values": values,
        "_postman_variable_scope": "environment",
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Askpad,
    Postman,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    /// The number of environments with a file of their own.
    pub environments: usize,
    /// What was left out.
    pub notes: Vec<String>,
}

/// Writes a file for askpad that has the secrets and is encrypted with a password. This
/// is slow on purpose.
pub fn write_encrypted(
    converted: Converted,
    password: &str,
    target: &Path,
) -> Result<Exported, vault::Error> {
    let file = Encrypted::new(&converted.bundle, password)?;
    let written = fs::write(target, file.to_json());
    written.map_err(|error| vault::Error::Other(error.to_string()))?;
    Ok(Exported {
        environments: 0,
        notes: converted.notes,
    })
}

/// Writes a file for askpad that has the secrets and that everybody can read. Only for
/// a user who confirmed that. `folders` are those that others may get to see.
pub fn write_readable(
    converted: Converted,
    target: &Path,
    folders: &[PathBuf],
) -> io::Result<Exported> {
    if is_in_collections(target, folders) {
        return Err(io::Error::other(
            "a file that is not encrypted cannot be saved with your collections. \
             Choose another folder",
        ));
    }
    write_private(target, &Zeroizing::new(converted.bundle.to_json()))?;
    Ok(Exported {
        environments: 0,
        notes: converted.notes,
    })
}

/// Only the user can read the file. A link in its place is replaced, not followed.
fn write_private(target: &Path, text: &str) -> io::Result<()> {
    let dir = target.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::Builder::new()
        .prefix(".askpad-")
        .tempfile_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    files::replace(file, target)
}

fn is_in_collections(target: &Path, folders: &[PathBuf]) -> bool {
    let target = std::path::absolute(target).unwrap_or_else(|_| target.to_owned());
    let Some(dir) = target.parent().map(resolved) else {
        return true;
    };
    folders
        .iter()
        .any(|folder| dir.starts_with(resolved(folder)))
        || dir
            .ancestors()
            .any(|folder| folder.join(COLLECTION_FILE).is_file())
}

/// Writes one file without the values of secrets. Postman keeps environments in files of
/// their own, which are written next to it.
pub fn write(
    mut converted: Converted,
    name: &str,
    format: Format,
    target: &Path,
) -> io::Result<Exported> {
    converted.bundle = converted.bundle.without_secrets();
    if format == Format::Askpad {
        fs::write(target, converted.bundle.to_json())?;
        return Ok(Exported {
            environments: 0,
            notes: converted.notes,
        });
    }
    let environments = postman_environments(&converted.bundle);
    let (text, notes) = postman_collection(converted, name);
    fs::write(target, text)?;
    for (name, text) in &environments {
        write_beside(target, name, text)?;
    }
    Ok(Exported {
        environments: environments.len(),
        notes,
    })
}

/// Writes a file next to another one and never replaces an existing file, since
/// the user was not asked about it.
fn write_beside(target: &Path, name: &str, text: &str) -> io::Result<()> {
    let mut number = 1;
    loop {
        let name = match number {
            1 => name.to_owned(),
            _ => name.replacen('.', &format!("-{number}."), 1),
        };
        match fs::File::create_new(target.with_file_name(name)) {
            Ok(mut file) => return file.write_all(text.as_bytes()),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => number += 1,
            Err(error) => return Err(error),
        }
    }
}

/// The environments of a bundle with a name for each file.
fn postman_environments(bundle: &Bundle) -> Vec<(String, String)> {
    let environments = bundle.environments.iter();
    environments
        .map(|environment| {
            let name = crate::storage::slug(&environment.name);
            (
                format!("{name}.postman_environment.json"),
                postman_environment(environment),
            )
        })
        .collect()
}

fn pretty(json: &Value) -> String {
    let mut text = serde_json::to_string_pretty(json).unwrap_or_default();
    text.push('\n');
    text
}

fn guid(text: &str) -> String {
    map_variables(text, |name| (name == "$uuid").then(|| "{{$guid}}".into()))
}

fn variable(row: &Variable) -> Value {
    let mut json = json!({ "key": row.name, "value": guid(&row.value) });
    if row.secret {
        json["type"] = "secret".into();
    }
    if !row.enabled {
        json["disabled"] = true.into();
    }
    json
}

/// Postman has no headers for folders and collections, so they are copied into the requests.
fn items(items: &[Item], headers: &[KeyValue], notes: &mut Notes) -> Value {
    items
        .iter()
        .filter_map(|item| match item {
            Item::Folder {
                name,
                headers: own,
                auth,
                items: inner,
            } => {
                let mut own: Vec<_> = active_rows(own).cloned().collect();
                add_headers(&mut own, headers);
                let mut json = json!({ "name": name, "item": self::items(inner, &own, notes) });
                if let Some(auth) = self::auth(auth) {
                    json["auth"] = auth;
                }
                Some(json)
            }
            Item::Request(request) if request.is_websocket() => {
                notes.add("WebSocket requests", &request.name);
                None
            }
            Item::Request(request) => Some(self::request(request, headers, notes)),
        })
        .collect()
}

fn request(original: &Request, shared: &[KeyValue], notes: &mut Notes) -> Value {
    let mut request = original.clone();
    fill_own_variables(&mut request);
    map_request(&mut request, &mut |text| {
        map_variables(text, |name| {
            if ONLY_ASKPAD.contains(&name) {
                notes.add(
                    format!("The generated value {{{{{name}}}}}"),
                    &original.name,
                );
            }
            None
        });
        guid(text)
    });
    if !request.captures.is_empty() {
        notes.add("Rules that take values from responses", &request.name);
    }
    if request.options.timeout_seconds > 0 {
        notes.add("Timeouts", &request.name);
    }

    let own = |name: &str| {
        let is_same = |own: &KeyValue| own.enabled && own.name.trim().eq_ignore_ascii_case(name);
        request.headers.iter().any(is_same)
    };
    let shared = shared
        .iter()
        .filter(|header| header.enabled && !own(header.name.trim()));
    let headers: Value = shared.chain(&request.headers).map(row).collect();

    let mut json = json!({
        "method": request.method,
        "header": headers,
        "url": url(&request),
    });
    if let Some(auth) = auth(&request.auth) {
        json["auth"] = auth;
    }
    if let Some(body) = body(&request.body) {
        json["body"] = body;
    }
    if let Body::Text { content_type, .. } | Body::File { content_type, .. } = &request.body
        && !content_type.is_empty()
        && !own("content-type")
        && let Some(headers) = json["header"].as_array_mut()
    {
        headers.push(json!({ "key": "Content-Type", "value": content_type }));
    }

    let mut item = json!({ "name": request.name, "request": json, "response": [] });
    let mut behavior = Map::new();
    if !request.options.follow_redirects {
        behavior.insert("followRedirects".into(), false.into());
    }
    if !request.options.verify_certificates {
        behavior.insert("strictSSL".into(), false.into());
    }
    if !request.options.use_cookies {
        behavior.insert("disableCookies".into(), true.into());
    }
    if !behavior.is_empty() {
        item["protocolProfileBehavior"] = behavior.into();
    }
    item
}

/// Postman has no variables for one request, so their values are written out.
fn fill_own_variables(request: &mut Request) {
    let variables: Vec<_> = std::mem::take(&mut request.variables)
        .into_iter()
        // Without its value, the name of a secret says more than an empty text.
        .filter(|variable| variable.enabled && !(variable.secret && variable.value.is_empty()))
        .collect();
    // Variables can name each other. A few rounds are enough, also for a cycle.
    for _ in 0..5 {
        map_request(request, &mut |text| {
            map_variables(text, |name| {
                let variable = variables.iter().rev().find(|v| v.name.trim() == name)?;
                Some(variable.value.clone())
            })
        });
    }
}

fn row(row: &KeyValue) -> Value {
    let mut json = json!({ "key": row.name, "value": row.value });
    if !row.enabled {
        json["disabled"] = true.into();
    }
    json
}

fn url(request: &Request) -> Value {
    let base = request.url.trim();
    let active = request.params.iter().filter(|param| param.enabled);
    let query = encode_pairs(active.map(|param| (param.name.as_str(), param.value.as_str())));
    let query = query.replace("%7B%7B", "{{").replace("%7D%7D", "}}");
    let raw = match (query.is_empty(), base.contains('?')) {
        (true, _) => base.to_owned(),
        (false, true) => format!("{base}&{query}"),
        (false, false) => format!("{base}?{query}"),
    };
    let mut json = json!({ "raw": raw });
    let mut rest = base.split(['?', '#']).next().unwrap_or_default();
    if let Some((protocol, after)) = rest.split_once("://") {
        json["protocol"] = protocol.into();
        rest = after;
    }
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = match host.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            json["port"] = port.into();
            host
        }
        _ => host,
    };
    json["host"] = if host.contains("{{") {
        json!([host])
    } else {
        host.split('.').collect()
    };
    if !path.is_empty() {
        json["path"] = path.split('/').collect();
    }
    if !request.params.is_empty() {
        json["query"] = request
            .params
            .iter()
            .map(|param| {
                let mut json = row(param);
                // Postman sends these as they are, so they must be encoded here.
                for (key, text) in [("key", &param.name), ("value", &param.value)] {
                    json[key] = encode_reserved(text).into();
                }
                json
            })
            .collect();
    }
    json
}

fn encode_reserved(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '%' | '&' | '#' | '+' => {
                let _ = write!(out, "%{:02X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

fn auth(auth: &Auth) -> Option<Value> {
    let settings = |kind: &str, pairs: &[(&str, &str)]| {
        let list: Value = pairs
            .iter()
            .map(|(key, value)| json!({ "key": key, "value": value, "type": "string" }))
            .collect();
        let mut json = json!({ "type": kind });
        json[kind] = list;
        json
    };
    Some(match auth {
        Auth::Inherit => return None,
        Auth::None => json!({ "type": "noauth" }),
        Auth::Bearer { token } => settings("bearer", &[("token", token)]),
        Auth::Basic { username, password } => {
            settings("basic", &[("username", username), ("password", password)])
        }
        Auth::ApiKey {
            name,
            value,
            placement,
        } => {
            let place = match placement {
                ApiKeyPlacement::Header => "header",
                ApiKeyPlacement::Query => "query",
            };
            settings("apikey", &[("key", name), ("value", value), ("in", place)])
        }
        Auth::OAuth2(own) => {
            let (grant, is_login) = match own.grant {
                Grant::ClientCredentials => ("client_credentials", false),
                Grant::AuthorizationCode => ("authorization_code_with_pkce", true),
            };
            let place = match own.client_auth {
                ClientAuth::Basic => "header",
                ClientAuth::Body => "body",
            };
            let mut pairs = vec![
                ("grant_type", grant),
                ("accessTokenUrl", &*own.token_url),
                ("clientId", &own.client_id),
                ("clientSecret", &own.client_secret),
                ("scope", &own.scope),
                ("client_authentication", place),
                ("addTokenTo", "header"),
            ];
            if is_login {
                pairs.extend([
                    ("authUrl", &*own.authorization_url),
                    ("redirect_uri", &own.redirect_url),
                    ("challengeAlgorithm", "S256"),
                ]);
            }
            let mut json = settings("oauth2", &pairs);
            let mut add = |key: &str, place: &str| {
                let rows = own.extra.iter().map(|row| {
                    json!({
                        "key": row.name,
                        "value": row.value,
                        "enabled": row.enabled,
                        "send_as": place,
                    })
                });
                let rows: Value = rows.collect();
                if let Some(list) = json["oauth2"].as_array_mut() {
                    list.push(json!({ "key": key, "value": rows, "type": "any" }));
                }
            };
            if !own.extra.is_empty() {
                add("tokenRequestParams", "request_body");
                if is_login {
                    add("authRequestParams", "request_url");
                }
            }
            json
        }
    })
}

fn body(body: &Body) -> Option<Value> {
    let raw = |text: &str, language: &str| {
        json!({
            "mode": "raw",
            "raw": text,
            "options": { "raw": { "language": language } },
        })
    };
    Some(match body {
        Body::None | Body::WebSocket { .. } => return None,
        Body::Json { text } => raw(text, "json"),
        Body::Text { text, content_type } => {
            let language = if content_type.contains("xml") {
                "xml"
            } else if content_type.contains("html") {
                "html"
            } else {
                "text"
            };
            raw(text, language)
        }
        Body::GraphQl { query, variables } => json!({
            "mode": "graphql",
            "graphql": { "query": query, "variables": variables },
        }),
        Body::Form { fields } => json!({
            "mode": "urlencoded",
            "urlencoded": fields.iter().map(row).collect::<Value>(),
        }),
        Body::Multipart { parts } => {
            let parts: Value = parts
                .iter()
                .map(|part| {
                    let mut json = match &part.value {
                        PartValue::Text(text) => {
                            json!({ "key": part.name, "value": text, "type": "text" })
                        }
                        PartValue::File(path) => {
                            json!({ "key": part.name, "type": "file", "src": path })
                        }
                    };
                    if !part.content_type.is_empty() {
                        json["contentType"] = part.content_type.clone().into();
                    }
                    if !part.enabled {
                        json["disabled"] = true.into();
                    }
                    json
                })
                .collect();
            json!({ "mode": "formdata", "formdata": parts })
        }
        Body::File { path, .. } => json!({ "mode": "file", "file": { "src": path } }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bundle::Settings,
        import,
        model::{Message, OAuth2, Part},
    };

    fn converted(items: Vec<Item>, settings: Settings) -> Converted {
        Converted {
            bundle: Bundle {
                collection: Some(settings),
                items,
                ..Bundle::default()
            },
            notes: Vec::new(),
        }
    }

    fn request(name: &str, body: Body) -> Item {
        Item::Request(Box::new(Request {
            name: name.into(),
            method: "POST".into(),
            url: "https://api.a.io:81/v1/{{id}}".into(),
            params: vec![
                KeyValue::new("q", "a b&c+%{{x}}"),
                KeyValue {
                    enabled: false,
                    ..KeyValue::new("off", "1")
                },
            ],
            headers: vec![KeyValue::new("X-A", "1")],
            body,
            ..Request::default()
        }))
    }

    #[test]
    fn postman_files_can_be_read_again() {
        let part = |value| Part {
            name: "p".into(),
            value,
            content_type: "text/csv".into(),
            enabled: false,
        };
        let items = vec![
            request("json", Body::Json { text: "{}".into() }),
            Item::Folder {
                name: "F".into(),
                headers: Vec::new(),
                auth: Auth::Inherit,
                items: vec![
                    request("none", Body::None),
                    request(
                        "form",
                        Body::Form {
                            fields: vec![KeyValue::new("a", "b&c")],
                        },
                    ),
                    request(
                        "text",
                        Body::Text {
                            text: "<a/>".into(),
                            content_type: "text/xml".into(),
                        },
                    ),
                    request(
                        "graphql",
                        Body::GraphQl {
                            query: "{a}".into(),
                            variables: "{}".into(),
                        },
                    ),
                    request(
                        "multipart",
                        Body::Multipart {
                            parts: vec![
                                part(PartValue::Text("x".into())),
                                part(PartValue::File("/x".into())),
                            ],
                        },
                    ),
                ],
            },
        ];
        let settings = Settings {
            name: "Api".into(),
            variables: vec![Variable {
                secret: true,
                ..Variable::new("token", "")
            }],
            headers: Vec::new(),
            auth: Auth::Bearer {
                token: "{{token}}".into(),
            },
        };
        let original = converted(items, settings);
        let (text, notes) = postman_collection(original.clone(), "");
        assert_eq!(notes, [""; 0]);
        assert_eq!(import::read(&text).unwrap(), original);
    }

    #[test]
    fn postman_keeps_the_auth_of_folders_but_not_their_headers() {
        let folder = |name: &str, headers, auth, items| Item::Folder {
            name: name.into(),
            headers,
            auth,
            items,
        };
        let off = KeyValue {
            enabled: false,
            ..KeyValue::new("X-All", "off")
        };
        let token = "{{token}}".into();
        let deep = folder(
            "Deep",
            vec![KeyValue::new("x-team", "deep"), off],
            Auth::None,
            vec![request("b", Body::None)],
        );
        let items = vec![folder(
            "F",
            vec![KeyValue::new("X-Team", "f")],
            Auth::Bearer { token },
            vec![deep],
        )];
        let settings = Settings {
            headers: vec![KeyValue::new("X-All", "all")],
            ..Settings::default()
        };
        let (text, _) = postman_collection(converted(items, settings), "");
        let bundle = import::read(&text).unwrap().bundle;
        let Item::Folder { auth, items, .. } = &bundle.items[0] else {
            panic!("no folder");
        };
        assert!(matches!(auth, Auth::Bearer { .. }));
        let Item::Folder { auth, items, .. } = &items[0] else {
            panic!("no folder");
        };
        assert_eq!(*auth, Auth::None);
        let Item::Request(request) = &items[0] else {
            panic!("no request");
        };
        let headers = [("X-All", "all"), ("x-team", "deep"), ("X-A", "1")];
        assert_eq!(request.headers, headers.map(|(n, v)| KeyValue::new(n, v)));
    }

    #[test]
    fn what_postman_does_not_know_is_filled_in_or_reported() {
        let mut item = request("a", Body::None);
        if let Item::Request(request) = &mut item {
            request.variables = vec![Variable::new("id", "{{x}}7"), Variable::new("x", "{{x}}")];
            request.headers = vec![KeyValue::new("x-team", "own {{$date}}{{$randomInt}}")];
            request.auth = Auth::None;
            request.options.timeout_seconds = 5;
            request.options.use_cookies = false;
        }
        let socket = Body::WebSocket {
            messages: vec![Message::default()],
        };
        let settings = Settings {
            headers: vec![
                KeyValue::new("X-Team", "all"),
                KeyValue::new("X-B", "{{$uuid}}"),
            ],
            ..Settings::default()
        };
        let items = vec![item, request("socket", socket), request("b", Body::None)];
        let (text, notes) = postman_collection(converted(items, settings), "Part");
        assert_eq!(
            notes,
            [
                "The generated value {{$date}}: a",
                "Timeouts: a",
                "WebSocket requests: socket"
            ]
        );
        let json: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["info"]["name"], "Part");
        let first = &json["item"][0]["request"];
        assert!(
            first["url"]["raw"]
                .as_str()
                .unwrap()
                .starts_with("https://api.a.io:81/v1/{{x}}7?")
        );
        assert_eq!(first["header"].as_array().unwrap().len(), 2);
        assert_eq!(first["auth"]["type"], "noauth");
        assert_eq!(
            json["item"][0]["protocolProfileBehavior"]["disableCookies"],
            true
        );
        assert_eq!(json["item"][1]["name"], "b");
        assert_eq!(
            json["item"][1]["request"]["header"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn oauth2_is_written_for_postman() {
        for grant in [Grant::ClientCredentials, Grant::AuthorizationCode] {
            let is_login = grant == Grant::AuthorizationCode;
            let mut settings = OAuth2 {
                grant,
                token_url: "https://a.io/token".into(),
                client_id: "me".into(),
                client_secret: "{{secret}}".into(),
                scope: "read".into(),
                client_auth: ClientAuth::Body,
                extra: vec![KeyValue::new("audience", "x")],
                ..OAuth2::default()
            };
            if is_login {
                settings.authorization_url = "https://a.io/authorize".into();
                settings.redirect_url = "http://127.0.0.1:7000/cb".into();
            }
            let auth = Auth::OAuth2(Box::new(settings));
            let bundle = converted(
                Vec::new(),
                Settings {
                    auth: auth.clone(),
                    ..Settings::default()
                },
            );
            let (text, notes) = postman_collection(bundle, "Api");
            assert_eq!(notes, [""; 0]);
            let read = import::read(&text).unwrap();
            assert_eq!(read.bundle.collection.unwrap().auth, auth);
            assert_eq!(read.notes, [""; 0]);
        }
    }

    #[test]
    fn environments_are_written() {
        let mut dev = Environment::new("Dev / EU");
        dev.variables = vec![Variable::new("host", "a.io")];
        let bundle = Bundle {
            environments: vec![dev.clone()],
            ..Bundle::default()
        };
        let files = postman_environments(&bundle);
        assert_eq!(files[0].0, "dev-eu.postman_environment.json");
        assert_eq!(
            import::read(&files[0].1).unwrap().bundle.environments,
            [dev]
        );
    }

    #[test]
    fn environment_files_never_replace_others() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("api.json");
        for value in ["one", "two"] {
            let mut dev = Environment::new("Dev");
            dev.variables = vec![Variable::new("x", value)];
            let mut converted = converted(vec![request("a", Body::None)], Settings::default());
            converted.bundle.environments = vec![dev];
            let exported = write(converted, "Api", Format::Postman, &target).unwrap();
            assert_eq!(exported.environments, 1);
        }
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        assert!(read("dev.postman_environment.json").contains("one"));
        assert!(read("dev-2.postman_environment.json").contains("two"));
        assert_eq!(
            import::read_plain(&target).unwrap().bundle.count_requests(),
            1
        );

        let bundle = converted(Vec::new(), Settings::default());
        write(bundle.clone(), "", Format::Askpad, &target).unwrap();
        assert_eq!(import::read_plain(&target).unwrap(), bundle);
    }

    fn with_secrets() -> Converted {
        let secret = Variable {
            secret: true,
            ..Variable::new("key", "hush-variable")
        };
        let mut dev = Environment::new("Dev");
        dev.variables = vec![secret.clone()];
        let Item::Request(mut typed) = request("a", Body::None) else {
            panic!("no request");
        };
        typed.variables = vec![secret.clone()];
        typed.auth = Auth::Bearer {
            token: "hush-typed".into(),
        };
        let settings = Settings {
            variables: vec![secret],
            headers: vec![KeyValue::new("X-Api-Key", "hush-header")],
            ..Settings::default()
        };
        let mut converted = converted(vec![Item::Request(typed)], settings);
        converted.bundle.environments = vec![dev];
        converted
    }

    #[test]
    fn a_readable_file_has_no_secrets_unless_the_user_confirmed_it() {
        for format in [Format::Askpad, Format::Postman] {
            let dir = tempfile::tempdir().unwrap();
            write(with_secrets(), "Api", format, &dir.path().join("api.json")).unwrap();
            for file in fs::read_dir(dir.path()).unwrap() {
                let text = fs::read_to_string(file.unwrap().path()).unwrap();
                assert!(!text.contains("hush"), "{text}");
            }
        }
    }

    #[test]
    fn a_confirmed_readable_file_brings_every_secret_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut bundle = with_secrets().bundle;
        bundle.collection.as_mut().unwrap().name = "Shop".into();
        let (store, state) = bundle.create(dir.path()).unwrap();
        let full = Bundle::collect(&store, &state, Path::new(""), true);

        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("shop.json");
        write_readable(full.clone(), &target, &[dir.path().to_owned()]).unwrap();
        let text = fs::read_to_string(&target).unwrap();
        for secret in ["hush-variable", "hush-typed", "hush-header"] {
            assert!(text.contains(secret), "{secret}");
        }

        let Ok(import::Import::Ready(converted)) = import::read_path(&target) else {
            panic!("not readable");
        };
        let (store, state) = converted.bundle.create(other.path()).unwrap();
        let again = Bundle::collect(&store, &state, Path::new(""), true);
        assert_eq!(again, full);
        let shared = Bundle::collect(&store, &state, Path::new(""), false);
        assert!(!shared.bundle.to_json().contains("hush"));
        for file in [
            "collection.json",
            "requests/a.json",
            "environments/dev.json",
        ] {
            let text = fs::read_to_string(store.root().join(file)).unwrap();
            assert!(!text.contains("hush"), "{file}");
        }
    }

    #[test]
    fn a_readable_file_with_secrets_is_never_saved_with_collections() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("collections");
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(folder.join("sub")).unwrap();
        fs::create_dir_all(elsewhere.join("requests")).unwrap();
        fs::write(elsewhere.join(COLLECTION_FILE), "{}").unwrap();
        let folders = [folder.clone()];
        for target in [
            folder.join("a.json"),
            folder.join("sub/a.json"),
            folder.join("sub/../a.json"),
            elsewhere.join("a.json"),
            elsewhere.join("requests/a.json"),
        ] {
            assert!(write_readable(with_secrets(), &target, &folders).is_err());
            assert!(!target.exists(), "{}", target.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let link = dir.path().join("link");
            symlink(&folder, &link).unwrap();
            assert!(write_readable(with_secrets(), &link.join("a.json"), &folders).is_err());

            let target = dir.path().join("a.json");
            symlink(folder.join("a.json"), &target).unwrap();
            write_readable(with_secrets(), &target, &folders).unwrap();
            assert!(!folder.join("a.json").exists());
            let mode = fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn secrets_are_exported_with_a_password() {
        let password = "correct horse battery";
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("api.json");
        let weak = write_encrypted(with_secrets(), "12345678", &target).unwrap_err();
        assert!(matches!(weak, vault::Error::WeakPassword(_)));
        assert!(!target.exists());

        write_encrypted(with_secrets(), password, &target).unwrap();
        let text = fs::read_to_string(&target).unwrap();
        assert!(!text.contains("hush") && !text.contains("https://api.a.io"));
        let Ok(import::Import::Encrypted(file)) = import::read_path(&target) else {
            panic!("not encrypted");
        };
        assert_eq!(file.open("wrong"), Err(vault::Error::WrongPassword));
        assert_eq!(file.open(password).unwrap(), with_secrets().bundle);
        // Older versions must not take it for an empty collection.
        assert!(
            import::read_plain(&target)
                .unwrap_err()
                .contains("encrypted")
        );
    }
}
