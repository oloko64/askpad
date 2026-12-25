//! Reads collections of Bruno in the `OpenCollection` format: a folder of YAML
//! files, or one file that contains everything.

use std::{ffi::OsStr, fs, path::Path};

use serde_json::{Value, json};

use super::common::{
    Notes, Parent, as_text, convert_generated, decoded, drop_content_type, finish_oauth2, is_set,
    list, map_request, map_settings, path_params, text,
};
use crate::{
    bundle::{Bundle, Converted, Item, Settings, or_untitled},
    model::{
        ApiKeyPlacement, Auth, Body, Capture, CaptureSource, ClientAuth, Environment, Grant,
        KeyValue, Message, OAuth2, Part, PartValue, Request, Variable,
    },
    url::split_query,
};

pub const ROOT_FILE: &str = "opencollection.yml";
/// The file of the format that Bruno used before.
pub const OLD_ROOT_FILE: &str = "bruno.json";

const MAX_DEPTH: usize = 50;

pub fn is_collection(json: &Value) -> bool {
    json.get("opencollection").is_some()
}

/// Reads all files of a folder into the shape that a single file has.
pub fn read_folder(root: &Path) -> Result<Converted, String> {
    let mut json = read_file(&root.join(ROOT_FILE))?;
    let mut notes = Notes::default();
    let mut environments = list(&json["config"]["environments"]).to_vec();
    for path in entries(&root.join("environments")) {
        if is_yaml(&path) {
            match read_file(&path) {
                Ok(environment) => environments.push(environment),
                Err(error) => notes.add(error, &place(root, &path)),
            }
        }
    }
    json["config"] = json!({ "environments": environments });
    let mut items = list(&json["items"]).to_vec();
    items.extend(read_items(root, root, 0, &mut notes));
    json["items"] = items.into();
    Ok(convert(&json, Some(root), notes))
}

pub fn read(json: &Value) -> Converted {
    convert(json, None, Notes::default())
}

fn place(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn is_yaml(path: &Path) -> bool {
    let extension = path.extension().and_then(OsStr::to_str);
    matches!(extension, Some("yml" | "yaml"))
}

/// The files and folders of a folder, sorted by name. Links are left out, since
/// they can lead outside of the collection or in circles.
fn entries(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_symlink()))
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

fn read_file(path: &Path) -> Result<Value, String> {
    super::yaml(&super::read_text(path)?)
}

fn read_items(root: &Path, dir: &Path, depth: usize, notes: &mut Notes) -> Vec<Value> {
    let mut items = Vec::new();
    if depth > MAX_DEPTH {
        return items;
    }
    for path in entries(dir) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if path.is_dir() {
            if depth == 0 && name == "environments" || name == "node_modules" {
                continue;
            }
            let children = read_items(root, &path, depth + 1, notes);
            let settings = path.join("folder.yml");
            if children.is_empty() && !settings.is_file() {
                continue;
            }
            let mut folder = json!({});
            if settings.is_file() {
                match read_file(&settings) {
                    Ok(json) if json.is_object() => folder = json,
                    Ok(_) => {}
                    Err(error) => notes.add(error, &place(root, &settings)),
                }
            }
            if !folder["info"].is_object() {
                folder["info"] = json!({});
            }
            if text(&folder["info"], "name").is_empty() {
                folder["info"]["name"] = name.as_ref().into();
            }
            folder["info"]["type"] = "folder".into();
            folder["items"] = children.into();
            items.push(folder);
        } else if is_yaml(&path) && name != "folder.yml" && !(depth == 0 && name == ROOT_FILE) {
            match read_file(&path) {
                Ok(json) if json["info"].is_object() => items.push(json),
                // Other tools keep YAML files in the same place.
                Ok(_) => {}
                Err(error) => notes.add(error, &place(root, &path)),
            }
        }
    }
    items
}

