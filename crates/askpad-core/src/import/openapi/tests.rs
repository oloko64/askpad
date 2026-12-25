#![allow(clippy::needless_pass_by_value)]

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::import;

/// A file with these paths and nothing else that matters.
fn api(paths: Value, more: Value) -> Value {
    let mut api = json!({
        "openapi": "3.0.3",
        "info": { "title": "Shop" },
        "servers": [{ "url": "https://api.shop.io/v1/" }],
        "paths": paths,
    });
    if let (Value::Object(api), Value::Object(more)) = (&mut api, more) {
        api.extend(more);
    }
    api
}

fn import(json: &Value) -> Converted {
    import::read(&json.to_string()).unwrap()
}

fn settings(converted: &Converted) -> &Settings {
    converted.bundle.collection.as_ref().unwrap()
}

fn requests(items: &[Item]) -> Vec<&Request> {
    let inside = items.iter().flat_map(|item| match item {
        Item::Folder { items, .. } => requests(items),
        Item::Request(request) => vec![&**request],
    });
    inside.collect()
}

fn only(converted: &Converted) -> &Request {
    let requests = requests(&converted.bundle.items);
    assert_eq!(requests.len(), 1);
    requests[0]
}

/// The request for `POST /x` with these settings.
fn post(operation: Value) -> Request {
    only(&import(&api(
        json!({ "/x": { "post": operation } }),
        json!({}),
    )))
    .clone()
}

/// The JSON that is made up for a schema.
fn example(schema: Value, schemas: Value) -> Value {
    let body = json!({ "content": { "application/json": { "schema": schema } } });
    let paths = json!({ "/x": { "post": { "requestBody": body } } });
    let more = json!({ "components": { "schemas": schemas } });
    let converted = import(&api(paths, more));
    let Body::Json { text } = &only(&converted).body else {
        panic!("no JSON");
    };
    serde_json::from_str(text).unwrap_or_default()
}

fn has_note(converted: &Converted, text: &str) -> bool {
    converted.notes.iter().any(|note| note.contains(text))
}

fn off(name: &str, value: &str) -> KeyValue {
    KeyValue {
        enabled: false,
        ..KeyValue::new(name, value)
    }
}

fn secret(name: &str) -> Variable {
    empty_secret(&name.to_owned())
}

#[test]
fn tags_become_folders_in_their_order() {
    let converted = import(&api(
        json!({
            "/b": { "get": { "tags": ["b", "a"], "summary": "List b" } },
            "/a": { "get": { "tags": ["a"], "operationId": "listA" } },
            "/c": { "post": { "tags": ["c"] }, "delete": {} },
        }),
        json!({ "tags": [{ "name": "a" }, { "name": "unused" }, { "name": "b" }] }),
    ));
    let name = |item: &Item| match item {
        Item::Folder { name, items, .. } => format!("{name}: {}", requests(items)[0].name),
        Item::Request(request) => request.name.clone(),
    };
    let names: Vec<_> = converted.bundle.items.iter().map(name).collect();
    assert_eq!(names, ["a: listA", "b: List b", "c: POST /c", "DELETE /c"]);
    assert_eq!(settings(&converted).name, "Shop");
}

#[test]
fn an_id_without_an_example_stays_empty() {
    let converted = import(&api(
        json!({ "/users/{id}/pets/{pet-id}.{format}/{id}": {
            "parameters": [{ "name": "id", "in": "path", "schema": { "type": "integer" } }],
            "delete": { "parameters": [
                { "name": "pet-id", "in": "path", "example": 7 },
                { "name": "format", "in": "path", "schema": { "enum": ["json", "xml"] } },
            ] },
        } }),
        json!({}),
    ));
    let request = only(&converted);
    assert_eq!(
        request.url,
        "{{baseUrl}}/users/{{id}}/pets/{{pet-id}}.{{format}}/{{id}}"
    );
    let expected = [("id", ""), ("pet-id", "7"), ("format", "json")];
    assert_eq!(
        request.variables,
        expected.map(|(name, value)| Variable::new(name, value))
    );
}

