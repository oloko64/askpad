//! Reads descriptions of an API: `OpenAPI` 3, and Swagger 2.0 after a conversion.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value};
use url::Url;

use super::common::{Notes, as_text, is_set, list, text};
use crate::{
    bundle::{Bundle, Converted, Item, Settings, or_untitled},
    model::{
        ApiKeyPlacement, Auth, Body, Environment, Grant, KeyValue, OAuth2, Part, PartValue,
        Request, Variable,
    },
    sync::leaks::{has_known_key, is_secret_name},
    url::split_query,
};

mod example;
mod swagger;

const BASE_URL: &str = "baseUrl";
const METHODS: [&str; 9] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
];
/// The standard describes these in other places.
const OTHER_HEADERS: [&str; 3] = ["accept", "content-type", "authorization"];
const MAX_NAME_CHARS: usize = 60;

pub fn is_openapi(json: &Value) -> bool {
    !text(json, "openapi").is_empty()
}

pub fn is_swagger(json: &Value) -> bool {
    !text(json, "swagger").is_empty()
}

pub fn read(json: &Value) -> Result<Converted, String> {
    let mut notes = Notes::default();
    let (kind, version) = if is_swagger(json) {
        ("Swagger", text(json, "swagger"))
    } else {
        ("OpenAPI", text(json, "openapi"))
    };
    match (kind, version.split('.').next()) {
        ("Swagger", Some("2")) => {
            let converted = swagger::convert(json, &mut notes);
            read_v3(&converted, notes)
        }
        ("OpenAPI", Some("3")) => read_v3(json, notes),
        _ => Err(format!(
            "askpad can read OpenAPI 3 and Swagger 2.0, but this file has {kind} {version}"
        )),
    }
}

fn read_v3(root: &Value, notes: Notes) -> Result<Converted, String> {
    let title = text(&root["info"], "title");
    let title = or_untitled(&title).to_owned();
    let mut reader = Reader::new(root, title.clone(), notes);
    let operations = reader.operations();
    if operations.is_empty() {
        return Err("The file describes no requests".into());
    }
    reader.read_schemes(&operations);
    let (variables, environments) = reader.servers();
    reader.shared = reader.choose(&root["security"]);
    let items = reader.items(&operations);
    reader.note_extras();

    let mut settings = Settings {
        name: title,
        variables,
        headers: Vec::new(),
        auth: match reader.shared.auth.clone() {
            Auth::None => Auth::Inherit,
            auth => auth,
        },
    };
    let used = reader.schemes.values().filter(|scheme| scheme.is_used);
    settings
        .variables
        .extend(used.flat_map(|scheme| &scheme.variables).map(empty_secret));
    Ok(Converted {
        bundle: Bundle {
            collection: Some(settings),
            environments,
            items,
            ..Bundle::default()
        },
        notes: reader.notes.into_lines(),
    })
}

/// A request with it is not sent before the user enters a value.
fn empty_secret(name: &String) -> Variable {
    Variable {
        secret: true,
        ..Variable::new(name, "")
    }
}

struct Operation<'a> {
    path: &'a str,
    method: &'a str,
    /// The settings that all methods of the path share.
    shared: &'a Value,
    json: &'a Value,
}

struct Scheme {
    /// Or why askpad cannot use it.
    auth: Result<Auth, String>,
    variables: Vec<String>,
    is_used: bool,
}

/// The auth of a request. `Auth` holds only one, so others that are needed at the same
/// time are rows.
#[derive(Clone)]
struct Chosen {
    auth: Auth,
    others: Vec<(ApiKeyPlacement, KeyValue)>,
}

impl Default for Chosen {
    fn default() -> Self {
        Self {
            auth: Auth::None,
            others: Vec::new(),
        }
    }
}

struct Reader<'a> {
    root: &'a Value,
    title: String,
    notes: Notes,
    /// What is read at the moment, for the notes.
    place: String,
    /// The names of the variables of the collection.
    names: HashSet<String>,
    server_names: BTreeMap<String, String>,
    schemes: BTreeMap<&'a str, Scheme>,
    /// The auth of the collection.
    shared: Chosen,
    budget: example::Budget,
}