fn convert(json: &Value, root: Option<&Path>, mut notes: Notes) -> Converted {
    let name = text(&json["info"], "name");
    let name = or_untitled(&name).to_owned();
    note_extras(json, &name, &mut notes);
    note_extras(&json["request"], &name, &mut notes);
    let defaults = &json["request"];
    let mut settings = Settings {
        variables: variables(&defaults["variables"]),
        headers: rows(&defaults["headers"]),
        auth: auth(&defaults["auth"], &name, &mut notes),
        name,
    };
    let place = settings.name.clone();
    let mut change = |text: &mut String| *text = convert_text(text, &place, &mut notes);
    for variable in &mut settings.variables {
        change(&mut variable.value);
    }
    map_settings(&mut settings.headers, &mut settings.auth, &mut change);

    let mut importer = Importer { root, notes };
    let bundle = Bundle {
        environments: importer.environments(&json["config"]["environments"]),
        items: importer.items(&json["items"], "", &Parent::default(), 0),
        collection: Some(settings),
        ..Bundle::default()
    };
    Converted {
        bundle,
        notes: importer.notes.into_lines(),
    }
}

struct Importer<'a> {
    /// File paths of requests are relative to it.
    root: Option<&'a Path>,
    notes: Notes,
}

impl Importer<'_> {
    fn environments(&mut self, json: &Value) -> Vec<Environment> {
        let all = list(json);
        all.iter()
            .map(|json| {
                let name = text(json, "name");
                let name = or_untitled(&name);
                if json["externalSecrets"].is_object() {
                    self.notes.add("Secrets from another program", name);
                }
                let mut merged = own_variables(json);
                let mut current = json;
                // An environment can extend another one. The limit ends circles.
                for _ in 0..10 {
                    let base = text(current, "extends");
                    let Some(next) = all.iter().find(|other| text(other, "name") == base) else {
                        break;
                    };
                    for variable in own_variables(next) {
                        if !merged.iter().any(|own| own.name == variable.name) {
                            merged.push(variable);
                        }
                    }
                    current = next;
                }
                for variable in &mut merged {
                    variable.value = convert_text(&variable.value, name, &mut self.notes);
                }
                Environment {
                    variables: merged,
                    ..Environment::new(name)
                }
            })
            .collect()
    }

    fn items(&mut self, json: &Value, path: &str, parent: &Parent, depth: usize) -> Vec<Item> {
        if depth > MAX_DEPTH {
            return Vec::new();
        }
        let mut nodes: Vec<_> = list(json).iter().collect();
        nodes.sort_by(|a, b| {
            sort_key(a)
                .partial_cmp(&sort_key(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut items = Vec::new();
        for node in nodes {
            let name = text(&node["info"], "name");
            let name = or_untitled(&name).to_owned();
            let place = format!("{path}{name}");
            if is_folder(node) {
                note_extras(node, &place, &mut self.notes);
                let defaults = &node["request"];
                note_extras(defaults, &place, &mut self.notes);
                // Settings without auth mean that there is none.
                let mut auth = match defaults {
                    Value::Object(_) => auth(&defaults["auth"], &place, &mut self.notes),
                    _ => Auth::Inherit,
                };
                let mut headers = rows(&defaults["headers"]);
                map_settings(&mut headers, &mut auth, &mut |text| {
                    *text = convert_text(text, &place, &mut self.notes);
                });
                let parent = parent.child(
                    Some(auth.clone()).filter(|auth| !auth.is_inherited()),
                    &headers,
                    variables(&defaults["variables"]),
                );
                let inside = self.items(&node["items"], &format!("{place}/"), &parent, depth + 1);
                items.push(Item::Folder {
                    name,
                    headers,
                    auth,
                    items: inside,
                });
                continue;
            }
            let Some(mut request) = self.request(node, name, &place) else {
                continue;
            };
            map_request(&mut request, &mut |text| {
                convert_text(text, &place, &mut self.notes)
            });
            parent.add_variables(&mut request);
            items.push(Item::Request(Box::new(request)));
        }
        items
    }

    /// `None` for items that askpad does not have.
    fn request(&mut self, item: &Value, name: String, place: &str) -> Option<Request> {
        let kind = match text(&item["info"], "type").as_str() {
            kind @ ("http" | "graphql" | "websocket") => kind.to_owned(),
            "grpc" => {
                self.notes.add("gRPC requests", place);
                return None;
            }
            "" => {
                let kinds = ["http", "graphql", "websocket"];
                (*kinds.iter().find(|kind| item[**kind].is_object())?).to_owned()
            }
            other => {
                self.notes.add(format!("Items of the type {other}"), place);
                return None;
            }
        };
        note_extras(item, place, &mut self.notes);
        let json = &item[kind.as_str()];
        let (url, params) = split_query(&text(json, "url"));
        let mut request = Request {
            name,
            url,
            headers: rows(&json["headers"]),
            auth: auth(&json["auth"], place, &mut self.notes),
            variables: variables(&item["runtime"]["variables"]),
            captures: self.captures(&item["runtime"]["actions"], place),
            ..Request::default()
        };
        let method = text(json, "method");
        let default = if kind == "graphql" { "POST" } else { "GET" };
        let method = if method.is_empty() { default } else { &method };
        method.clone_into(&mut request.method);

        let all_params = list(&json["params"]);
        let is_path = |param: &&Value| param["type"] == "path";
        // The URL repeats the query, but only the list has the disabled ones.
        request.params = all_params
            .iter()
            .filter(|param| !is_path(param))
            .map(|param| decoded(&row(param)))
            .collect();
        if request.params.is_empty() {
            request.params = params;
        }
        let values: Vec<_> = all_params
            .iter()
            .filter(is_path)
            .map(|param| (text(param, "name"), text(param, "value")))
            .collect();
        path_params(&mut request, &values);

        request.body = match kind.as_str() {
            "graphql" => {
                let body = selected(&json["body"], "body");
                Body::GraphQl {
                    query: text(body, "query"),
                    variables: text(body, "variables"),
                }
            }
            "websocket" => Body::WebSocket {
                messages: self.messages(&json["message"], place),
            },
            _ => self.body(selected(&json["body"], "body"), place),
        };
        drop_content_type(&mut request);

        // Some versions keep the settings one level deeper.
        let settings = &item["settings"];
        let setting = |key: &str| match &settings[key] {
            Value::Null => settings["http"][key].clone(),
            value => value.clone(),
        };
        request.options.follow_redirects = setting("followRedirects").as_bool().unwrap_or(true);
        let timeout = setting("timeout").as_u64().unwrap_or(0);
        request.options.timeout_seconds = timeout.div_ceil(1000);
        Some(request)
    }

    fn captures(&mut self, json: &Value, place: &str) -> Vec<Capture> {
        let mut captures = Vec::new();
        for action in list(json) {
            let expression = text(&action["selector"], "expression");
            let source = capture_source(&expression);
            let is_known = action["type"] == "set-variable" && action["phase"] == "after-response";
            if let Some(source) = source.filter(|_| is_known) {
                captures.push(Capture {
                    variable: text(&action["variable"], "name"),
                    source,
                    enabled: !is_set(action, "disabled"),
                });
            } else {
                let what = "Rules that take values from responses";
                self.notes.add(format!("{what} ({expression})"), place);
            }
        }
        captures
    }

    fn body(&mut self, json: &Value, place: &str) -> Body {
        let data = &json["data"];
        let with_type = |content_type: &str| match as_text(data) {
            text if text.is_empty() => Body::None,
            text => Body::Text {
                text,
                content_type: content_type.into(),
            },
        };
        match json["type"].as_str() {
            None | Some("none") => Body::None,
            Some("json") => match as_text(data) {
                text if text.is_empty() => Body::None,
                text => Body::Json { text },
            },
            Some("text") => with_type("text/plain"),
            Some("xml") => with_type("application/xml"),
            Some("sparql") => with_type("application/sparql-query"),
            Some("form-urlencoded") => Body::Form { fields: rows(data) },
            Some("multipart-form") => Body::Multipart {
                parts: list(data)
                    .iter()
                    .flat_map(|part| self.parts(part))
                    .collect(),
            },
            Some("file") => {
                let files = list(data);
                let file = files.iter().find(|file| is_set(file, "selected"));
                let Some(file) = file.or(files.first()) else {
                    return Body::None;
                };
                Body::File {
                    path: self.file_path(&text(file, "filePath")),
                    content_type: text(file, "contentType"),
                }
            }
            Some(other) => {
                self.notes.add(format!("Body of the type {other}"), place);
                Body::None
            }
        }
    }

    /// One field can name several files.
    fn parts(&self, json: &Value) -> Vec<Part> {
        let part = |value| Part {
            name: text(json, "name"),
            value,
            content_type: text(json, "contentType"),
            enabled: !is_set(json, "disabled"),
        };
        if json["type"] != "file" {
            return vec![part(PartValue::Text(text(json, "value")))];
        }
        let paths = match &json["value"] {
            Value::Array(paths) if !paths.is_empty() => paths.iter().map(as_text).collect(),
            Value::Array(_) => vec![String::new()],
            path => vec![as_text(path)],
        };
        paths
            .iter()
            .map(|path| part(PartValue::File(self.file_path(path))))
            .collect()
    }

    fn file_path(&self, path: &str) -> String {
        match self.root {
            Some(root) if !path.is_empty() && !path.starts_with("{{") => {
                root.join(path).display().to_string()
            }
            _ => path.to_owned(),
        }
    }

    fn messages(&mut self, json: &Value, place: &str) -> Vec<Message> {
        let mut messages = Vec::new();
        let single = [json!({ "message": json })];
        let variants = json.as_array().map_or(&single[..], Vec::as_slice);
        for variant in variants {
            let message = &variant["message"];
            let text = text(message, "data");
            if text.trim().is_empty() {
                continue;
            }
            if message["type"] == "binary" {
                self.notes.add("Binary messages", place);
                continue;
            }
            messages.push(Message {
                name: self::text(variant, "title"),
                text,
                binary: false,
            });
        }
        messages
    }
}

fn is_folder(node: &Value) -> bool {
    node["info"]["type"] == "folder" || node["items"].is_array()
}

/// Bruno shows folders first and then follows the numbers.
fn sort_key(node: &Value) -> (bool, f64) {
    let number = node["info"]["seq"].as_f64().unwrap_or(f64::MAX);
    (!is_folder(node), number)
}

/// A body can have several versions, of which one is selected.
fn selected<'a>(json: &'a Value, key: &str) -> &'a Value {
    let Some(variants) = json.as_array() else {
        return json;
    };
    let selected = variants.iter().find(|variant| is_set(variant, "selected"));
    selected
        .or(variants.first())
        .map_or(&Value::Null, |variant| &variant[key])
}

/// Only plain paths, such as `res.body.items[0].id`, can be taken over.
fn capture_source(expression: &str) -> Option<CaptureSource> {
    let expression = expression.trim();
    if let Some(name) = expression.strip_prefix("res.headers.") {
        let is_plain = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        return (is_plain && !name.is_empty()).then(|| CaptureSource::Header(name.into()));
    }
    let path = expression.strip_prefix("res.body")?;
    let is_plain = path
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '[' | ']'));
    (is_plain && path.starts_with(['.', '['])).then(|| CaptureSource::Body(format!("${path}")))
}