#[test]
fn names_of_ids_do_not_hide_other_variables() {
    let converted = import(&api(
        json!({ "/{username}/{a b}/{a:b}/{baseUrl}": { "get": {} } }),
        json!({
            "components": { "securitySchemes": { "login": { "type": "http", "scheme": "Basic" } } },
            "security": [{ "login": [] }],
        }),
    ));
    assert_eq!(
        only(&converted).url,
        "{{baseUrl}}/{{username2}}/{{a_b}}/{{a_b2}}/{{baseUrl2}}"
    );
    let auth = Auth::Basic {
        username: "{{username}}".into(),
        password: "{{password}}".into(),
    };
    assert_eq!(settings(&converted).auth, auth);
}

#[test]
fn optional_parameters_are_there_but_off() {
    let request = post(json!({ "parameters": [
        { "name": "page", "in": "query", "required": true, "schema": { "type": "integer", "minimum": 1 } },
        { "name": "sort", "in": "query", "schema": { "default": "name" } },
        { "name": "X-Trace", "in": "header", "schema": { "type": "string", "format": "uuid" } },
        { "name": "X-Tenant", "in": "header", "required": true, "examples": { "a": { "value": "acme" } } },
        { "name": "Accept", "in": "header", "required": true, "example": "text/html" },
        { "name": "lang", "in": "cookie", "required": true, "example": "en" },
        { "name": "tz", "in": "cookie", "required": true, "example": "utc" },
        { "name": "beta", "in": "cookie", "example": true },
    ] }));
    assert_eq!(
        request.params,
        [KeyValue::new("page", "1"), off("sort", "name")]
    );
    assert_eq!(
        request.headers,
        [
            off("X-Trace", "00000000-0000-0000-0000-000000000000"),
            KeyValue::new("X-Tenant", "acme"),
            KeyValue::new("Cookie", "lang=en; tz=utc"),
            off("Cookie", "beta=true"),
        ]
    );
}

#[test]
fn lists_and_objects_follow_the_style() {
    let parameter = |name: &str, style: Value, explode: Value, example: Value| {
        json!({ "name": name, "in": "query", "required": true,
                "style": style, "explode": explode, "example": example })
    };
    let request = post(json!({ "parameters": [
        parameter("a", Value::Null, Value::Null, json!([1, 2])),
        parameter("b", json!("form"), json!(false), json!([1, 2])),
        parameter("c", json!("pipeDelimited"), json!(false), json!([1, 2])),
        parameter("d", json!("spaceDelimited"), Value::Null, json!([1, 2])),
        parameter("e", json!("deepObject"), json!(true), json!({ "x": 1 })),
        parameter("f", Value::Null, Value::Null, json!({ "y": 2, "z": 3 })),
        { "name": "g", "in": "query", "required": true,
          "content": { "application/json": { "example": { "q": [1] } } } },
    ] }));
    let rows: Vec<_> = request
        .params
        .iter()
        .map(|row| format!("{}={}", row.name, row.value))
        .collect();
    let expected = [
        "a=1",
        "a=2",
        "b=1,2",
        "c=1|2",
        "d=1 2",
        "e[x]=1",
        "y=2",
        "z=3",
        "g={\"q\":[1]}",
    ];
    assert_eq!(rows, expected);
}

#[test]
fn an_operation_replaces_the_parameters_of_its_path() {
    let converted = import(&api(
        json!({ "/x": {
            "parameters": [{ "$ref": "#/components/parameters/page" }, { "name": "q", "in": "query", "example": "a" }],
            "get": { "parameters": [{ "name": "page", "in": "query", "required": true, "example": 2 }] },
        } }),
        json!({ "components": { "parameters": { "page": { "name": "page", "in": "query", "example": 1 } } } }),
    ));
    assert_eq!(
        only(&converted).params,
        [KeyValue::new("page", "2"), off("q", "a")]
    );
}

