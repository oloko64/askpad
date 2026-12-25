//! Reads collections (v2.0 and v2.1) and environments of Postman.

use serde_json::Value;

use super::common::{
    Notes, content_type, convert_generated, decoded, drop_content_type, finish_oauth2, is_set,
    list, map_auth, map_request, path_params, text, text_body,
};
use crate::{
    bundle::{Bundle, Converted, Item, Settings, or_untitled},
    model::{
        ApiKeyPlacement, Auth, Body, ClientAuth, Environment, Grant, KeyValue, OAuth2, Part,
        PartValue, Request, Variable,
    },
    url::split_query,
};

pub fn is_collection(json: &Value) -> bool {
    let schema = text(&json["info"], "schema");
    json["item"].is_array() && (schema.contains("postman") || schema.contains("/collection/v2"))
}

pub fn is_environment(json: &Value) -> bool {
    json["values"].is_array()
        && (json["_postman_variable_scope"].is_string() || json["name"].is_string())
}

pub fn environment(json: &Value) -> Converted {
    let mut environment = Environment::new(or_untitled(&text(json, "name")));
    environment.variables = list(&json["values"]).iter().map(variable).collect();
    Converted {
        bundle: Bundle {
            environments: vec![environment],
            ..Bundle::default()
        },
        notes: Vec::new(),
    }
}

pub fn collection(json: &Value) -> Converted {
    let mut notes = Notes::default();
    let name = text(&json["info"], "name");
    let name = or_untitled(&name).to_owned();
    note_extras(json, &name, &mut notes);
    let auth = auth(&json["auth"], &name, &mut notes).unwrap_or_default();
    let mut variables: Vec<_> = list(&json["variable"]).iter().map(variable).collect();
    for variable in &mut variables {
        variable.value = convert_generated(&variable.value, &name, &mut notes);
    }
    let bundle = Bundle {
        items: items(&json["item"], "", &mut notes),
        collection: Some(Settings {
            name,
            variables,
            headers: Vec::new(),
            auth,
        }),
        ..Bundle::default()
    };
    Converted {
        bundle,
        notes: notes.into_lines(),
    }
}

fn variable(json: &Value) -> Variable {
    let name = match text(json, "key") {
        name if name.is_empty() => text(json, "id"),
        name => name,
    };
    Variable {
        enabled: !is_set(json, "disabled") && json["enabled"].as_bool().unwrap_or(true),
        secret: json["type"] == "secret",
        ..Variable::new(name, text(json, "value"))
    }
}

fn items(json: &Value, path: &str, notes: &mut Notes) -> Vec<Item> {
    list(json)
        .iter()
        .map(|item| {
            let name = text(item, "name");
            let name = or_untitled(&name).to_owned();
            let place = format!("{path}{name}");
            note_extras(item, &place, notes);
            if item["item"].is_array() {
                let mut auth = auth(&item["auth"], &place, notes).unwrap_or_default();
                map_auth(&mut auth, &mut |text| {
                    *text = convert_generated(text, &place, notes);
                });
                return Item::Folder {
                    name,
                    headers: Vec::new(),
                    auth,
                    items: items(&item["item"], &format!("{place}/"), notes),
                };
            }
            let mut request = request(item, name, &place, notes);
            map_request(&mut request, &mut |text| {
                convert_generated(text, &place, notes)
            });
            Item::Request(Box::new(request))
        })
        .collect()
}

fn note_extras(json: &Value, place: &str, notes: &mut Notes) {
    let has_script = list(&json["event"]).iter().any(|event| {
        let code = &event["script"]["exec"];
        let has_text = |line: &Value| line.as_str().is_some_and(|line| !line.trim().is_empty());
        has_text(code) || list(code).iter().any(has_text)
    });
    if has_script {
        notes.add("Scripts and tests", place);
    }
    let has_description = |json: &Value| {
        let description = &json["description"];
        let content = description["content"].as_str().or(description.as_str());
        content.is_some_and(|text| !text.trim().is_empty())
    };
    if has_description(json) || has_description(&json["info"]) || has_description(&json["request"])
    {
        notes.add("Descriptions", place);
    }
    if !list(&json["response"]).is_empty() {
        notes.add("Example responses", place);
    }
}

fn row(json: &Value) -> KeyValue {
    KeyValue {
        enabled: !is_set(json, "disabled"),
        ..KeyValue::new(text(json, "key"), text(json, "value"))
    }
}