fn note_extras(json: &Value, place: &str, notes: &mut Notes) {
    let has_code = |scripts: &Value| {
        list(scripts)
            .iter()
            .any(|script| !text(script, "code").trim().is_empty())
    };
    let runtime = &json["runtime"];
    let has_assertions = !list(&runtime["assertions"]).is_empty();
    if has_code(&runtime["scripts"]) || has_code(&json["scripts"]) || has_assertions {
        notes.add("Scripts and tests", place);
    }
    let has_text = |value: &Value| {
        let content = value["content"].as_str().or(value.as_str());
        content.is_some_and(|text| !text.trim().is_empty())
    };
    if has_text(&json["docs"]) || has_text(&json["info"]["description"]) {
        notes.add("Descriptions", place);
    }
    if !list(&json["examples"]).is_empty() {
        notes.add("Example responses", place);
    }
}

fn row(json: &Value) -> KeyValue {
    KeyValue {
        enabled: !is_set(json, "disabled"),
        ..KeyValue::new(text(json, "name"), text(json, "value"))
    }
}

fn rows(json: &Value) -> Vec<KeyValue> {
    list(json).iter().map(row).collect()
}

fn own_variables(environment: &Value) -> Vec<Variable> {
    variables(&environment["variables"])
}

fn variables(json: &Value) -> Vec<Variable> {
    list(json)
        .iter()
        .map(|json| {
            let mut value = &json["value"];
            if value.is_array() {
                value = selected(value, "value");
            }
            if value.get("data").is_some() {
                value = &value["data"];
            }
            Variable {
                enabled: !is_set(json, "disabled"),
                secret: is_set(json, "secret"),
                ..Variable::new(text(json, "name"), as_text(value))
            }
        })
        .collect()
}