#[test]
fn examples_use_the_types_of_the_schema() {
    let schema = json!({ "type": "object", "properties": {
        "id": { "type": "integer", "readOnly": true },
        "shared": { "$ref": "#/components/schemas/Hidden" },
        "name": { "type": "string", "example": "Ada" },
        "age": { "type": ["null", "integer"], "exclusiveMinimum": 17 },
        "price": { "type": "number", "minimum": 0.5 },
        "active": { "type": "boolean" },
        "kind": { "enum": [null, "cat"] },
        "since": { "type": "string", "format": "date" },
        "tags": { "type": "array", "items": { "type": "string", "examples": ["new"] } },
        "map": { "type": "object", "additionalProperties": { "type": "integer" } },
        "fixed": { "const": 5 },
        "any": {},
    } });
    let schemas = json!({ "Hidden": { "type": "string", "readOnly": true } });
    assert_eq!(
        example(schema, schemas),
        json!({ "name": "Ada", "age": 18, "price": 0.5, "active": true, "kind": "cat",
                "since": "2025-01-31", "tags": ["new"], "map": { "key": 0 }, "fixed": 5,
                "any": null })
    );
}

#[test]
fn schemas_are_put_together() {
    let schemas = json!({
        "Pet": { "type": "object", "properties": { "name": { "type": "string" } } },
        "Cat": { "allOf": [
            { "$ref": "#/components/schemas/Pet" },
            { "required": ["name"] },
            { "properties": { "lives": { "type": "integer", "example": 9 } } },
        ], "properties": { "color": { "example": "black" } } },
    });
    let schema = json!({ "properties": {
        "one": { "oneOf": [{ "type": "null" }, { "$ref": "#/components/schemas/Cat" }] },
        "any": { "anyOf": [{ "type": "integer" }, { "type": "string" }] },
        "text": { "description": "x", "allOf": [{ "type": "string", "enum": ["a"] }] },
    } });
    assert_eq!(
        example(schema, schemas),
        json!({ "one": { "name": "string", "lives": 9, "color": "black" }, "any": 0, "text": "a" })
    );
}

#[test]
fn schemas_that_contain_themselves_end() {
    let schemas = json!({
        "Node": { "properties": {
            "value": { "type": "integer" },
            "next": { "$ref": "#/components/schemas/Node" },
            "all": { "type": "array", "items": { "$ref": "#/components/schemas/Node" } },
            "other": { "$ref": "#/components/schemas/Other" },
        } },
        "Other": { "properties": { "back": { "$ref": "#/components/schemas/Node" } } },
        "Loop": { "$ref": "#/components/schemas/Loop" },
        "All": { "allOf": [{ "$ref": "#/components/schemas/All" }] },
    });
    let node = json!({ "$ref": "#/components/schemas/Node" });
    assert_eq!(
        example(node, schemas.clone()),
        json!({ "value": 0, "all": [], "other": {} })
    );
    for name in ["Loop", "All"] {
        let schema = json!({ "$ref": format!("#/components/schemas/{name}") });
        assert_eq!(example(schema, schemas.clone()), Value::Null, "{name}");
    }
}

#[test]
fn hostile_files_end_quickly() {
    // Each schema uses the next one ten times, which would be 10^20 values.
    let mut schemas = Map::new();
    for index in 0..20 {
        let next = json!({ "$ref": format!("#/components/schemas/S{}", index + 1) });
        let properties: Map<_, _> = (0..10).map(|n| (format!("p{n}"), next.clone())).collect();
        schemas.insert(format!("S{index}"), json!({ "properties": properties }));
    }
    // A long chain would need a deep stack.
    for index in 0..20_000 {
        let next = json!({ "$ref": format!("#/components/schemas/C{}", index + 1) });
        schemas.insert(
            format!("C{index}"),
            json!({ "properties": { "next": next } }),
        );
    }
    let long = "a".repeat(200_000);
    let mut paths = Map::new();
    for index in 0..300 {
        let schema = match index % 3 {
            0 => json!({ "$ref": "#/components/schemas/S0" }),
            1 => json!({ "$ref": "#/components/schemas/C0" }),
            _ => json!({ "type": "string", "example": long }),
        };
        let kind = ["application/json", "multipart/form-data"][index % 2];
        let body = json!({ "content": { kind: { "schema": schema } } });
        paths.insert(
            format!("/{index}"),
            json!({ "post": { "requestBody": body } }),
        );
    }
    let more = json!({ "components": { "schemas": schemas } });
    let start = Instant::now();
    let converted = read(&api(paths.into(), more)).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(20),
        "{:?}",
        start.elapsed()
    );
    assert!(has_note(&converted, "very large"), "{:?}", converted.notes);
    let bytes = converted.bundle.to_json().len();
    assert!(bytes < 300 * 1024 * 1024, "{bytes}");
}

