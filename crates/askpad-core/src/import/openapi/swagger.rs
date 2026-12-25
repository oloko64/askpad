//! Brings Swagger 2.0 into the form of `OpenAPI` 3.

use serde_json::{Map, Value, json};

use super::{METHODS, fields, follow};
use crate::import::common::{Notes, as_text, is_set, list, text};

const FORM: &str = "application/x-www-form-urlencoded";
const MULTIPART: &str = "multipart/form-data";

/// References to `#/definitions` still work, because everything else stays in its place.
pub fn convert(root: &Value, notes: &mut Notes) -> Value {
    let mut paths = Map::new();
    for (path, shared) in fields(&root["paths"]) {
        let shared = resolve(root, shared, path, notes);
        let mut methods = Map::new();
        for (method, operation) in fields(shared) {
            if METHODS.contains(&method.as_str()) && operation.is_object() {
                let operation = self::operation(root, shared, operation, path, notes);
                methods.insert(method.clone(), operation);
            }
        }
        paths.insert(path.clone(), methods.into());
    }
    let schemes = fields(&root["securityDefinitions"]).iter();
    let schemes: Map<_, _> = schemes
        .map(|(name, json)| (name.clone(), scheme(json)))
        .collect();
    let mut converted = fields(root).clone();
    converted.insert("paths".into(), paths.into());
    converted.insert("servers".into(), json!([{ "url": server(root) }]));
    converted.insert("components".into(), json!({ "securitySchemes": schemes }));
    converted.into()
}

fn resolve<'a>(root: &'a Value, value: &'a Value, place: &str, notes: &mut Notes) -> &'a Value {
    follow(root, value).unwrap_or_else(|problem| {
        notes.add(problem, place);
        &Value::Null
    })
}

/// Without a scheme in the file, `https` is the safe one.
fn server(root: &Value) -> String {
    let host = text(root, "host");
    let path = text(root, "basePath");
    if host.is_empty() {
        return path;
    }
    let schemes: Vec<_> = list(&root["schemes"]).iter().map(as_text).collect();
    let has = |name: &str| schemes.iter().any(|scheme| scheme == name);
    let scheme = if has("http") && !has("https") {
        "http"
    } else {
        "https"
    };
    let slash = if path.is_empty() || path.starts_with('/') {
        ""
    } else {
        "/"
    };
    format!("{scheme}://{host}{slash}{path}")
}

fn scheme(json: &Value) -> Value {
    match &*text(json, "type") {
        "basic" => json!({ "type": "http", "scheme": "basic" }),
        "oauth2" => {
            let flow = match &*text(json, "flow") {
                "application" => "clientCredentials".to_owned(),
                "accessCode" => "authorizationCode".to_owned(),
                other => other.to_owned(),
            };
            json!({ "type": "oauth2", "flows": { flow: json } })
        }
        _ => json.clone(),
    }
}

fn operation(root: &Value, shared: &Value, json: &Value, place: &str, notes: &mut Notes) -> Value {
    let mut parameters: Vec<&Value> = Vec::new();
    for source in [shared, json] {
        for parameter in list(&source["parameters"]) {
            let parameter = resolve(root, parameter, place, notes);
            let is_same = |other: &&mut &Value| {
                other["name"] == parameter["name"] && other["in"] == parameter["in"]
            };
            match parameters.iter_mut().find(is_same) {
                Some(known) => *known = parameter,
                None => parameters.push(parameter),
            }
        }
    }
    let kinds = json.get("consumes").unwrap_or(&root["consumes"]);
    let kinds: Vec<_> = list(kinds).iter().map(as_text).collect();
    let mut others = Vec::new();
    let mut form = Vec::new();
    let mut body = Value::Null;
    for parameter in parameters {
        match &*text(parameter, "in") {
            "body" => body = content(parameter, &kinds),
            "formData" => form.push(parameter),
            _ => others.push(self::parameter(parameter)),
        }
    }
    if !form.is_empty() {
        body = form_content(&form, &kinds);
    }
    let mut converted = fields(json).clone();
    converted.insert("parameters".into(), others.into());
    if !body.is_null() {
        converted.insert("requestBody".into(), json!({ "content": body }));
    }
    converted.into()
}

fn content(parameter: &Value, kinds: &[String]) -> Value {
    let default = ["application/json".to_owned()];
    let kinds = if kinds.is_empty() { &default } else { kinds };
    let media = json!({ "schema": parameter["schema"], "example": parameter["x-example"] });
    let kinds = kinds.iter().map(|kind| (kind.clone(), media.clone()));
    kinds.collect::<Map<_, _>>().into()
}

fn form_content(parameters: &[&Value], kinds: &[String]) -> Value {
    let has_file = parameters.iter().any(|p| p["type"] == "file");
    let kind = if has_file || kinds.iter().any(|kind| kind == MULTIPART) {
        MULTIPART
    } else {
        FORM
    };
    let properties: Map<_, _> = parameters
        .iter()
        .map(|parameter| (text(parameter, "name"), schema(parameter)))
        .collect();
    let required = parameters.iter().filter(|p| is_set(p, "required"));
    let required: Vec<_> = required.map(|p| text(p, "name")).collect();
    json!({ kind: { "schema": {
        "type": "object", "properties": properties, "required": required,
    } } })
}

/// The type is next to the name here, not in a schema.
fn schema(parameter: &Value) -> Value {
    if parameter["type"] == "file" {
        return json!({ "type": "string", "format": "binary" });
    }
    let mut schema = fields(parameter).clone();
    if let Some(example) = schema.remove("x-example") {
        schema.insert("example".into(), example);
    }
    schema.into()
}

fn parameter(json: &Value) -> Value {
    let (style, explode) = match &*text(json, "collectionFormat") {
        "multi" => ("form", true),
        "ssv" => ("spaceDelimited", false),
        "pipes" => ("pipeDelimited", false),
        _ => ("form", false),
    };
    json!({
        "name": json["name"],
        "in": json["in"],
        "required": is_set(json, "required"),
        "style": style,
        "explode": explode,
        "schema": schema(json),
    })
}