impl<'a> Reader<'a> {
    fn new(root: &'a Value, title: String, notes: Notes) -> Self {
        Self {
            root,
            place: title.clone(),
            title,
            notes,
            names: HashSet::from([BASE_URL.to_owned()]),
            server_names: BTreeMap::new(),
            schemes: BTreeMap::new(),
            shared: Chosen::default(),
            budget: example::Budget::default(),
        }
    }

    fn note(&mut self, what: impl Into<String>) {
        self.notes.add(what, &self.place);
    }

    /// Where a reference leads to. Nothing outside of the file is ever loaded.
    fn follow(&mut self, value: &'a Value) -> &'a Value {
        follow(self.root, value).unwrap_or_else(|problem| {
            self.note(problem);
            &Value::Null
        })
    }

    fn operations(&mut self) -> Vec<Operation<'a>> {
        let mut operations = Vec::new();
        for (path, shared) in fields(&self.root["paths"]) {
            path.clone_into(&mut self.place);
            let shared = self.follow(shared);
            if !fields(&shared["additionalOperations"]).is_empty() {
                self.note("Requests with an own method");
            }
            for (method, json) in fields(shared) {
                if METHODS.contains(&method.as_str()) && json.is_object() {
                    operations.push(Operation {
                        path,
                        method,
                        shared,
                        json,
                    });
                }
            }
        }
        self.place.clone_from(&self.title);
        operations
    }

    fn note_extras(&mut self) {
        self.place.clone_from(&self.title);
        self.note("Descriptions and the expected responses");
        if !fields(&self.root["webhooks"]).is_empty() {
            self.note("Webhooks");
        }
        if self.budget.is_exceeded {
            self.note("Parts of examples that are very large");
        }
    }