fn request(item: &Value, name: String, place: &str, notes: &mut Notes) -> Request {
    let json = &item["request"];
    // A request can be only its URL.
    let url = if json.is_string() { json } else { &json["url"] };
    let method = json["method"].as_str().unwrap_or("GET").to_owned();
    let mut request = Request {
        name,
        method,
        headers: headers(&json["header"]),
        auth: auth(&json["auth"], place, notes).unwrap_or_default(),
        ..Request::default()
    };
    read_url(&mut request, url);
    if !is_set(&json["body"], "disabled") {
        request.body = body(&json["body"], &request.headers, place, notes);
    }
    drop_content_type(&mut request);

    let behavior = &item["protocolProfileBehavior"];
    request.options.follow_redirects = behavior["followRedirects"].as_bool().unwrap_or(true);
    request.options.verify_certificates = behavior["strictSSL"].as_bool().unwrap_or(true);
    request.options.use_cookies = !is_set(behavior, "disableCookies");
    request
}

fn headers(json: &Value) -> Vec<KeyValue> {
    // v2.0 also allows one text with a header per line.
    if let Some(text) = json.as_str() {
        return text
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| KeyValue::new(name.trim(), value.trim()))
            .collect();
    }
    list(json).iter().map(row).collect()
}

fn read_url(request: &mut Request, json: &Value) {
    let raw = match json.as_str() {
        Some(raw) => raw.to_owned(),
        None => match text(json, "raw") {
            raw if raw.is_empty() => joined_url(json),
            raw => raw,
        },
    };
    let (base, params) = split_query(&raw);
    let base = base.split('#').next().unwrap_or_default();
    base.clone_into(&mut request.url);
    request.params = match json["query"].as_array() {
        // Only this list has the disabled ones.
        Some(query) => query.iter().map(|param| decoded(&row(param))).collect(),
        None => params,
    };
    let values: Vec<_> = list(&json["variable"])
        .iter()
        .map(variable)
        .map(|variable| (variable.name, variable.value))
        .collect();
    path_params(request, &values);
}

fn joined_url(json: &Value) -> String {
    let joined = |value: &Value, separator: &str| match value.as_array() {
        Some(parts) => {
            let parts: Vec<_> = parts
                .iter()
                .map(|part| match part.as_str() {
                    Some(part) => part.to_owned(),
                    None => text(part, "value"),
                })
                .collect();
            parts.join(separator)
        }
        None => value.as_str().unwrap_or_default().to_owned(),
    };
    let mut url = joined(&json["host"], ".");
    if let Some(protocol) = json["protocol"].as_str() {
        url = format!("{}://{url}", protocol.trim_end_matches("://"));
    }
    let port = text(json, "port");
    if !port.is_empty() {
        url = format!("{url}:{port}");
    }
    let path = joined(&json["path"], "/");
    if !path.is_empty() {
        url = format!("{url}/{}", path.trim_start_matches('/'));
    }
    url
}

fn body(json: &Value, headers: &[KeyValue], place: &str, notes: &mut Notes) -> Body {
    match json["mode"].as_str() {
        Some("raw") => {
            let raw = text(json, "raw");
            if raw.is_empty() {
                return Body::None;
            }
            let language = json["options"]["raw"]["language"].as_str();
            let from_language = match language {
                Some("json") => "application/json",
                Some("xml") => "application/xml",
                Some("html") => "text/html",
                Some("javascript") => "application/javascript",
                _ => "text/plain",
            };
            text_body(raw, content_type(headers).unwrap_or(from_language))
        }
        Some("urlencoded") => Body::Form {
            fields: list(&json["urlencoded"]).iter().map(row).collect(),
        },
        Some("formdata") => Body::Multipart {
            parts: list(&json["formdata"]).iter().flat_map(parts).collect(),
        },
        Some("file") => Body::File {
            path: match &json["file"] {
                Value::String(path) => path.clone(),
                file => text(file, "src"),
            },
            content_type: String::new(),
        },
        Some("graphql") => {
            let variables = &json["graphql"]["variables"];
            Body::GraphQl {
                query: text(&json["graphql"], "query"),
                variables: match variables {
                    Value::Object(_) => serde_json::to_string_pretty(variables).unwrap_or_default(),
                    other => super::common::as_text(other),
                },
            }
        }
        Some(other) => {
            notes.add(format!("Body of the type {other}"), place);
            Body::None
        }
        None => Body::None,
    }
}