#[test]
fn references_never_leave_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("secret.json");
    std::fs::write(&file, r#"{ "example": "hush" }"#).unwrap();
    let outside = |target: &str| {
        json!({ "requestBody": { "content": { "application/json": {
            "schema": { "properties": { "a": { "$ref": target } } }
        } } } })
    };
    let converted = import(&api(
        json!({
            "/a": { "post": outside(&file.display().to_string()) },
            "/b": { "post": outside(&format!("file://{}#/example", file.display())) },
            "/c": { "post": outside("https://example.com/x.json") },
            "/d": { "post": outside("#/nowhere") },
            "/e": { "$ref": "other.yaml" },
        }),
        json!({}),
    ));
    assert!(!converted.bundle.to_json().contains("hush"));
    assert_eq!(requests(&converted.bundle.items).len(), 4);
    let note = "References to other files or addresses: /e, POST /a, POST /b, POST /c";
    assert!(
        converted.notes.contains(&note.to_owned()),
        "{:?}",
        converted.notes
    );
    assert!(has_note(&converted, "lead nowhere: POST /d"));
}

#[test]
fn names_in_references_are_decoded() {
    let schema = json!({ "$ref": "#/components/schemas/a~1b%20c~0d" });
    let schemas = json!({ "a/b c~d": { "type": "boolean" } });
    assert_eq!(example(schema, schemas), json!(true));
}

#[test]
fn the_best_type_of_the_body_is_chosen() {
    let body = |content: Value| post(json!({ "requestBody": { "content": content } }));
    let request = body(json!({
        "application/xml": { "example": "<a/>" },
        "multipart/form-data": {},
        "application/vnd.api+json": { "example": { "a": 1 } },
    }));
    let text = "{\n  \"a\": 1\n}".to_owned();
    assert_eq!(request.body, Body::Json { text: text.clone() });
    let header = KeyValue::new("Content-Type", "application/vnd.api+json");
    assert_eq!(request.headers, [header]);

    let written = json!({ "application/json; charset=utf-8": { "example": "{\"a\":1}" } });
    let request = body(written);
    assert_eq!(request.body, Body::Json { text });
    assert_eq!(request.headers, []);

    let xml = body(json!({ "application/xml": { "example": "<a/>" } }));
    let expected = Body::Text {
        text: "<a/>".into(),
        content_type: "application/xml".into(),
    };
    assert_eq!(xml.body, expected);
    let file = body(json!({ "image/png": { "schema": { "format": "binary" } } }));
    let expected = Body::File {
        path: String::new(),
        content_type: "image/png".into(),
    };
    assert_eq!(file.body, expected);
}

#[test]
fn an_example_that_is_null_is_not_sent() {
    let body = |schema: Value| {
        let media = json!({ "schema": schema, "examples": { "default": { "value": null } } });
        post(json!({ "requestBody": { "content": { "application/json": media } } })).body
    };
    let text = "{\n  \"debug\": true\n}".to_owned();
    let schema = json!({ "properties": { "debug": { "type": "boolean" } } });
    assert_eq!(body(schema), Body::Json { text });
    let text = String::new();
    assert_eq!(body(json!({})), Body::Json { text });
}

