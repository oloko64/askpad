//! Reads exports of Insomnia: v5 (YAML) and v4 (JSON).

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::common::{
    Notes, Parent, as_text, content_type, drop_content_type, finish_oauth2, is_set, list, map_auth,
    map_request, map_settings, path_params, percent_decoded, text, text_body,
};
use crate::{
    bundle::{Bundle, Converted, Item, Settings, or_untitled},
    model::{
        ApiKeyPlacement, Auth, Body, ClientAuth, Environment, Grant, KeyValue, Message, OAuth2,
        Part, PartValue, Request, Variable,
    },
    url::split_query,
};

pub fn is_v5(json: &Value) -> bool {
    json["type"]
        .as_str()
        .is_some_and(|kind| kind.contains("insomnia") && kind.contains('/'))
}

pub fn is_v4(json: &Value) -> bool {
    json["_type"] == "export" && json["resources"].is_array()
}

pub fn read_v5(json: &Value) -> Result<Converted, String> {
    let kind = text(json, "type");
    let mut notes = Notes::default();
    let bundle = match kind.split('.').next() {
        Some("collection" | "spec") => collection(json, &mut notes),
        Some("environment") => Bundle {
            environments: standalone_environments(&json["environments"], &mut notes),
            ..Bundle::default()
        },
        _ => {
            return Err(format!(
                "askpad cannot import Insomnia files of the type {kind}"
            ));
        }
    };
    Ok(Converted {
        bundle,
        notes: notes.into_lines(),
    })
}

fn collection(json: &Value, notes: &mut Notes) -> Bundle {
    let name = text(json, "name");
    let name = or_untitled(&name).to_owned();
    note_extras(json, &name, notes);
    if !list(&json["testSuites"]).is_empty() {
        notes.add("Unit tests", &name);
    }
    let spec = &json["spec"];
    let has_spec = !text(spec, "file").is_empty()
        || match &spec["contents"] {
            Value::Object(contents) => !contents.is_empty(),
            contents => !as_text(contents).trim().is_empty(),
        };
    if has_spec {
        notes.add("API specification", &name);
    }
    let base = &json["environments"];
    let mut auth = auth(&json["authentication"], &name, notes).unwrap_or_default();
    map_auth(&mut auth, &mut |text| {
        *text = convert_text(text, &name, notes);
    });
    let settings = Settings {
        variables: variables(base, &name, notes),
        headers: rows(&json["headers"])
            .iter()
            .map(|header| convert_row(header, &name, notes))
            .collect(),
        auth,
        name,
    };
    Bundle {
        environments: list(&base["subEnvironments"])
            .iter()
            .map(|json| environment(json, notes))
            .collect(),
        items: items(&json["collection"], "", &Parent::default(), notes),
        collection: Some(settings),
        ..Bundle::default()
    }
}

fn environment(json: &Value, notes: &mut Notes) -> Environment {
    let name = text(json, "name");
    let name = or_untitled(&name);
    Environment {
        variables: variables(json, name, notes),
        ..Environment::new(name)
    }
}

/// Without a collection, every environment must also have the base values.
fn standalone_environments(base: &Value, notes: &mut Notes) -> Vec<Environment> {
    let shared = environment(base, notes);
    let mut environments: Vec<_> = list(&base["subEnvironments"])
        .iter()
        .map(|json| environment(json, notes))
        .collect();
    for environment in &mut environments {
        let is_missing = |variable: &&Variable| {
            !environment
                .variables
                .iter()
                .any(|v| v.name == variable.name)
        };
        let missing: Vec<_> = shared
            .variables
            .iter()
            .filter(is_missing)
            .cloned()
            .collect();
        environment.variables.splice(0..0, missing);
    }
    if environments.is_empty() {
        environments.push(shared);
    }
    environments
}

fn variables(json: &Value, place: &str, notes: &mut Notes) -> Vec<Variable> {
    let secrets: Vec<_> = list(&json["confidentialKeys"])
        .iter()
        .map(as_text)
        .collect();
    let mut variables = Vec::new();
    flatten("", &json["data"], &mut variables);
    for variable in &mut variables {
        variable.value = convert_text(&variable.value, place, notes);
        variable.secret = secrets.contains(&variable.name);
    }
    variables
}

/// Turns `{"a": {"b": 1}}` into the variable `a.b`, which is how it is used.
fn flatten(prefix: &str, value: &Value, variables: &mut Vec<Variable>) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let name = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten(&name, value, variables);
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                flatten(&format!("{prefix}.{index}"), value, variables);
            }
        }
        Value::Null if prefix.is_empty() => {}
        value => variables.push(Variable::new(prefix, as_text(value))),
    }
}