/// One field can name several files.
fn parts(json: &Value) -> Vec<Part> {
    let part = |value| Part {
        name: text(json, "key"),
        value,
        content_type: text(json, "contentType"),
        enabled: !is_set(json, "disabled"),
    };
    if json["type"] != "file" {
        return vec![part(PartValue::Text(text(json, "value")))];
    }
    match &json["src"] {
        Value::Array(paths) if !paths.is_empty() => paths
            .iter()
            .map(|path| part(PartValue::File(super::common::as_text(path))))
            .collect(),
        Value::String(path) => vec![part(PartValue::File(path.clone()))],
        _ => vec![part(PartValue::File(String::new()))],
    }
}

/// `None` if the auth comes from the parent.
fn auth(json: &Value, place: &str, notes: &mut Notes) -> Option<Auth> {
    let kind = json["type"].as_str()?;
    let value = |key: &str| {
        let settings = &json[kind];
        // v2.0 has an object, v2.1 a list of keys and values.
        match settings.as_array() {
            Some(list) => list
                .iter()
                .find(|entry| entry["key"] == key)
                .map_or_else(String::new, |entry| text(entry, "value")),
            None => text(settings, key),
        }
    };
    Some(match kind {
        "noauth" => Auth::None,
        "bearer" => Auth::Bearer {
            token: value("token"),
        },
        "basic" => Auth::Basic {
            username: value("username"),
            password: value("password"),
        },
        "apikey" => Auth::ApiKey {
            name: value("key"),
            value: value("value"),
            placement: if value("in") == "query" {
                ApiKeyPlacement::Query
            } else {
                ApiKeyPlacement::Header
            },
        },
        "oauth2" if !value("accessTokenUrl").is_empty() => {
            oauth2(&json[kind], &value, place, notes).map_or(Auth::None, Auth::OAuth2)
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
fn oauth2(
    json: &Value,
    value: &dyn Fn(&str) -> String,
    place: &str,
    notes: &mut Notes,
) -> Option<Box<OAuth2>> {
    let grant = match &*value("grant_type") {
        "client_credentials" => Grant::ClientCredentials,
        // Postman only writes its default after it was chosen by hand.
        "" | "authorization_code" | "authorization_code_with_pkce" => Grant::AuthorizationCode,
        other => {
            notes.add(format!("OAuth 2 with the grant {other}"), place);
            return None;
        }
    };
    let mut extra = Vec::new();
    for name in ["audience", "resource"] {
        if !value(name).is_empty() {
            extra.push(KeyValue::new(name, value(name)));
        }
    }
    let rows = |key: &str| {
        let list = match json.as_array() {
            Some(list) => list.iter().find(|entry| entry["key"] == key)?.get("value"),
            None => json.get(key),
        };
        list?.as_array().cloned()
    };
    let is_login = grant == Grant::AuthorizationCode;
    let login = rows("authRequestParams").filter(|_| is_login);
    for row in rows("tokenRequestParams")
        .into_iter()
        .chain(login)
        .flatten()
    {
        let is_enabled = row["enabled"].as_bool().unwrap_or(true);
        let name = text(&row, "key");
        if !is_enabled || name.is_empty() {
            continue;
        }
        if row["send_as"] == "request_header" {
            notes.add("Headers for the token server of OAuth 2", place);
        } else if !extra.iter().any(|other| other.name == name) {
            extra.push(KeyValue::new(name, text(&row, "value")));
        }
    }
    if value("addTokenTo") == "queryParams" {
        notes.add(
            "The OAuth 2 token in the address (it is sent in a header)",
            place,
        );
    }
    let mut settings = OAuth2 {
        grant,
        token_url: value("accessTokenUrl"),
        authorization_url: value("authUrl"),
        client_id: value("clientId"),
        client_secret: value("clientSecret"),
        scope: value("scope"),
        client_auth: if value("client_authentication") == "body" {
            ClientAuth::Body
        } else {
            ClientAuth::Basic
        },
        redirect_url: value("redirect_uri"),
        extra,
    };
    finish_oauth2(&mut settings, place, notes);
    Some(Box::new(settings))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn requests(json: &Value) -> (Vec<Request>, Vec<String>) {
        let json = json!({
            "info": { "name": "C", "schema":
                "https://schema.getpostman.com/json/collection/v2.1.0/collection.json" },
            "item": json,
        });
        assert!(is_collection(&json));
        let converted = collection(&json);
        let items = converted.bundle.items.into_iter();
        let requests = items.map(|item| match item {
            Item::Request(request) => *request,
            Item::Folder { .. } => panic!("a folder"),
        });
        (requests.collect(), converted.notes)
    }

    fn one(json: &Value) -> Request {
        let (mut requests, notes) = requests(&json!([json]));
        assert_eq!(notes, [""; 0]);
        requests.remove(0)
    }

    #[test]
    fn reads_urls() {
        let request = one(&json!({ "name": "a", "request": {
            "method": "PUT",
            "header": [{ "key": "X-A", "value": "1" }, { "key": "X-B", "value": "2", "disabled": true }],
            "url": {
                "raw": "{{base}}/users/:id?q=a%20b&off=1",
                "host": ["{{base}}"],
                "path": ["users", ":id"],
                "query": [
                    { "key": "q", "value": "a%20b" },
                    { "key": "off", "value": null, "disabled": true },
                ],
                "variable": [{ "key": "id", "value": "7" }],
            },
        }}));
        assert_eq!(
            (request.method.as_str(), request.url.as_str()),
            ("PUT", "{{base}}/users/{{id}}")
        );
        assert_eq!(request.params[0], KeyValue::new("q", "a b"));
        assert!(!request.params[1].enabled && !request.headers[1].enabled);
        assert_eq!(request.variables, [Variable::new("id", "7")]);
        assert_eq!(request.auth, Auth::Inherit);

        let short = one(&json!({ "name": "", "request": "https://a.io/x?y=1#z" }));
        assert_eq!(
            (short.name.as_str(), short.url.as_str()),
            ("Untitled", "https://a.io/x")
        );
        assert_eq!(short.params, [KeyValue::new("y", "1")]);
        let parts = one(&json!({ "name": "p", "request": { "url": {
            "protocol": "https", "host": ["a", "io"], "port": "81", "path": ["x", "y"],
        }}}));
        assert_eq!(parts.url, "https://a.io:81/x/y");
    }

    #[test]
    fn reads_bodies() {
        let body = |body: &Value| {
            let request = json!({ "url": "a.io", "method": "POST", "body": body,
                "header": [{ "key": "Content-Type", "value": "application/x-www-form-urlencoded" }] });
            one(&json!({ "name": "a", "request": request })).body
        };
        let raw = json!({ "name": "a", "request": { "url": "a.io", "body": {
            "mode": "raw", "raw": "{}", "options": { "raw": { "language": "json" } } } } });
        assert_eq!(one(&raw).body, Body::Json { text: "{}".into() });
        assert_eq!(
            body(&json!({ "mode": "urlencoded", "urlencoded": [{ "key": "a", "value": "b" }] })),
            Body::Form {
                fields: vec![KeyValue::new("a", "b")]
            }
        );
        let Body::Multipart { parts } = body(&json!({ "mode": "formdata", "formdata": [
            { "key": "t", "value": "x", "type": "text", "contentType": "text/csv" },
            { "key": "f", "type": "file", "src": ["/a", "/b"] },
        ]})) else {
            panic!("no parts");
        };
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].content_type, "text/csv");
        assert_eq!(parts[2].value, PartValue::File("/b".into()));
        let graphql =
            body(&json!({ "mode": "graphql", "graphql": { "query": "{a}", "variables": "{}" } }));
        assert!(matches!(graphql, Body::GraphQl { .. }));
        assert_eq!(
            body(&json!({ "mode": "file", "file": { "src": "/x" } })),
            Body::File {
                path: "/x".into(),
                content_type: String::new()
            }
        );
        assert_eq!(
            body(&json!({ "mode": "raw", "raw": "x", "disabled": true })),
            Body::None
        );
    }

    #[test]
    fn folders_keep_their_auth() {
        let json = json!({
            "info": { "name": "Api", "schema": "https://schema.getpostman.com/json/collection/v2.0.0/" },
            "auth": { "type": "apikey", "apikey": { "key": "k", "value": "v", "in": "query" } },
            "variable": [{ "key": "base", "value": "a.io" }, { "id": "old", "value": 5 }],
            "item": [{ "name": "F", "auth": { "type": "basic", "basic": { "username": "u", "password": "p" } },
                "item": [
                    { "name": "from folder", "request": "a.io" },
                    { "name": "own", "request": { "url": "a.io", "auth": { "type": "noauth" } } },
                    { "name": "Deep", "item": [{ "name": "far", "request": "a.io" }] },
                ],
            }, { "name": "top", "request": "a.io" }],
        });
        let bundle = collection(&json).bundle;
        let settings = bundle.collection.as_ref().unwrap();
        assert!(matches!(
            settings.auth,
            Auth::ApiKey {
                placement: ApiKeyPlacement::Query,
                ..
            }
        ));
        assert_eq!(
            settings.variables,
            [Variable::new("base", "a.io"), Variable::new("old", "5")]
        );
        let text = bundle.to_json();
        assert_eq!(text.matches("\"username\": \"u\"").count(), 1);
        assert!(matches!(
            &bundle.items[0],
            Item::Folder {
                auth: Auth::Basic { .. },
                ..
            }
        ));
        assert_eq!(bundle.count_requests(), 4);
    }

    #[test]
    fn reports_what_is_missing() {
        let (requests, notes) = requests(&json!([
            { "name": "a", "event": [{ "listen": "test", "script": { "exec": ["pm.test()"] } }],
              "request": { "url": "a.io/{{$guid}}/{{$randomCity}}/{{$randomBird}}", "auth": { "type": "awsv4", "awsv4": [] } } },
            { "name": "b", "event": [{ "listen": "test", "script": { "exec": [""] } }],
              "response": [{}], "request": { "url": "a.io", "description": "text",
                "auth": { "type": "oauth2", "oauth2": [{ "key": "accessToken", "value": "t" }] } } },
        ]));
        assert_eq!(
            requests[0].url,
            "a.io/{{$uuid}}/{{$randomCity}}/{{$randomBird}}"
        );
        assert_eq!(requests[1].auth, Auth::Bearer { token: "t".into() });
        assert_eq!(
            notes,
            [
                "Scripts and tests: a",
                "Auth of the type awsv4: a",
                "The generated value {{$randomBird}}: a",
                "Descriptions: b",
                "Example responses: b",
                "OAuth 2 settings (the current token was kept): b",
            ]
        );
    }

    #[test]
    fn oauth2_settings_are_kept() {
        // As Postman writes it, with the parts that askpad does not have.
        let list = json!([
            { "key": "grant_type", "value": "authorization_code_with_pkce", "type": "string" },
            { "key": "accessToken", "value": "old", "type": "string" },
            { "key": "accessTokenUrl", "value": "https://a.io/token", "type": "string" },
            { "key": "authUrl", "value": "https://a.io/authorize", "type": "string" },
            { "key": "redirect_uri", "value": "https://oauth.pstmn.io/v1/callback" },
            { "key": "clientId", "value": "{{client_id}}", "type": "string" },
            { "key": "clientSecret", "value": "{{client_secret}}", "type": "string" },
            { "key": "scope", "value": "read", "type": "string" },
            { "key": "client_authentication", "value": "body", "type": "string" },
            { "key": "addTokenTo", "value": "queryParams", "type": "string" },
            { "key": "useBrowser", "value": false, "type": "boolean" },
            { "key": "authRequestParams", "type": "any", "value": [
                { "key": "audience", "value": "x", "enabled": true, "send_as": "request_url" }] },
            { "key": "tokenRequestParams", "type": "any", "value": [
                { "key": "audience", "value": "x", "enabled": true, "send_as": "request_body" },
                { "key": "off", "value": "x", "enabled": false, "send_as": "request_body" },
                { "key": "h", "value": "x", "enabled": true, "send_as": "request_header" }] },
        ]);
        let with = |list: Value| {
            json!([{ "name": "a", "request": { "url": "a.io",
                "auth": { "type": "oauth2", "oauth2": list } } }])
        };
        let (requests, notes) = self::requests(&with(list));
        let expected = OAuth2 {
            grant: Grant::AuthorizationCode,
            token_url: "https://a.io/token".into(),
            authorization_url: "https://a.io/authorize".into(),
            client_id: "{{client_id}}".into(),
            client_secret: "{{client_secret}}".into(),
            scope: "read".into(),
            client_auth: ClientAuth::Body,
            redirect_url: "https://oauth.pstmn.io/v1/callback".into(),
            extra: vec![KeyValue::new("audience", "x")],
        };
        assert_eq!(requests[0].auth, Auth::OAuth2(Box::new(expected)));
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert!(notes[2].contains("must be on this computer"), "{notes:?}");

        let (requests, notes) = self::requests(&with(json!([
            { "key": "grant_type", "value": "implicit" },
            { "key": "accessTokenUrl", "value": "https://a.io/token" },
        ])));
        assert_eq!(requests[0].auth, Auth::None);
        assert_eq!(notes, ["OAuth 2 with the grant implicit: a"]);
    }

    #[test]
    fn reads_environments() {
        let json = json!({ "name": "Dev", "_postman_variable_scope": "environment", "values": [
            { "key": "host", "value": "a.io", "enabled": true },
            { "key": "token", "value": "x", "type": "secret", "enabled": false },
        ]});
        assert!(is_environment(&json));
        let bundle = environment(&json).bundle;
        assert!(bundle.collection.is_none());
        let variables = &bundle.environments[0].variables;
        assert_eq!(variables[0], Variable::new("host", "a.io"));
        assert!(variables[1].secret && !variables[1].enabled);
    }
}