#[test]
fn forms_have_a_row_for_each_field() {
    let schema = json!({ "properties": {
        "name": { "example": "Ada" },
        "tags": { "type": "array", "items": { "example": "x" } },
        "id": { "readOnly": true },
        "password": { "type": "string" },
        "photo": { "type": "string", "format": "binary" },
        "more": { "type": "array", "items": { "type": "string", "format": "binary" } },
    }, "required": ["photo", "password"] });
    let form = post(json!({ "requestBody": { "content": {
        "application/x-www-form-urlencoded": { "schema": schema, "example": { "tags": ["a", "b"] } }
    } } }));
    let Body::Form { fields } = &form.body else {
        panic!("{:?}", form.body);
    };
    let rows: Vec<_> = fields
        .iter()
        .map(|row| {
            format!(
                "{}{}={}",
                if row.enabled { "" } else { "-" },
                row.name,
                row.value
            )
        })
        .collect();
    let expected = [
        "-name=Ada",
        "tags=a",
        "tags=b",
        "password={{password}}",
        "photo=",
        "-more=",
    ];
    assert_eq!(rows, expected);
    assert_eq!(form.variables, [secret("password")]);

    let multipart = post(
        json!({ "requestBody": { "content": { "multipart/form-data": {
        "schema": schema, "encoding": { "photo": { "contentType": "image/png" } }
    } } } }),
    );
    let Body::Multipart { parts } = &multipart.body else {
        panic!("{:?}", multipart.body);
    };
    let files: Vec<_> = parts
        .iter()
        .filter(|part| part.value == PartValue::File(String::new()))
        .map(|part| (part.name.as_str(), part.content_type.as_str()))
        .collect();
    assert_eq!(files, [("photo", "image/png"), ("more", "")]);
}

#[test]
fn nested_fields_of_a_form_follow_the_encoding() {
    let form = post(
        json!({ "requestBody": { "content": { "application/x-www-form-urlencoded": {
        "schema": { "required": ["card"], "properties": {
            "card": { "example": { "number": 1, "owner": { "names": ["a", "b"] } } },
        } },
        "encoding": { "card": { "style": "deepObject", "explode": true } },
    } } } }),
    );
    let expected = [
        ("card[number]", "1"),
        ("card[owner][names][0]", "a"),
        ("card[owner][names][1]", "b"),
    ];
    let fields = expected.map(|(name, value)| KeyValue::new(name, value));
    assert_eq!(
        form.body,
        Body::Form {
            fields: fields.into()
        }
    );
}

fn with_security(schemes: Value, global: Value, own: Value) -> Converted {
    let mut operation = json!({});
    if !own.is_null() {
        operation["security"] = own;
    }
    let more = json!({ "components": { "securitySchemes": schemes }, "security": global });
    import(&api(json!({ "/x": { "get": operation } }), more))
}

#[test]
fn each_kind_of_auth_is_taken_over() {
    let key = |place: &str| json!({ "type": "apiKey", "name": "sid", "in": place });
    let api_key = |name: &str, value: &str, placement| Auth::ApiKey {
        name: name.into(),
        value: value.into(),
        placement,
    };
    let cases = [
        (
            json!({ "type": "http", "scheme": "bearer" }),
            Auth::Bearer {
                token: "{{token}}".into(),
            },
            vec!["token"],
        ),
        (
            json!({ "type": "http", "scheme": "basic" }),
            Auth::Basic {
                username: "{{username}}".into(),
                password: "{{password}}".into(),
            },
            vec!["username", "password"],
        ),
        (
            key("header"),
            api_key("sid", "{{apiKey}}", ApiKeyPlacement::Header),
            vec!["apiKey"],
        ),
        (
            key("query"),
            api_key("sid", "{{apiKey}}", ApiKeyPlacement::Query),
            vec!["apiKey"],
        ),
        (
            key("cookie"),
            api_key("Cookie", "sid={{apiKey}}", ApiKeyPlacement::Header),
            vec!["apiKey"],
        ),
    ];
    for (scheme, auth, names) in cases {
        let converted = with_security(json!({ "s": scheme }), json!([{ "s": [] }]), Value::Null);
        assert_eq!(settings(&converted).auth, auth);
        assert_eq!(only(&converted).auth, Auth::Inherit);
        let variables: Vec<_> = names.into_iter().map(secret).collect();
        assert_eq!(settings(&converted).variables[1..], variables);
    }
}