fn auth(json: &Value, place: &str, notes: &mut Notes) -> Auth {
    if json == "inherit" {
        return Auth::Inherit;
    }
    let value = |key: &str| text(json, key);
    match json["type"].as_str() {
        None | Some("none") => Auth::None,
        Some("inherit") => Auth::Inherit,
        Some("bearer") => Auth::Bearer {
            token: value("token"),
        },
        Some("basic") => Auth::Basic {
            username: value("username"),
            password: value("password"),
        },
        Some("apikey") => Auth::ApiKey {
            name: value("key"),
            value: value("value"),
            placement: if value("placement") == "query" {
                ApiKeyPlacement::Query
            } else {
                ApiKeyPlacement::Header
            },
        },
        Some("oauth2") => oauth2(json, place, notes).map_or(Auth::None, Auth::OAuth2),
        Some(other) => {
            notes.add(format!("Auth of the type {other}"), place);
            Auth::None
        }
    }
}

/// `None` for a way to get a token that askpad does not have.
fn oauth2(json: &Value, place: &str, notes: &mut Notes) -> Option<Box<OAuth2>> {
    let grant = match &*text(json, "flow") {
        "client_credentials" => Grant::ClientCredentials,
        "authorization_code" => Grant::AuthorizationCode,
        other => {
            notes.add(format!("OAuth 2 with the grant {other}"), place);
            return None;
        }
    };
    let mut extra: Vec<KeyValue> = Vec::new();
    for step in ["authorizationRequest", "accessTokenRequest"] {
        let rows = json["additionalParameters"][step].as_array();
        for row in rows.into_iter().flatten() {
            let name = text(row, "name");
            if row["placement"] == "header" {
                notes.add("Headers for the token server of OAuth 2", place);
            } else if !name.is_empty() && !extra.iter().any(|other| other.name == name) {
                extra.push(KeyValue::new(name, text(row, "value")));
            }
        }
    }
    if !json["tokenConfig"]["placement"]["query"].is_null() {
        notes.add(
            "The OAuth 2 token in the address (it is sent in a header)",
            place,
        );
    }
    let client = &json["credentials"];
    let mut settings = OAuth2 {
        grant,
        token_url: text(json, "accessTokenUrl"),
        authorization_url: text(json, "authorizationUrl"),
        client_id: text(client, "clientId"),
        client_secret: text(client, "clientSecret"),
        scope: text(json, "scope"),
        client_auth: if client["placement"] == "basic_auth_header" {
            ClientAuth::Basic
        } else {
            ClientAuth::Body
        },
        redirect_url: text(json, "callbackUrl"),
        extra,
    };
    finish_oauth2(&mut settings, place, notes);
    Some(Box::new(settings))
}