fn items(json: &Value, path: &str, parent: &Parent, notes: &mut Notes) -> Vec<Item> {
    let mut children: Vec<_> = list(json).iter().collect();
    let sort_key = |node: &Value| node["meta"]["sortKey"].as_f64();
    if children.iter().all(|node| sort_key(node).is_some()) {
        children.sort_by(|a, b| {
            let (a, b) = (sort_key(a).unwrap_or(0.0), sort_key(b).unwrap_or(0.0));
            a.total_cmp(&b)
        });
    }
    let mut items = Vec::new();
    for node in children {
        let name = text(node, "name");
        let name = or_untitled(&name).to_owned();
        let place = format!("{path}{name}");
        let is_folder = ["method", "url", "reflectionApi"]
            .iter()
            .all(|key| node.get(key).is_none());
        if is_folder {
            note_extras(node, &place, notes);
            let mut auth = auth(&node["authentication"], &place, notes).unwrap_or_default();
            let mut headers = rows(&node["headers"]);
            map_settings(&mut headers, &mut auth, &mut |text| {
                *text = convert_text(text, &place, notes);
            });
            let parent = parent.child(
                Some(auth.clone()).filter(|auth| !auth.is_inherited()),
                &headers,
                variables(&json!({ "data": node["environment"] }), &place, notes),
            );
            let items_inside = self::items(&node["children"], &format!("{place}/"), &parent, notes);
            items.push(Item::Folder {
                name,
                headers,
                auth,
                items: items_inside,
            });
            continue;
        }
        let Some(body) = kind_of(node, &place, notes) else {
            continue;
        };
        note_extras(node, &place, notes);
        let mut request = request(node, name, body, &place, notes);
        map_request(&mut request, &mut |text| convert_text(text, &place, notes));
        parent.add_variables(&mut request);
        items.push(Item::Request(Box::new(request)));
    }
    items
}

#[derive(Clone, Copy)]
enum Kind {
    Http,
    WebSocket,
}

/// `None` for requests that askpad does not have.
fn kind_of(node: &Value, place: &str, notes: &mut Notes) -> Option<Kind> {
    let id = text(&node["meta"], "id");
    if node["method"].as_str().is_some_and(|m| !m.is_empty()) {
        return Some(Kind::Http);
    }
    if node.get("reflectionApi").is_some() {
        notes.add("gRPC requests", place);
        return None;
    }
    let is_socket_io = id.starts_with("socketio-req")
        || node.get("eventListeners").is_some()
        || node["settings"].get("path").is_some()
        || node["body"].get("eventName").is_some();
    if is_socket_io && !id.starts_with("ws-req") {
        notes.add("Socket.IO requests", place);
        return None;
    }
    Some(Kind::WebSocket)
}

fn note_extras(json: &Value, place: &str, notes: &mut Notes) {
    let has_text = |value: &Value| value.as_str().is_some_and(|text| !text.trim().is_empty());
    let scripts = &json["scripts"];
    if has_text(&scripts["preRequest"]) || has_text(&scripts["afterResponse"]) {
        notes.add("Scripts and tests", place);
    }
    if has_text(&json["meta"]["description"]) {
        notes.add("Descriptions", place);
    }
    if !list(&json["examples"]).is_empty() {
        notes.add("Example responses", place);
    }
}

fn rows(json: &Value) -> Vec<KeyValue> {
    list(json)
        .iter()
        .map(|row| KeyValue {
            enabled: !is_set(row, "disabled"),
            ..KeyValue::new(text(row, "name"), text(row, "value"))
        })
        .filter(|row| !row.name.is_empty() || !row.value.is_empty())
        .collect()
}

fn convert_row(row: &KeyValue, place: &str, notes: &mut Notes) -> KeyValue {
    KeyValue {
        name: convert_text(&row.name, place, notes),
        value: convert_text(&row.value, place, notes),
        enabled: row.enabled,
    }
}