#[test]
fn requests_can_have_an_own_auth() {
    let schemes = json!({
        "bearer": { "type": "http", "scheme": "bearer" },
        "key": { "type": "apiKey", "name": "X-Key", "in": "header" },
        "session": { "type": "apiKey", "name": "sid", "in": "cookie" },
        "digest": { "type": "http", "scheme": "digest" },
        "unused": { "type": "http", "scheme": "bearer" },
    });
    let global = json!([{ "bearer": [] }]);
    let own = |own: Value| with_security(schemes.clone(), global.clone(), own);
    let auth = |json: Value| only(&own(json)).auth.clone();
    assert_eq!(auth(json!([])), Auth::None);
    assert_eq!(auth(json!([{}])), Auth::None);
    assert_eq!(auth(json!([{ "bearer": [] }])), Auth::Inherit);

    let converted = own(json!([{ "digest": [] }, { "key": [], "bearer": [], "session": [] }]));
    let request = only(&converted);
    assert_eq!(request.auth, Auth::Inherit);
    assert_eq!(
        request.headers,
        [
            KeyValue::new("X-Key", "{{apiKey}}"),
            KeyValue::new("Cookie", "sid={{apiKey2}}"),
        ]
    );
    let names: Vec<_> = settings(&converted)
        .variables
        .iter()
        .map(|v| &v.name)
        .collect();
    assert_eq!(names, ["baseUrl", "token", "apiKey", "apiKey2"]);

    let converted = own(json!([{ "digest": [] }]));
    assert_eq!(only(&converted).auth, Auth::None);
    assert!(has_note(&converted, "Auth of the type digest: GET /x"));
    let converted = own(json!([{ "nope": [] }]));
    assert!(has_note(&converted, "does not describe: GET /x"));
}

#[test]
fn oauth2_keeps_its_addresses_and_scopes() {
    let flows = json!({
        "implicit": { "authorizationUrl": "https://a.io/auth" },
        "clientCredentials": { "tokenUrl": "/oauth/token", "scopes": { "read": "", "write": "", "x": "" } },
    });
    let schemes = json!({ "o": { "type": "oauth2", "flows": flows } });
    let converted = with_security(
        schemes,
        json!([{ "o": ["read"] }]),
        json!([{ "o": ["read", "write"] }]),
    );
    let Auth::OAuth2(oauth2) = &settings(&converted).auth else {
        panic!("no OAuth 2");
    };
    assert_eq!(oauth2.grant, Grant::ClientCredentials);
    assert_eq!(oauth2.token_url, "https://api.shop.io/oauth/token");
    assert_eq!(oauth2.scope, "read write");
    assert_eq!(oauth2.client_id, "{{clientId}}");
    assert_eq!(oauth2.client_secret, "{{clientSecret}}");
    assert_eq!(only(&converted).auth, Auth::Inherit);
    assert!(has_note(
        &converted,
        "Remove those that you do not have: Shop"
    ));

    let implicit = json!({ "o": { "type": "oauth2", "flows": { "implicit": {} } } });
    let converted = with_security(implicit, json!([{ "o": [] }]), Value::Null);
    assert_eq!(settings(&converted).auth, Auth::Inherit);
    assert!(has_note(
        &converted,
        "OAuth 2 with the grant implicit: Shop"
    ));
}

#[test]
fn more_servers_become_environments() {
    let converted = import(&api(
        json!({
            "/x": { "get": {} },
            "/files": { "post": { "servers": [{ "url": "https://files.shop.io" }] } },
        }),
        json!({ "servers": [
            { "url": "https://{region}.shop.io/v1/", "variables": { "region": { "default": "eu" } } },
            { "url": "https://{region}.test.shop.io", "description": "Staging\nand more",
              "variables": { "region": { "default": "us" } } },
            { "url": "http://localhost:80/v1" },
        ] }),
    ));
    let variables = |url: &str, region: &str| {
        [("baseUrl", url), ("region", region)].map(|(name, value)| Variable::new(name, value))
    };
    assert_eq!(
        settings(&converted).variables,
        variables("https://{{region}}.shop.io/v1", "eu")
    );
    let [staging, local] = &converted.bundle.environments[..] else {
        panic!("{:?}", converted.bundle.environments);
    };
    assert_eq!(staging.name, "Staging");
    assert_eq!(
        staging.variables,
        variables("https://{{region}}.test.shop.io", "us")
    );
    assert_eq!(local.name, "localhost:80");
    let files = requests(&converted.bundle.items)[1];
    assert_eq!(files.url, "{{baseUrl}}/files");
    let own = Variable::new("baseUrl", "https://files.shop.io");
    assert_eq!(files.variables, [own]);
}