fn convert_text(text: &str, place: &str, notes: &mut Notes) -> String {
    super::common::map_variables(text, |name| {
        if name.starts_with("process.env.") {
            notes.add("Values from the .env file", place);
        } else if name.starts_with('?') {
            notes.add("Variables that ask for a value", place);
        }
        None
    });
    convert_generated(text, place, notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import;

    fn write(root: &Path, files: &[(&str, &str)]) {
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    const ROOT: &str = r#"
opencollection: "1.0.0"
info: { name: Shop }
request:
  headers: [{ name: X-Team, value: a }]
  auth: { type: bearer, token: "{{token}}" }
  variables: [{ name: base, value: "https://a.io" }]
"#;

    const CREATE: &str = r#"
info: { name: Create, type: http, seq: 2 }
http:
  method: PUT
  url: "{{base}}/orders/:id?q=1"
  params:
    - { name: q, value: "1", type: query }
    - { name: off, value: "", type: query, disabled: true }
    - { name: id, value: "7", type: path }
  headers: [{ name: Content-Type, value: application/json }]
  body:
    type: json
    data: |-
      {"id": "{{$guid}}", "x": "{{process.env.X}}"}
  auth: inherit
runtime:
  variables: [{ name: n, value: { type: number, data: "5" } }]
  scripts: [{ type: tests, code: "test()" }]
  actions:
    - { type: set-variable, phase: after-response, selector: { expression: "res.body.data[0].id", method: jsonq }, variable: { name: orderId, scope: runtime } }
    - { type: set-variable, phase: after-response, selector: { expression: "res.body.map(x)", method: jsonq }, variable: { name: other, scope: runtime } }
settings: { timeout: 1500, followRedirects: false }
"#;

    fn request_at(items: &[Item], index: usize) -> &Request {
        match &items[index] {
            Item::Request(request) => request,
            Item::Folder { .. } => panic!("not a request"),
        }
    }

    #[test]
    fn reads_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            &[
                (ROOT_FILE, ROOT),
                (".github/workflows/ci.yml", "info: { name: no, type: http }"),
                ("docker-compose.yml", "services: {}"),
                ("Broken.yml", "a: b: c"),
                (
                    "environments/dev.yml",
                    "name: Dev\nvariables: [{ name: base, value: b.io }, { name: token, secret: true }]",
                ),
                (
                    "environments/eu.yml",
                    "name: EU\nextends: Dev\nvariables: [{ name: base, value: eu.io }]",
                ),
                (
                    "Ping.yml",
                    "info: { name: Ping, type: http, seq: 1 }\nhttp: { url: a.io }",
                ),
                (
                    "orders/folder.yml",
                    "info: { name: Orders, type: folder }\nrequest: { auth: inherit, headers: [{ name: X-F, value: f }] }",
                ),
                ("orders/create.yml", CREATE),
                (
                    "orders/first.yml",
                    "info: { name: Upload, type: http, seq: 1 }\nhttp: { method: POST, url: a.io, body: { type: file, data: [{ filePath: x.bin }, { filePath: files/y.bin, selected: true }] } }",
                ),
                (
                    "open/folder.yml",
                    "info: { name: Open }\nrequest: { headers: [] }",
                ),
                (
                    "open/live.yml",
                    "info: { name: Live, type: websocket }\nwebsocket: { url: \"ws://a.io\", message: [{ title: Hi, message: { type: json, data: \"{}\" } }], auth: inherit }",
                ),
                ("open/rpc.yml", "info: { name: Rpc, type: grpc }"),
                (
                    "open/graph.yml",
                    "info: { name: Graph, type: graphql }\ngraphql: { url: a.io, body: { query: \"{a}\", variables: \"{}\" } }",
                ),
            ],
        );
        let Converted { bundle, notes } = import::read_plain(dir.path()).unwrap();
        assert_eq!(
            import::read_plain(&dir.path().join(ROOT_FILE))
                .unwrap()
                .bundle,
            bundle
        );
        let settings = bundle.collection.as_ref().unwrap();
        assert_eq!(settings.name, "Shop");
        assert_eq!(
            settings.auth,
            Auth::Bearer {
                token: "{{token}}".into()
            }
        );

        let [
            Item::Folder {
                items: open,
                auth: open_auth,
                ..
            },
            Item::Folder {
                name,
                headers,
                auth,
                items: orders,
            },
            Item::Request(ping),
        ] = &bundle.items[..]
        else {
            panic!("{:#?}", bundle.items);
        };
        assert_eq!((name.as_str(), ping.name.as_str()), ("Orders", "Ping"));
        assert_eq!(ping.auth, Auth::None);

        let create = request_at(orders, 1);
        assert_eq!(
            (create.method.as_str(), create.url.as_str()),
            ("PUT", "{{base}}/orders/{{id}}")
        );
        assert_eq!(create.params.len(), 2);
        assert_eq!(create.auth, Auth::Inherit);
        assert_eq!(create.headers, []);
        assert_eq!(*headers, [KeyValue::new("X-F", "f")]);
        assert_eq!(*auth, Auth::Inherit);
        assert_eq!(
            create.variables,
            [Variable::new("n", "5"), Variable::new("id", "7")]
        );
        assert!(matches!(&create.body, Body::Json { text } if text.contains("{{$uuid}}")));
        assert_eq!(create.captures.len(), 1);
        assert_eq!(
            create.captures[0].source,
            CaptureSource::Body("$.data[0].id".into())
        );
        assert_eq!(create.options.timeout_seconds, 2);
        assert!(!create.options.follow_redirects);
        let Body::File { path, .. } = &request_at(orders, 0).body else {
            panic!("no file");
        };
        assert_eq!(Path::new(path), dir.path().join("files/y.bin"));

        // The order in the folder is by name, since these have no number.
        let graph = request_at(open, 0);
        assert_eq!(graph.method, "POST");
        assert!(matches!(&graph.body, Body::GraphQl { query, .. } if query == "{a}"));
        let live = request_at(open, 1);
        assert!(live.is_websocket());
        // The folder has settings without auth, which turns it off.
        assert_eq!((&live.auth, open_auth), (&Auth::Inherit, &Auth::None));

        let names: Vec<_> = bundle
            .environments
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, ["Dev", "EU"]);
        let eu = &bundle.environments[1].variables;
        assert_eq!(eu[0].value, "eu.io");
        assert!(eu[1].secret && eu[1].name == "token");

        let notes = notes.join("\n");
        for expected in [
            "Broken.yml",
            "gRPC requests: Open/Rpc",
            "Scripts and tests: Orders/Create",
            "Values from the .env file: Orders/Create",
            "Rules that take values from responses (res.body.map(x)): Orders/Create",
        ] {
            assert!(notes.contains(expected), "{expected}\n---\n{notes}");
        }
        assert_eq!(notes.lines().count(), 5, "{notes}");
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            &[
                ("c/opencollection.yml", ROOT),
                ("secret.yml", "info: { name: S, type: http }"),
            ],
        );
        let root = dir.path().join("c");
        std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret.yml"), root.join("s.yml")).unwrap();
        assert_eq!(import::read_plain(&root).unwrap().bundle.items, []);
    }

    #[test]
    fn oauth2_settings_are_kept() {
        let text = format!(
            "{ROOT}{}",
            r#"items:
  - info: { name: R, type: http }
    http:
      url: a.io
      auth:
        type: oauth2
        flow: client_credentials
        accessTokenUrl: "{{base}}/token"
        credentials: { clientId: me, clientSecret: "{{s}}", placement: basic_auth_header }
        scope: read
        additionalParameters:
          accessTokenRequest: [{ name: audience, value: x, placement: body }]
  - info: { name: P, type: http }
    http: { url: a.io, auth: { type: oauth2, flow: implicit } }
"#
        );
        let Converted { bundle, notes } = import::read(&text).unwrap();
        let expected = OAuth2 {
            token_url: "{{base}}/token".into(),
            client_id: "me".into(),
            client_secret: "{{s}}".into(),
            scope: "read".into(),
            extra: vec![KeyValue::new("audience", "x")],
            ..OAuth2::default()
        };
        let auth = &request_at(&bundle.items, 0).auth;
        assert_eq!(*auth, Auth::OAuth2(Box::new(expected)));
        assert_eq!(request_at(&bundle.items, 1).auth, Auth::None);
        assert_eq!(notes, ["OAuth 2 with the grant implicit: P"]);
    }

    #[test]
    fn reads_a_single_file() {
        let text = format!(
            "{ROOT}items:\n  - info: {{ name: F, type: folder }}\n    items:\n      - info: {{ name: R, type: http }}\n        http: {{ url: a.io, auth: {{ type: digest }} }}\n"
        );
        let Converted { bundle, notes } = import::read(&text).unwrap();
        assert_eq!(bundle.count_requests(), 1);
        assert_eq!(notes, ["Auth of the type digest: F/R"]);
    }

    #[test]
    fn other_folders_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let error = import::read_plain(dir.path()).unwrap_err();
        assert!(error.contains("no collection"), "{error}");
        write(dir.path(), &[(OLD_ROOT_FILE, "{}")]);
        let error = import::read_plain(dir.path()).unwrap_err();
        assert!(error.contains("older format of Bruno"), "{error}");
    }
}