    /// One folder for each tag, in the order of the list of tags.
    fn items(&mut self, operations: &[Operation<'a>]) -> Vec<Item> {
        let mut folders: Vec<(String, Vec<Item>)> = list(&self.root["tags"])
            .iter()
            .map(|tag| (text(tag, "name"), Vec::new()))
            .collect();
        let mut positions: BTreeMap<String, usize> = BTreeMap::new();
        for (index, (name, _)) in folders.iter().enumerate() {
            positions.entry(name.clone()).or_insert(index);
        }
        let mut loose = Vec::new();
        for operation in operations {
            let tag = list(&operation.json["tags"]).first().map(as_text);
            let tag = tag.filter(|tag| !tag.trim().is_empty());
            let request = self.request(operation, tag.as_deref());
            let request = Item::Request(Box::new(request));
            let Some(tag) = tag else {
                loose.push(request);
                continue;
            };
            let index = *positions.entry(tag).or_insert_with_key(|tag| {
                folders.push((tag.clone(), Vec::new()));
                folders.len() - 1
            });
            folders[index].1.push(request);
        }
        let folders = folders.into_iter().filter(|(_, items)| !items.is_empty());
        let folders = folders.map(|(name, items)| Item::Folder {
            name,
            headers: Vec::new(),
            auth: Auth::Inherit,
            items,
        });
        folders.chain(loose).collect()
    }

    fn request(&mut self, operation: &Operation<'a>, tag: Option<&str>) -> Request {
        let json = operation.json;
        let method = operation.method.to_uppercase();
        let name = [text(json, "summary"), text(json, "operationId")]
            .into_iter()
            .find(|name| !name.trim().is_empty())
            .unwrap_or_else(|| format!("{method} {}", operation.path));
        self.place = tag.map_or_else(|| name.clone(), |tag| format!("{tag}/{name}"));
        if !fields(&json["callbacks"]).is_empty() {
            self.note("Callbacks");
        }
        let mut request = Request {
            name,
            method,
            ..Request::default()
        };
        self.own_server(operation, &mut request);
        let parameters = self.parameters(operation);
        self.address(operation.path, &parameters, &mut request);

        let mut cookies = [Vec::new(), Vec::new()];
        for parameter in parameters {
            let name = text(parameter, "name");
            let is_required = is_set(parameter, "required");
            match &*text(parameter, "in") {
                "path" => {}
                "query" => {
                    let rows = self.rows(parameter, &name, &mut request.variables);
                    request.params.extend(rows.into_iter().map(|row| KeyValue {
                        enabled: is_required,
                        ..row
                    }));
                }
                "header" if OTHER_HEADERS.contains(&&*name.to_lowercase()) => {}
                "header" => {
                    let value = self.joined(parameter, &name, &mut request.variables);
                    request.headers.push(KeyValue {
                        enabled: is_required,
                        ..KeyValue::new(name, value)
                    });
                }
                "cookie" => {
                    let value = self.joined(parameter, &name, &mut request.variables);
                    cookies[usize::from(!is_required)].push(format!("{name}={value}"));
                }
                other => self.note(format!("Parameters of the kind \"{other}\"")),
            }
        }
        self.body(json, &mut request);

        let chosen = match json.get("security") {
            Some(security) => self.choose(security),
            None => self.shared.clone(),
        };
        if chosen.auth != self.shared.auth {
            request.auth = chosen.auth;
        }
        for (placement, row) in chosen.others {
            match placement {
                ApiKeyPlacement::Query => request.params.push(row),
                ApiKeyPlacement::Header if row.name == "Cookie" => cookies[0].push(row.value),
                ApiKeyPlacement::Header => request.headers.push(row),
            }
        }
        for (cookies, enabled) in cookies.into_iter().zip([true, false]) {
            if !cookies.is_empty() {
                request.headers.push(KeyValue {
                    enabled,
                    ..KeyValue::new("Cookie", cookies.join("; "))
                });
            }
        }
        request
    }

    /// Those of the path, unless the operation replaces them.
    fn parameters(&mut self, operation: &Operation<'a>) -> Vec<&'a Value> {
        let mut parameters: Vec<&Value> = Vec::new();
        let mut positions = BTreeMap::new();
        for source in [operation.shared, operation.json] {
            for parameter in list(&source["parameters"]) {
                let parameter = self.follow(parameter);
                let name = text(parameter, "name");
                if name.is_empty() {
                    continue;
                }
                let index = *positions
                    .entry((name, text(parameter, "in")))
                    .or_insert(parameters.len());
                if index == parameters.len() {
                    parameters.push(parameter);
                } else {
                    parameters[index] = parameter;
                }
            }
        }
        parameters
    }

    /// `/users/{id}` becomes `{{baseUrl}}/users/{{id}}`.
    fn address(&mut self, path: &str, parameters: &[&'a Value], request: &mut Request) {
        let path = path.split('#').next().unwrap_or_default();
        let (path, params) = split_query(path);
        request.params = params;
        let mut known: BTreeMap<String, String> = BTreeMap::new();
        let path = replace_braces(&path, |original| {
            if let Some(name) = known.get(original) {
                return name.clone();
            }
            let name = self.free_name(original, &request.variables);
            let is_it = |p: &&&Value| p["in"] == "path" && p["name"] == original;
            let parameter = parameters.iter().find(is_it).copied();
            let value = parameter.and_then(|parameter| {
                let value = self.written_for(parameter)?;
                Some(join(&value, ",")).filter(|value| !value.is_empty())
            });
            // Without a value, askpad does not send, and never to a made-up address.
            let value = value.unwrap_or_default();
            request.variables.push(Variable {
                secret: is_secret_name(original) || has_known_key(&value),
                ..Variable::new(&name, value)
            });
            known.insert(original.to_owned(), name.clone());
            name
        });
        let slash = if path.starts_with('/') { "" } else { "/" };
        request.url = format!("{{{{{BASE_URL}}}}}{slash}{path}");
    }

    /// A name for `{{…}}` that nothing else has.
    fn free_name(&self, original: &str, own: &[Variable]) -> String {
        let name = valid_name(original);
        let is_free =
            |name: &String| !self.names.contains(name) && !own.iter().any(|v| v.name == *name);
        let numbered = (2..).map(|number| format!("{name}{number}"));
        let mut names = std::iter::once(name.clone()).chain(numbered);
        names.find(is_free).unwrap_or_default()
    }

    /// The value of a parameter. A secret without an example is a variable without a value.
    fn value_for(
        &mut self,
        parameter: &'a Value,
        name: &str,
        variables: &mut Vec<Variable>,
    ) -> Value {
        if let Some(value) = self.written_for(parameter) {
            return value;
        }
        if is_secret_name(name) {
            return self.missing_secret(name, variables).into();
        }
        let media = fields(&parameter["content"]).iter().next();
        let schema = media.map_or(&parameter["schema"], |(_, media)| &media["schema"]);
        let value = self.build(schema).unwrap_or_default();
        if media.is_some() {
            return value.to_string().into();
        }
        value
    }

    fn missing_secret(&self, name: &str, variables: &mut Vec<Variable>) -> String {
        let name = self.free_name(name, variables);
        variables.push(empty_secret(&name));
        format!("{{{{{name}}}}}")
    }

    /// The value of a parameter that is somewhere in the file.
    fn written_for(&mut self, parameter: &'a Value) -> Option<Value> {
        self.budget.start();
        if let Some(value) = self.written(parameter) {
            return Some(value);
        }
        if let Some((_, media)) = fields(&parameter["content"]).iter().next() {
            let value = self.written(media)?;
            return Some(match value {
                Value::String(_) => value,
                value => value.to_string().into(),
            });
        }
        let schema = &parameter["schema"];
        self.written(schema).or_else(|| {
            let schema = self.follow(schema);
            self.written(schema)
        })
    }

    fn rows(
        &mut self,
        parameter: &'a Value,
        name: &str,
        variables: &mut Vec<Variable>,
    ) -> Vec<KeyValue> {
        let value = self.value_for(parameter, name, variables);
        let style = text(parameter, "style");
        let is_form = matches!(&*style, "" | "form");
        let is_split = parameter["explode"].as_bool().unwrap_or(is_form);
        match &value {
            value if style == "deepObject" => deep_rows(name, value),
            Value::Object(fields) if is_split && !fields.is_empty() => fields
                .iter()
                .map(|(key, value)| KeyValue::new(key, as_text(value)))
                .collect(),
            Value::Array(items) if is_split && !items.is_empty() => items
                .iter()
                .map(|item| KeyValue::new(name, as_text(item)))
                .collect(),
            value => {
                let separator = match &*style {
                    "spaceDelimited" => " ",
                    "pipeDelimited" => "|",
                    _ => ",",
                };
                vec![KeyValue::new(name, join(value, separator))]
            }
        }
    }

    fn joined(
        &mut self,
        parameter: &'a Value,
        name: &str,
        variables: &mut Vec<Variable>,
    ) -> String {
        join(&self.value_for(parameter, name, variables), ",")
    }

    fn body(&mut self, json: &'a Value, request: &mut Request) {
        let content = &self.follow(&json["requestBody"])["content"];
        let mut kinds: Vec<_> = fields(content)
            .iter()
            .map(|(kind, media)| (Kind::of(kind), kind.as_str(), media))
            .collect();
        kinds.sort_by_key(|(kind, ..)| *kind);
        let Some((kind, content_type, media)) = kinds.first().copied() else {
            return;
        };
        if kinds.len() > 1 {
            self.note("Other types of the body");
        }
        self.budget.start();
        request.body = match kind {
            Kind::Json => {
                let essence = essence(content_type);
                if essence != "application/json" && !essence.contains('*') {
                    let header = KeyValue::new("Content-Type", content_type);
                    request.headers.push(header);
                }
                let value = self.written(media);
                let value = value.or_else(|| self.build(&media["schema"]));
                let value = value.filter(|value| !value.is_null());
                if value.is_none() {
                    self.note("The body has no example");
                }
                Body::Json {
                    text: value.map(json_text).unwrap_or_default(),
                }
            }
            Kind::Form => {
                let fields = self.form(media, &mut request.variables);
                let rows = fields.into_iter().flat_map(|field| field.rows(media));
                Body::Form {
                    fields: rows.collect(),
                }
            }
            Kind::Multipart => {
                let fields = self.form(media, &mut request.variables);
                Body::Multipart {
                    parts: fields.into_iter().map(|field| field.part(media)).collect(),
                }
            }
            Kind::Text => {
                let value = self.written(media);
                let value = value.or_else(|| self.written(&media["schema"]));
                let text = match value {
                    Some(Value::String(text)) => text,
                    _ => String::new(),
                };
                if text.is_empty() {
                    self.note("The body has no example");
                }
                Body::Text {
                    text,
                    content_type: content_type.to_owned(),
                }
            }
            Kind::File => Body::File {
                path: String::new(),
                content_type: Some(content_type)
                    .filter(|kind| !kind.contains('*'))
                    .unwrap_or_default()
                    .to_owned(),
            },
        };
    }

    /// Optional fields are off, like optional parameters, unless an example has them.
    fn form(&mut self, media: &'a Value, variables: &mut Vec<Variable>) -> Vec<Field> {
        let example = self.written(media);
        let example = example.or_else(|| self.written(&media["schema"]));
        let mut found = example::Properties::default();
        self.properties(&media["schema"], 0, &mut found);
        if found.all.is_empty() {
            let Some(Value::Object(fields)) = example else {
                return Vec::new();
            };
            let fields = fields.into_iter();
            return fields
                .map(|(name, value)| Field {
                    name,
                    value,
                    is_file: false,
                    enabled: true,
                })
                .collect();
        }
        let mut fields = Vec::new();
        for (name, schema) in found.all {
            let is_file = self.is_file(schema);
            let written = example.as_ref().and_then(|example| example.get(name));
            let enabled = written.is_some() || found.required.contains(&name);
            let value = match written.cloned().or_else(|| self.written(schema)) {
                _ if is_file => Value::Null,
                Some(value) => value,
                None if is_secret_name(name) => self.missing_secret(name, variables).into(),
                None => self.build(schema).unwrap_or_default(),
            };
            fields.push(Field {
                name: name.to_owned(),
                value,
                is_file,
                enabled,
            });
        }
        fields
    }

    /// The variables of the collection, and an environment for each server after the first.
    fn servers(&mut self) -> (Vec<Variable>, Vec<Environment>) {
        let servers = list(&self.root["servers"]);
        let first = self.server(servers.first().unwrap_or(&Value::Null));
        let mut environments: Vec<Environment> = Vec::new();
        for server in servers.iter().skip(1) {
            let variables = self.server(server);
            let description = text(server, "description");
            let name = description.trim().lines().next().unwrap_or_default();
            let name = if name.is_empty() {
                let url = text(server, "url");
                let url = url.split_once("://").map_or(&*url, |(_, rest)| rest);
                url.split('/')
                    .find(|part| !part.is_empty())
                    .map(str::to_owned)
            } else {
                Some(name.chars().take(MAX_NAME_CHARS).collect())
            };
            environments.push(Environment {
                variables,
                ..Environment::new(or_untitled(&name.unwrap_or_default()))
            });
        }
        (first, environments)
    }

    /// The address of a server without the slash at its end, and its variables.
    fn server(&mut self, json: &'a Value) -> Vec<Variable> {
        let url = text(json, "url");
        let url = url.trim().trim_end_matches('/');
        if !has_host(url) {
            self.note(format!(
                "The file does not name the server. Add it to the variable {BASE_URL}"
            ));
        }
        let mut variables = Vec::new();
        let url = replace_braces(url, |original| {
            let name = match self.server_names.get(original) {
                Some(name) => name.clone(),
                None => self.free_name(original, &[]),
            };
            self.server_names.insert(original.to_owned(), name.clone());
            self.names.insert(name.clone());
            if !variables.iter().any(|v: &Variable| v.name == name) {
                let value = text(&json["variables"][original], "default");
                variables.push(Variable::new(&name, value));
            }
            name
        });
        let url = if url.starts_with("//") {
            format!("https:{url}")
        } else {
            url
        };
        variables.insert(0, Variable::new(BASE_URL, url));
        variables
    }

    /// An operation or a path can be on another server than the rest.
    fn own_server(&mut self, operation: &Operation<'a>, request: &mut Request) {
        let own = [operation.json, operation.shared]
            .into_iter()
            .find_map(|json| list(&json["servers"]).first());
        if let Some(server) = own {
            request.variables = self.server(server);
        }
    }

    fn read_schemes(&mut self, operations: &[Operation<'a>]) {
        let mut scopes: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        let own = operations
            .iter()
            .map(|operation| &operation.json["security"]);
        for security in own.chain([&self.root["security"]]) {
            for (name, needed) in list(security).iter().flat_map(fields) {
                let all = scopes.entry(name).or_default();
                for scope in list(needed).iter().map(as_text) {
                    if !all.contains(&scope) {
                        all.push(scope);
                    }
                }
            }
        }
        for (key, json) in fields(&self.root["components"]["securitySchemes"]) {
            let json = self.follow(json);
            let scopes = scopes.remove(key.as_str()).unwrap_or_default();
            let mut variables = Vec::new();
            let auth = self.scheme(json, &scopes.join(" "), &mut variables);
            self.schemes.insert(
                key,
                Scheme {
                    auth,
                    variables,
                    is_used: false,
                },
            );
        }
    }

    fn scheme(
        &mut self,
        json: &'a Value,
        scopes: &str,
        variables: &mut Vec<String>,
    ) -> Result<Auth, String> {
        let server = text(&self.root["servers"][0], "url");
        let mut variable = |name: &str| {
            let name = self.free_name(name, &[]);
            self.names.insert(name.clone());
            variables.push(name.clone());
            format!("{{{{{name}}}}}")
        };
        let kind = text(json, "type");
        match &*kind {
            "http" => match &*text(json, "scheme").to_lowercase() {
                "bearer" => Ok(Auth::Bearer {
                    token: variable("token"),
                }),
                "basic" => Ok(Auth::Basic {
                    username: variable("username"),
                    password: variable("password"),
                }),
                other => Err(format!("Auth of the type {other}")),
            },
            "apiKey" => {
                let (name, value) = (text(json, "name"), variable("apiKey"));
                let (name, value, placement) = match &*text(json, "in") {
                    "query" => (name, value, ApiKeyPlacement::Query),
                    "cookie" => {
                        let value = format!("{name}={value}");
                        ("Cookie".into(), value, ApiKeyPlacement::Header)
                    }
                    _ => (name, value, ApiKeyPlacement::Header),
                };
                Ok(Auth::ApiKey {
                    name,
                    value,
                    placement,
                })
            }
            "oauth2" => {
                let flows = fields(&json["flows"]);
                let known = flows.iter().find_map(|(name, flow)| match name.as_str() {
                    "clientCredentials" => Some((Grant::ClientCredentials, flow)),
                    "authorizationCode" => Some((Grant::AuthorizationCode, flow)),
                    _ => None,
                });
                let Some((grant, flow)) = known else {
                    let name = flows.keys().next().map_or("?", String::as_str);
                    return Err(format!("OAuth 2 with the grant {name}"));
                };
                Ok(Auth::OAuth2(Box::new(OAuth2 {
                    grant,
                    token_url: absolute(&server, &text(flow, "tokenUrl")),
                    authorization_url: absolute(&server, &text(flow, "authorizationUrl")),
                    client_id: variable("clientId"),
                    // Apps on a computer often have none.
                    client_secret: match grant {
                        Grant::ClientCredentials => variable("clientSecret"),
                        Grant::AuthorizationCode => String::new(),
                    },
                    scope: scopes.to_owned(),
                    ..OAuth2::default()
                })))
            }
            "mutualTLS" => Err("Client certificates".into()),
            "" => Err("Auth that the file does not describe".into()),
            other => Err(format!("Auth of the type {other}")),
        }
    }

    /// The first of the alternatives that askpad supports.
    fn choose(&mut self, security: &'a Value) -> Chosen {
        let mut problem = None;
        for entry in list(security) {
            let keys: Vec<_> = fields(entry).keys().map(String::as_str).collect();
            if keys.is_empty() {
                continue;
            }
            let unknown = || "Auth that the file does not describe".to_owned();
            let auths: Result<Vec<_>, _> = keys
                .iter()
                .map(|key| {
                    let scheme = self.schemes.get(key).ok_or_else(unknown)?;
                    scheme.auth.clone()
                })
                .collect();
            let auths = match auths {
                Ok(auths) => auths,
                Err(error) => {
                    problem.get_or_insert(error);
                    continue;
                }
            };
            for key in &keys {
                if let Some(scheme) = self.schemes.get_mut(key) {
                    scheme.is_used = true;
                }
            }
            return self.combine(auths);
        }
        if let Some(problem) = problem {
            self.note(problem);
        }
        Chosen::default()
    }

    fn combine(&mut self, mut auths: Vec<Auth>) -> Chosen {
        // Only an API key can also be a row.
        let is_key = |auth: &Auth| matches!(auth, Auth::ApiKey { .. });
        let main = auths.iter().position(|auth| !is_key(auth)).unwrap_or(0);
        let auth = auths.remove(main);
        if let Auth::OAuth2(settings) = &auth
            && settings.scope.contains(' ')
        {
            self.notes.add(
                "OAuth 2 asks for the scopes of all requests. Remove those that you do not have",
                &self.title,
            );
        }
        let mut others = Vec::new();
        for other in auths {
            match other {
                Auth::ApiKey {
                    name,
                    value,
                    placement,
                } => others.push((placement, KeyValue::new(name, value))),
                _ => self.note("A second kind of auth in the same request"),
            }
        }
        Chosen { auth, others }
    }
}

/// Addresses for tokens can be relative to the server.
fn absolute(server: &str, address: &str) -> String {
    let joined = Url::parse(server).and_then(|server| server.join(address));
    match joined {
        Ok(url) if !address.is_empty() && Url::parse(address).is_err() => url.into(),
        _ => address.to_owned(),
    }
}

struct Field {
    name: String,
    value: Value,
    is_file: bool,
    enabled: bool,
}

impl Field {
    fn rows(self, media: &Value) -> Vec<KeyValue> {
        let is_deep = media["encoding"][&self.name]["style"] == "deepObject";
        let rows = match &self.value {
            value if is_deep => deep_rows(&self.name, value),
            Value::Array(items) => {
                let items = items.iter().map(as_text);
                items.map(|item| KeyValue::new(&self.name, item)).collect()
            }
            value => vec![KeyValue::new(&self.name, as_text(value))],
        };
        let rows = rows.into_iter().map(|row| KeyValue {
            enabled: self.enabled,
            ..row
        });
        rows.collect()
    }

    fn part(self, media: &Value) -> Part {
        let content_type = text(&media["encoding"][&self.name], "contentType");
        Part {
            value: if self.is_file {
                PartValue::File(String::new())
            } else {
                PartValue::Text(as_text(&self.value))
            },
            name: self.name,
            // Several are alternatives, and a file has its own.
            content_type: Some(content_type)
                .filter(|kind| !kind.contains([',', '*']))
                .unwrap_or_default(),
            enabled: self.enabled,
        }
    }
}

/// The order is the one in which they are chosen.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Json,
    Form,
    Multipart,
    Text,
    File,
}

impl Kind {
    fn of(content_type: &str) -> Self {
        let essence = essence(content_type);
        match &*essence {
            "application/json" | "*/*" | "application/*" => Self::Json,
            "application/x-www-form-urlencoded" => Self::Form,
            "multipart/form-data" => Self::Multipart,
            "application/xml"
            | "application/yaml"
            | "application/x-yaml"
            | "application/graphql"
            | "application/javascript"
            | "application/x-ndjson" => Self::Text,
            other if other.ends_with("+json") => Self::Json,
            other if other.starts_with("text/") || other.ends_with("+xml") => Self::Text,
            _ => Self::File,
        }
    }
}

fn essence(content_type: &str) -> String {
    let essence = content_type.split(';').next().unwrap_or_default();
    essence.trim().to_lowercase()
}

/// Some files have the JSON of an example as a text.
fn json_text(value: Value) -> String {
    let value = match &value {
        Value::String(text) => serde_json::from_str(text)
            .ok()
            .filter(|inner: &Value| inner.is_object() || inner.is_array())
            .unwrap_or(value),
        _ => value,
    };
    serde_json::to_string_pretty(&value).unwrap_or_default()
}

fn join(value: &Value, separator: &str) -> String {
    match value {
        Value::Array(items) => {
            let items: Vec<_> = items.iter().map(as_text).collect();
            items.join(separator)
        }
        Value::Object(fields) => {
            let fields = fields.iter();
            let pairs = fields.flat_map(|(key, value)| [key.clone(), as_text(value)]);
            pairs.collect::<Vec<_>>().join(separator)
        }
        value => as_text(value),
    }
}

/// `{"a": {"b": [1]}}` becomes `name[a][b][0]=1`.
fn deep_rows(name: &str, value: &Value) -> Vec<KeyValue> {
    match value {
        Value::Object(fields) => fields
            .iter()
            .flat_map(|(key, value)| deep_rows(&format!("{name}[{key}]"), value))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .flat_map(|(index, value)| deep_rows(&format!("{name}[{index}]"), value))
            .collect(),
        value => vec![KeyValue::new(name, as_text(value))],
    }
}

/// The fields of an object. Anything else counts as empty.
fn fields(value: &Value) -> &Map<String, Value> {
    static EMPTY: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);
    value.as_object().unwrap_or(&EMPTY)
}

/// Replaces `{name}` with `{{…}}`.
fn replace_braces(text: &str, mut name_for: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, inside)) = rest.split_once('{') {
        let Some((original, after)) = inside.split_once('}') else {
            break;
        };
        out.push_str(before);
        out.push_str("{{");
        out.push_str(&name_for(original));
        out.push_str("}}");
        rest = after;
    }
    out.push_str(rest);
    out
}