#[test]
fn a_missing_host_is_reported() {
    for (servers, expected) in [(json!([{ "url": "/v1" }]), "/v1"), (json!([]), "")] {
        let converted = import(&api(
            json!({ "/x": { "get": {} } }),
            json!({ "servers": servers }),
        ));
        assert_eq!(settings(&converted).variables[0].value, expected);
        assert!(has_note(&converted, "does not name the server"));
    }
}

#[test]
fn what_is_left_out_is_in_the_notes() {
    let converted = import(&api(
        json!({ "/x": { "post": { "callbacks": { "done": {} }, "requestBody": { "content": {
            "text/xml": {}, "image/png": {},
        } } } } }),
        json!({ "webhooks": { "sold": {} } }),
    ));
    assert_eq!(
        converted.notes,
        [
            "Callbacks: POST /x",
            "Other types of the body: POST /x",
            "The body has no example: POST /x",
            "Descriptions and the expected responses: Shop",
            "Webhooks: Shop",
        ]
    );
}

const PETS_YAML: &str = r##"
openapi: 3.1.0
info: { title: Pets }
servers: [{ url: https://pets.io/v2 }]
tags: [{ name: pet }]
security: [{ key: [] }]
paths:
  /pets/{petId}:
    parameters:
      - { name: petId, in: path, required: true, schema: { type: integer } }
    get:
      tags: [pet]
      summary: Find a pet
      parameters:
        - { name: fields, in: query, schema: { type: array, items: { type: string, enum: [name] } } }
    put:
      tags: [pet]
      summary: Change a pet
      requestBody: { content: { application/json: { schema: { $ref: "#/components/schemas/Pet" } } } }
  /photos:
    post:
      summary: Upload
      security: [{ login: [write] }]
      requestBody:
        content:
          multipart/form-data:
            schema:
              type: object
              properties: { title: { type: string }, file: { type: string, format: binary } }
components:
  schemas:
    Pet: { type: object, properties: { name: { type: string, example: Rex }, age: { type: integer } } }
  securitySchemes:
    key: { type: apiKey, name: api_key, in: header }
    login:
      type: oauth2
      flows: { authorizationCode: { authorizationUrl: https://pets.io/a, tokenUrl: https://pets.io/t } }
"##;

const PETS_SWAGGER: &str = r##"
swagger: 2.0
info: { title: Pets }
host: pets.io
basePath: /v2
schemes: [http, https]
tags: [{ name: pet }]
security: [{ key: [] }]
paths:
  /pets/{petId}:
    parameters:
      - $ref: "#/parameters/petId"
    get:
      tags: [pet]
      summary: Find a pet
      parameters:
        - { name: fields, in: query, type: array, collectionFormat: multi, items: { type: string, enum: [name] } }
    put:
      tags: [pet]
      summary: Change a pet
      parameters:
        - { name: body, in: body, schema: { $ref: "#/definitions/Pet" } }
  /photos:
    post:
      summary: Upload
      security: [{ login: [write] }]
      consumes: [multipart/form-data]
      parameters:
        - { name: title, in: formData, type: string }
        - { name: file, in: formData, type: file }
parameters:
  petId: { name: petId, in: path, required: true, type: integer }
definitions:
  Pet: { type: object, properties: { name: { type: string, example: Rex }, age: { type: integer } } }
securityDefinitions:
  key: { type: apiKey, name: api_key, in: header }
  login: { type: oauth2, flow: accessCode, authorizationUrl: https://pets.io/a, tokenUrl: https://pets.io/t }
"##;

#[test]
fn every_format_gives_the_same_collection() {
    let yaml = import::read(PETS_YAML).unwrap();
    let json: Value = import::yaml(PETS_YAML).unwrap();
    assert_eq!(import(&json), yaml);
    assert_eq!(import::read(PETS_SWAGGER).unwrap(), yaml);
    assert_eq!(requests(&yaml.bundle.items).len(), 3);
}

#[test]
fn swagger_forms_and_servers_are_converted() {
    let swagger = |more: Value| {
        let mut api = json!({ "swagger": "2.0", "paths": { "/x": { "post": { "parameters": [
            { "name": "a", "in": "formData", "type": "string", "default": "1" },
            { "name": "b", "in": "query", "type": "array", "required": true,
              "x-example": ["p", "q"] },
        ] } } } });
        if let (Value::Object(api), Value::Object(more)) = (&mut api, more) {
            api.extend(more);
        }
        import(&api)
    };
    let converted = swagger(json!({ "host": "a.io", "schemes": ["http"], "basePath": "v1/" }));
    let request = only(&converted);
    let fields = vec![off("a", "1")];
    assert_eq!(request.body, Body::Form { fields });
    assert_eq!(request.params, [KeyValue::new("b", "p,q")]);
    assert_eq!(settings(&converted).variables[0].value, "http://a.io/v1");
    let converted = swagger(json!({ "basePath": "/v1" }));
    assert_eq!(settings(&converted).variables[0].value, "/v1");
    assert!(has_note(&converted, "does not name the server"));
}

#[test]
fn other_versions_and_empty_files_are_refused() {
    for (json, expected) in [
        (json!({ "openapi": "4.0.0" }), "has OpenAPI 4.0.0"),
        (json!({ "swagger": "1.2" }), "has Swagger 1.2"),
        (json!({ "openapi": "3.0.0" }), "describes no requests"),
        (
            json!({ "openapi": "3.0.0", "paths": [1] }),
            "describes no requests",
        ),
    ] {
        let error = import::read(&json.to_string()).unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn wrong_types_do_not_crash() {
    let wrong = [
        json!(null),
        json!(1),
        json!("x"),
        json!([1, [2]]),
        json!({ "a": { "b": 1 } }),
    ];
    let keys = [
        "tags",
        "summary",
        "parameters",
        "requestBody",
        "security",
        "servers",
        "callbacks",
    ];
    for value in &wrong {
        for key in keys {
            post(json!({ key: value }));
        }
        for key in [
            "name", "in", "schema", "example", "examples", "content", "style",
        ] {
            let mut parameter = json!({ "name": "a", "in": "query" });
            parameter[key] = value.clone();
            post(json!({ "parameters": [parameter] }));
        }
        for key in [
            "type",
            "properties",
            "items",
            "allOf",
            "oneOf",
            "enum",
            "format",
            "minimum",
            "$ref",
        ] {
            example(json!({ key: value }), json!({}));
        }
        for key in [
            "servers",
            "components",
            "security",
            "tags",
            "info",
            "webhooks",
        ] {
            import(&api(
                json!({ "/{": { "get": {} }, "": { "put": {} } }),
                json!({ key: value }),
            ));
        }
    }
}

#[test]
fn secrets_in_examples_do_not_get_into_the_files() {
    let known = format!("ghp_{}hush", "a1B2".repeat(9));
    let converted = import(&api(
        json!({ "/{token}/{x}": { "post": {
            "parameters": [
                { "name": "token", "in": "path", "example": "hush-1" },
                { "name": "x", "in": "path", "example": known },
                { "name": "X-Api-Key", "in": "header", "required": true, "example": "hush-2" },
                { "name": "access_token", "in": "query", "example": "hush-3" },
            ],
            "requestBody": { "content": { "application/x-www-form-urlencoded": { "schema": {
                "properties": { "client_secret": { "example": "hush-4" } }
            } } } },
        } } }),
        json!({}),
    ));
    let dir = tempfile::tempdir().unwrap();
    converted.bundle.create(dir.path()).unwrap();
    let mut folders = vec![dir.path().to_owned()];
    let mut files = 0;
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            files += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(!text.contains("hush"), "{}: {text}", path.display());
        }
    }
    assert!(files >= 2);
}