fn request(json: &Value, name: String, kind: Kind, place: &str, notes: &mut Notes) -> Request {
    let (url, mut params) = split_query(&text(json, "url"));
    params.extend(rows(&json["parameters"]).iter().map(percent_decoded));
    let mut request = Request {
        name,
        url,
        params,
        headers: rows(&json["headers"]),
        auth: auth(&json["authentication"], place, notes).unwrap_or_default(),
        ..Request::default()
    };
    match kind {
        Kind::Http => {
            request.method = text(json, "method");
            request.body = body(&json["body"], &request.headers);
        }
        Kind::WebSocket => {
            let single = std::slice::from_ref(&json["body"]);
            let messages = list(&json["payloads"]).iter().chain(single);
            request.body = Body::WebSocket {
                messages: messages
                    .map(|message| Message {
                        name: text(message, "name"),
                        text: text(message, "value"),
                        binary: false,
                    })
                    .filter(|message| !message.text.is_empty())
                    .collect(),
            };
        }
    }
    drop_content_type(&mut request);
    let values: Vec<_> = rows(&json["pathParameters"])
        .into_iter()
        .map(|row| (row.name, row.value))
        .collect();
    path_params(&mut request, &values);

    let settings = &json["settings"];
    request.options.follow_redirects = settings["followRedirects"] != "off";
    request.options.use_cookies = settings["cookies"]["send"].as_bool().unwrap_or(true);
    request
}

fn body(json: &Value, headers: &[KeyValue]) -> Body {
    let mime = text(json, "mimeType");
    let raw = text(json, "text");
    let essence = mime.split(';').next().unwrap_or_default().trim();
    match essence {
        "application/graphql" => graphql(&raw),
        "application/x-www-form-urlencoded" if json["params"].is_array() => Body::Form {
            fields: rows(&json["params"]),
        },
        "multipart/form-data" => Body::Multipart {
            parts: list(&json["params"]).iter().map(part).collect(),
        },
        _ if !text(json, "fileName").is_empty() => Body::File {
            path: text(json, "fileName"),
            content_type: String::new(),
        },
        _ if raw.is_empty() => Body::None,
        "" => text_body(raw, content_type(headers).unwrap_or_default()),
        _ => text_body(raw, &mime),
    }
}

fn graphql(raw: &str) -> Body {
    let Ok(json) = serde_json::from_str::<Value>(raw) else {
        return Body::GraphQl {
            query: raw.to_owned(),
            variables: String::new(),
        };
    };
    Body::GraphQl {
        query: text(&json, "query"),
        variables: match &json["variables"] {
            Value::Object(fields) if fields.is_empty() => String::new(),
            Value::Object(fields) => serde_json::to_string_pretty(fields).unwrap_or_default(),
            other => as_text(other),
        },
    }
}

fn part(json: &Value) -> Part {
    Part {
        name: text(json, "name"),
        value: if json["type"] == "file" {
            PartValue::File(text(json, "fileName"))
        } else {
            PartValue::Text(text(json, "value"))
        },
        content_type: String::new(),
        enabled: !is_set(json, "disabled"),
    }
}

/// `None` if the auth comes from the folder.
fn auth(json: &Value, place: &str, notes: &mut Notes) -> Option<Auth> {
    let kind = json["type"].as_str().filter(|kind| !kind.is_empty())?;
    if is_set(json, "disabled") {
        return Some(Auth::None);
    }
    let value = |key: &str| text(json, key);
    Some(match kind {
        "none" => Auth::None,
        "basic" => Auth::Basic {
            username: value("username"),
            password: value("password"),
        },
        "bearer" => match value("prefix") {
            prefix if prefix.is_empty() || prefix.eq_ignore_ascii_case("bearer") => Auth::Bearer {
                token: value("token"),
            },
            prefix => Auth::ApiKey {
                name: "Authorization".into(),
                value: format!("{prefix} {}", value("token")),
                placement: ApiKeyPlacement::Header,
            },
        },
        "apikey" => match value("addTo").as_str() {
            "queryParams" => Auth::ApiKey {
                name: value("key"),
                value: value("value"),
                placement: ApiKeyPlacement::Query,
            },
            "cookie" => Auth::ApiKey {
                name: "Cookie".into(),
                value: format!("{}={}", value("key"), value("value")),
                placement: ApiKeyPlacement::Header,
            },
            _ => Auth::ApiKey {
                name: value("key"),
                value: value("value"),
                placement: ApiKeyPlacement::Header,
            },
        },
        "oauth2" if !value("accessTokenUrl").is_empty() => {
            oauth2(json, place, notes).map_or(Auth::None, Auth::OAuth2)
        }
        "oauth2" if !value("accessToken").is_empty() => {
            notes.add("OAuth 2 settings (the current token was kept)", place);
            Auth::Bearer {
                token: value("accessToken"),
            }
        }
        other => {
            notes.add(format!("Auth of the type {other}"), place);
            Auth::None
        }
    })
}