fn valid_name(original: &str) -> String {
    let is_allowed = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    let name = original.trim().chars();
    let name: String = name.map(|c| if is_allowed(c) { c } else { '_' }).collect();
    if name.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        name
    } else {
        format!("_{name}")
    }
}

fn has_host(url: &str) -> bool {
    let first = url.split('/').next().unwrap_or_default();
    url.contains("://")
        || url.starts_with("//")
        || !first.starts_with('.') && first.contains(['.', ':', '{'])
}

const MAX_REFERENCES: usize = 32;

fn follow<'a>(root: &'a Value, value: &'a Value) -> Result<&'a Value, &'static str> {
    let mut value = value;
    for _ in 0..MAX_REFERENCES {
        let Some(target) = value["$ref"].as_str() else {
            return Ok(value);
        };
        value = target_of(root, target)?;
    }
    Err("References that lead nowhere")
}

fn target_of<'a>(root: &'a Value, target: &str) -> Result<&'a Value, &'static str> {
    let pointer = target
        .strip_prefix('#')
        .ok_or("References to other files or addresses")?;
    let pointer = percent_encoding::percent_decode_str(pointer).decode_utf8_lossy();
    root.pointer(&pointer).ok_or("References that lead nowhere")
}

#[cfg(test)]
mod tests;