/// `None` for a way to get a token that askpad does not have.
fn oauth2(json: &Value, place: &str, notes: &mut Notes) -> Option<Box<OAuth2>> {
    let value = |key: &str| text(json, key);
    let grant = match &*value("grantType") {
        "client_credentials" => Grant::ClientCredentials,
        "" | "authorization_code" => Grant::AuthorizationCode,
        other => {
            notes.add(format!("OAuth 2 with the grant {other}"), place);
            return None;
        }
    };
    let extra = ["audience", "resource"].map(|name| KeyValue::new(name, value(name)));
    let mut settings = OAuth2 {
        grant,
        token_url: value("accessTokenUrl"),
        authorization_url: value("authorizationUrl"),
        client_id: value("clientId"),
        client_secret: value("clientSecret"),
        scope: value("scope"),
        client_auth: if is_set(json, "credentialsInBody") {
            ClientAuth::Body
        } else {
            ClientAuth::Basic
        },
        redirect_url: value("redirectUrl"),
        extra: extra
            .into_iter()
            .filter(|row| !row.value.is_empty())
            .collect(),
    };
    finish_oauth2(&mut settings, place, notes);
    Some(Box::new(settings))
}

/// Turns `{{ _.name }}` into `{{name}}` and the tags that askpad knows into
/// their variables. Other tags stay as they are.
fn convert_text(text: &str, place: &str, notes: &mut Notes) -> String {
    let text = super::common::map_variables(text, |content| {
        let name = plain_name(content);
        if name.contains('|') {
            notes.add(format!("The filter in {{{{ {content} }}}}"), place);
        }
        Some(format!("{{{{{name}}}}}"))
    });
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(start) = rest.find("{%") {
        let Some(length) = rest[start..].find("%}") else {
            break;
        };
        let end = start + length + 2;
        let tag = &rest[start + 2..end - 2];
        out.push_str(&rest[..start]);
        if let Some(variable) = known_tag(tag) {
            out.push_str(variable);
        } else {
            let name = tag.split_whitespace().next().unwrap_or("?");
            notes.add(format!("The template tag \"{name}\""), place);
            out.push_str(&rest[start..end]);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// `_.a`, `_['a']` and `_.a[0]` become `a`, `a` and `a.0`.
fn plain_name(content: &str) -> String {
    let path = content.strip_prefix('_').unwrap_or(content);
    if content.contains('|') || !(path.starts_with(['.', '[']) || content.contains('[')) {
        return content.to_owned();
    }
    path.split(['.', '[', ']', '\'', '"'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

fn known_tag(tag: &str) -> Option<&'static str> {
    let words: Vec<_> = tag
        .split([' ', ',', '\'', '"', '\n'])
        .filter(|word| !word.is_empty())
        .collect();
    match words[..] {
        ["uuid"] | ["uuid", "v4", ..] => Some("{{$uuid}}"),
        ["now"] | ["now", "iso-8601", ..] => Some("{{$isoTimestamp}}"),
        ["now", "unix", ..] => Some("{{$timestamp}}"),
        _ => None,
    }
}

/// Brings the flat list of v4 into the shape of v5.
pub fn read_v4(json: &Value) -> Result<Converted, String> {
    let resources = list(&json["resources"]);
    let mut children: HashMap<&str, Vec<&Value>> = HashMap::new();
    for resource in resources {
        let parent = resource["parentId"].as_str().unwrap_or_default();
        children.entry(parent).or_default().push(resource);
    }
    let files: Vec<_> = resources
        .iter()
        .filter(|resource| resource["_type"] == "workspace")
        .map(|workspace| v4_workspace(workspace, &children))
        .collect();
    let mut converted = files.iter().map(read_v5).collect::<Result<Vec<_>, _>>()?;
    match converted.len() {
        0 => Err("The Insomnia file has no collection".into()),
        1 => Ok(converted.remove(0)),
        _ => Ok(merge(converted)),
    }
}

/// Several collections become folders of one. Their environments keep their names.
fn merge(all: Vec<Converted>) -> Converted {
    let mut merged = Converted {
        bundle: Bundle {
            collection: Some(Settings {
                name: "Insomnia".into(),
                ..Settings::default()
            }),
            ..Bundle::default()
        },
        notes: Vec::new(),
    };
    for Converted { bundle, notes } in all {
        let settings = bundle.collection.unwrap_or_default();
        let mut items = bundle.items;
        let parent = Parent {
            auth: Some(settings.auth.clone()).filter(|auth| !auth.is_inherited()),
            headers: settings.headers.clone(),
            variables: settings.variables,
        };
        parent.apply_to_items(&mut items);
        for mut environment in bundle.environments {
            environment.name = format!("{} {}", settings.name, environment.name);
            merged.bundle.environments.push(environment);
        }
        merged.bundle.items.push(Item::Folder {
            name: settings.name,
            headers: settings.headers,
            auth: settings.auth,
            items,
        });
        merged.notes.extend(notes);
    }
    merged
}

type Children<'a> = HashMap<&'a str, Vec<&'a Value>>;

fn children_of<'a>(json: &Value, children: &Children<'a>, kind: &str) -> Vec<&'a Value> {
    let id = json["_id"].as_str().unwrap_or("-");
    children
        .get(id)
        .into_iter()
        .flatten()
        .copied()
        .filter(|child| child["_type"] == kind)
        .collect()
}

fn v4_workspace(workspace: &Value, children: &Children) -> Value {
    let base = children_of(workspace, children, "environment");
    let base = base.first().copied().unwrap_or(&Value::Null);
    let mut environment = v4_environment(base);
    environment["subEnvironments"] = children_of(base, children, "environment")
        .into_iter()
        .map(v4_environment)
        .collect();
    let spec = children_of(workspace, children, "api_spec");
    let suites = children_of(workspace, children, "unit_test_suite");
    json!({
        "type": "collection.insomnia.rest/5.0",
        "name": workspace["name"],
        "meta": { "description": workspace["description"] },
        "collection": v4_items(workspace, children, 0),
        "environments": environment,
        "spec": { "contents": spec.first().map(|spec| &spec["contents"]) },
        "testSuites": suites,
    })
}

fn v4_environment(json: &Value) -> Value {
    let pairs = list(&json["kvPairData"]).iter();
    let secrets: Vec<_> = pairs
        .filter(|pair| pair["type"] == "secret")
        .map(|pair| text(pair, "name"))
        .collect();
    let mut data = json["data"].as_object().cloned().unwrap_or_default();
    // Insomnia encrypts these values, so they are of no use here.
    for name in &secrets {
        data.insert(name.clone(), "".into());
    }
    json!({ "name": json["name"], "data": data, "confidentialKeys": secrets })
}

fn v4_items(parent: &Value, children: &Children, depth: usize) -> Value {
    // A damaged file can have folders that contain themselves.
    if depth > 50 {
        return Value::Null;
    }
    let id = parent["_id"].as_str().unwrap_or("-");
    let nodes = children.get(id).into_iter().flatten();
    nodes
        .filter_map(|json| {
            let kind = json["_type"].as_str()?;
            let mut node = Map::new();
            let mut copy = |keys: &[&str]| {
                for key in keys {
                    if let Some(value) = json.get(key) {
                        node.insert((*key).to_owned(), value.clone());
                    }
                }
            };
            copy(&["name", "authentication", "headers"]);
            match kind {
                "request_group" => {
                    copy(&["environment"]);
                    node.insert("children".into(), v4_items(json, children, depth + 1));
                }
                "request" => copy(&["url", "method", "body", "parameters", "pathParameters"]),
                "websocket_request" => {
                    copy(&["url", "parameters", "pathParameters"]);
                    let payloads = children_of(json, children, "websocket_payload");
                    node.insert("payloads".into(), json!(payloads));
                }
                "grpc_request" => {
                    node.insert("reflectionApi".into(), json!({}));
                }
                "socketio_request" => {
                    node.insert("url".into(), "".into());
                    node.insert("eventListeners".into(), json!([]));
                }
                _ => return None,
            }
            let meta = json!({
                "id": json["_id"],
                "sortKey": json["metaSortKey"],
                "description": json["description"],
            });
            node.insert("meta".into(), meta);
            let settings = json!({
                "followRedirects": json["settingFollowRedirects"],
                "cookies": { "send": json["settingSendCookies"] },
            });
            node.insert("settings".into(), settings);
            let scripts = json!({
                "preRequest": json["preRequestScript"],
                "afterResponse": json["afterResponseScript"],
            });
            node.insert("scripts".into(), scripts);
            Some(Value::Object(node))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import;

    const V5: &str = r#"
type: collection.insomnia.rest/5.0
name: Shop
meta: { id: wrk_1, description: "" }
collection:
  - name: Later
    url: "{{ _.base }}/later/:id?x=1"
    method: GET
    meta: { id: req_2, sortKey: 5 }
    parameters:
      - { name: q, value: a%20b+c }
      - { name: off, value: "1", disabled: true }
    pathParameters:
      - { name: id, value: "{% uuid 'v4' %}" }
    authentication: {}
    settings: { followRedirects: "off", cookies: { send: false, store: true } }
  - name: Orders
    meta: { id: fld_1, sortKey: -10 }
    environment: { shop: main, unused: 1, path: "{{ _.shop }}/x" }
    headers: [{ name: X-Folder, value: "yes" }]
    authentication: { type: bearer, token: "{{ _.auth.token }}", prefix: "" }
    children:
      - name: Create
        url: "{{ _['base'] }}/{{ _.path }}"
        method: POST
        meta: { id: req_1, sortKey: 1 }
        headers: [{ name: Content-Type, value: application/json }]
        body:
          mimeType: application/json
          text: |-
            { "at": "{% now 'iso-8601', '' %}", "old": "{% response 'body', 'req_2', 'x' %}" }
        scripts: { afterResponse: insomnia.test() }
      - name: Live
        url: wss://a.io/live
        meta: { id: ws-req_1, sortKey: 2 }
        body: { meta: { id: ws-payload_1 }, name: Hello, value: '{"a":1}', mode: application/json }
      - name: Rpc
        url: a.io
        meta: { id: greq_1, sortKey: 3 }
        reflectionApi: { enabled: false }
environments:
  name: Base Environment
  data: { base: https://a.io, auth: { token: abc }, list: [1, true] }
  subEnvironments:
    - name: Dev
      data: { base: http://localhost }
      confidentialKeys: [base]
"#;

    fn folder(items: &[Item], index: usize) -> &[Item] {
        match &items[index] {
            Item::Folder { items, .. } => items,
            Item::Request(_) => panic!("not a folder"),
        }
    }

    fn request_at(items: &[Item], index: usize) -> &Request {
        match &items[index] {
            Item::Request(request) => request,
            Item::Folder { .. } => panic!("not a request"),
        }
    }

    #[test]
    fn reads_version_5() {
        let Converted { bundle, notes } = import::read(V5).unwrap();
        let settings = bundle.collection.as_ref().unwrap();
        assert_eq!(settings.name, "Shop");
        let names: Vec<_> = settings.variables.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["base", "auth.token", "list.0", "list.1"]);
        assert!(bundle.environments[0].variables[0].secret);

        let orders = folder(&bundle.items, 0);
        let create = request_at(orders, 0);
        assert_eq!(create.url, "{{base}}/{{path}}");
        assert_eq!((&create.auth, create.headers.len()), (&Auth::Inherit, 0));
        let Item::Folder { headers, auth, .. } = &bundle.items[0] else {
            panic!("not a folder");
        };
        let token = "{{auth.token}}".into();
        assert_eq!(*auth, Auth::Bearer { token });
        assert_eq!(*headers, [KeyValue::new("X-Folder", "yes")]);
        let names: Vec<_> = create.variables.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["shop", "path"]);
        let Body::Json { text } = &create.body else {
            panic!("{:?}", create.body);
        };
        assert!(text.contains("\"{{$isoTimestamp}}\"") && text.contains("{% response"));

        let live = request_at(orders, 1);
        let message = Message {
            name: "Hello".into(),
            text: "{\"a\":1}".into(),
            binary: false,
        };
        assert_eq!(
            live.body,
            Body::WebSocket {
                messages: vec![message]
            }
        );

        let later = request_at(&bundle.items, 1);
        assert_eq!(later.url, "{{base}}/later/{{id}}");
        assert_eq!(later.params[0], KeyValue::new("x", "1"));
        assert_eq!(later.params[1], KeyValue::new("q", "a b+c"));
        assert!(!later.params[2].enabled);
        assert_eq!(later.variables, [Variable::new("id", "{{$uuid}}")]);
        assert_eq!(later.auth, Auth::Inherit);
        assert!(!later.options.follow_redirects && !later.options.use_cookies);
        assert_eq!(
            notes,
            [
                "Scripts and tests: Orders/Create",
                "The template tag \"response\": Orders/Create",
                "gRPC requests: Orders/Rpc",
            ]
        );
    }

    fn v4(resources: &Value) -> Converted {
        let json = json!({ "_type": "export", "__export_format": 4, "resources": resources });
        import::read(&json.to_string()).unwrap()
    }

    #[test]
    fn reads_version_4() {
        let Converted { bundle, notes } = v4(&json!([
            { "_id": "req_1", "_type": "request", "parentId": "fld_1", "name": "B", "metaSortKey": 2,
              "method": "POST", "url": "{{ base }}/x", "settingFollowRedirects": "off",
              "body": { "mimeType": "application/graphql",
                "text": "{\"query\":\"{a}\",\"variables\":{\"id\":1}}" },
              "authentication": { "type": "apikey", "key": "k", "value": "v", "addTo": "queryParams" } },
            { "_id": "req_2", "_type": "request", "parentId": "fld_1", "name": "A", "metaSortKey": 1,
              "method": "POST", "url": "a.io", "authentication": { "type": "basic", "disabled": true },
              "body": { "mimeType": "multipart/form-data", "params": [
                { "name": "f", "type": "file", "fileName": "/x" }, { "name": "t", "value": "1" } ] } },
            { "_id": "fld_1", "_type": "request_group", "parentId": "wrk_1", "name": "F", "metaSortKey": 0 },
            { "_id": "ws-req_1", "_type": "websocket_request", "parentId": "wrk_1", "name": "W",
              "url": "ws://a.io", "metaSortKey": 1 },
            { "_id": "p_1", "_type": "websocket_payload", "parentId": "ws-req_1", "name": "m", "value": "hi" },
            { "_id": "wrk_1", "_type": "workspace", "parentId": null, "name": "Old" },
            { "_id": "env_1", "_type": "environment", "parentId": "wrk_1", "name": "Base",
              "data": { "base": "a.io" } },
            { "_id": "env_2", "_type": "environment", "parentId": "env_1", "name": "Dev",
              "data": { "base": "b.io", "key": "encrypted" }, "environmentType": "kv",
              "kvPairData": [{ "name": "key", "value": "encrypted", "type": "secret" }] },
            { "_id": "grpc", "_type": "grpc_request", "parentId": "wrk_1", "name": "G", "metaSortKey": 9 },
        ]));
        assert_eq!(notes, ["gRPC requests: G"]);
        assert_eq!(
            bundle.collection.unwrap().variables,
            [Variable::new("base", "a.io")]
        );
        let dev = &bundle.environments[0].variables;
        assert_eq!(dev[0].value, "b.io");
        assert!(dev[1].secret && dev[1].value.is_empty());
        let items = folder(&bundle.items, 0);
        assert_eq!(request_at(items, 0).name, "A");
        assert_eq!(request_at(items, 0).auth, Auth::None);
        assert!(
            matches!(&request_at(items, 0).body, Body::Multipart { parts } if parts.len() == 2)
        );
        let graphql = request_at(items, 1);
        assert_eq!(graphql.url, "{{base}}/x");
        assert!(!graphql.options.follow_redirects);
        assert_eq!(
            graphql.body,
            Body::GraphQl {
                query: "{a}".into(),
                variables: "{\n  \"id\": 1\n}".into()
            }
        );
        let Body::WebSocket { messages } = &request_at(&bundle.items, 1).body else {
            panic!("no messages");
        };
        assert_eq!(messages[0].text, "hi");
    }

    #[test]
    fn several_workspaces_become_folders() {
        let resources = json!([
            { "_id": "w1", "_type": "workspace", "name": "One" },
            { "_id": "w2", "_type": "workspace", "name": "Two" },
            { "_id": "e1", "_type": "environment", "parentId": "w1", "data": { "host": "1.io", "x": 1 } },
            { "_id": "e2", "_type": "environment", "parentId": "e1", "name": "Dev", "data": {} },
            { "_id": "r1", "_type": "request", "parentId": "w1", "name": "R", "method": "GET", "url": "{{ _.host }}" },
        ]);
        let bundle = v4(&resources).bundle;
        assert_eq!(bundle.items.len(), 2);
        let request = request_at(folder(&bundle.items, 0), 0);
        assert_eq!(request.variables, [Variable::new("host", "1.io")]);
        assert_eq!(bundle.environments[0].name, "One Dev");
    }

    #[test]
    fn folders_keep_their_settings_and_requests_get_the_variables_for_them() {
        let resources = json!([
            { "_id": "w", "_type": "workspace", "name": "W" },
            { "_id": "f", "_type": "request_group", "parentId": "w", "name": "F",
              "environment": { "key": "{{ _.part }}", "part": "1", "unused": "2", "team": "a" },
              "authentication": { "type": "bearer", "token": "{{ _.key }}" },
              "headers": [
                  { "name": "X-Team", "value": "{{ _.team }}" },
                  { "name": "X-Off", "value": "{{ _.unused }}", "disabled": true },
              ] },
            { "_id": "r", "_type": "request", "parentId": "f", "name": "R", "method": "GET", "url": "a.io" },
        ]);
        let bundle = v4(&resources).bundle;
        let Item::Folder { headers, auth, .. } = &bundle.items[0] else {
            panic!("not a folder");
        };
        let token = "{{key}}".into();
        assert_eq!(*auth, Auth::Bearer { token });
        assert_eq!(headers[0], KeyValue::new("X-Team", "{{team}}"));
        assert!(!headers[1].enabled);
        let request = request_at(folder(&bundle.items, 0), 0);
        assert_eq!((&request.auth, request.headers.len()), (&Auth::Inherit, 0));
        let mut names: Vec<_> = request.variables.iter().map(|v| v.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["key", "part", "team"]);
    }

    #[test]
    fn reads_environments_and_refuses_other_files() {
        let text = "type: environment.insomnia.rest/5.0\nname: E\nenvironments:\n  name: Base\n  \
                    data: {a: 1, b: 2}\n  subEnvironments:\n    - {name: Dev, data: {b: 3}}\n";
        let bundle = import::read(text).unwrap().bundle;
        assert!(bundle.collection.is_none());
        let expected = [Variable::new("a", "1"), Variable::new("b", "3")];
        assert_eq!(bundle.environments[0].variables, expected);
        let error = import::read("type: mock.insomnia.rest/5.0\nname: M\n").unwrap_err();
        assert!(error.contains("mock.insomnia.rest"), "{error}");
        let error = import::read("type: collection.insomnia.rest/5.0\nname: [").unwrap_err();
        assert!(error.contains("YAML"), "{error}");
    }

    #[test]
    fn special_auth_becomes_headers() {
        let mut notes = Notes::default();
        let mut read = |json: Value| auth(&json, "a", &mut notes);
        let header = |name: &str, value: &str| {
            Some(Auth::ApiKey {
                name: name.into(),
                value: value.into(),
                placement: ApiKeyPlacement::Header,
            })
        };
        let token = json!({ "type": "bearer", "token": "t", "prefix": "Token" });
        assert_eq!(read(token), header("Authorization", "Token t"));
        let cookie = json!({ "type": "apikey", "key": "k", "value": "v", "addTo": "cookie" });
        assert_eq!(read(cookie), header("Cookie", "k=v"));
        assert_eq!(read(json!({ "type": "ntlm" })), Some(Auth::None));
        assert_eq!(read(json!({})), None);
        assert_eq!(notes.into_lines(), ["Auth of the type ntlm: a"]);
    }

    #[test]
    fn oauth2_settings_are_kept() {
        let json = json!({
            "type": "oauth2",
            "grantType": "authorization_code",
            "accessTokenUrl": "https://a.io/token",
            "authorizationUrl": "https://a.io/authorize",
            "clientId": "me",
            "clientSecret": "{{ _.secret }}",
            "credentialsInBody": true,
            "audience": "x",
            "resource": "",
            "redirectUrl": "http://localhost:7000/cb",
            "usePkce": false,
        });
        let mut notes = Notes::default();
        let expected = OAuth2 {
            grant: Grant::AuthorizationCode,
            token_url: "https://a.io/token".into(),
            authorization_url: "https://a.io/authorize".into(),
            client_id: "me".into(),
            client_secret: "{{ _.secret }}".into(),
            client_auth: ClientAuth::Body,
            redirect_url: "http://localhost:7000/cb".into(),
            extra: vec![KeyValue::new("audience", "x")],
            ..OAuth2::default()
        };
        let found = auth(&json, "a", &mut notes);
        assert_eq!(found, Some(Auth::OAuth2(Box::new(expected))));
        assert_eq!(notes.into_lines(), [""; 0]);
    }

    #[test]
    fn variable_names_become_plain() {
        for (content, expected) in [
            ("_.a", "a"),
            ("a", "a"),
            ("_a", "_a"),
            ("_['a']", "a"),
            ("_.a.b[0]", "a.b.0"),
            ("list[1].x", "list.1.x"),
            ("_.a | upper", "_.a | upper"),
        ] {
            assert_eq!(plain_name(content), expected, "{content}");
        }
    }
}
