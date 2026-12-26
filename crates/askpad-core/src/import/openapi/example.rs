//! Values for the fields of a request: those in the file, or made up from a schema.
//!
//! The file comes from others, and schemas can contain themselves or use each other so often
//! that an example grows without end. So everything here has a limit.

use serde_json::{Map, Value};

use super::{Reader, fields, target_of};
use crate::import::common::{is_set, list, text};

/// How many bytes one example can have, and all of them together. Every step counts too, so
/// this also limits the time.
const MAX_EXAMPLE: usize = 256 * 1024;
const MAX_TOTAL: usize = 64 * 1024 * 1024;
const STEP: usize = 32;
const MAX_DEPTH: usize = 24;

/// The fields of a form.
#[derive(Default)]
pub struct Properties<'a> {
    pub all: Vec<(&'a str, &'a Value)>,
    pub required: Vec<&'a str>,
}

pub struct Budget {
    left: usize,
    total: usize,
    pub is_exceeded: bool,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            left: 0,
            total: MAX_TOTAL,
            is_exceeded: false,
        }
    }
}

impl Budget {
    /// Before each example.
    pub fn start(&mut self) {
        self.left = MAX_EXAMPLE;
    }

    fn spend(&mut self, bytes: usize) -> bool {
        let bytes = bytes.saturating_add(STEP);
        if bytes > self.left || bytes > self.total {
            self.is_exceeded = true;
            self.left = 0;
            return false;
        }
        self.left -= bytes;
        self.total -= bytes;
        true
    }

    fn spend_value(&mut self, value: &Value) -> bool {
        match value {
            Value::Array(items) => self.spend(0) && items.iter().all(|item| self.spend_value(item)),
            Value::Object(fields) => {
                self.spend(0)
                    && fields
                        .iter()
                        .all(|(key, value)| self.spend(key.len()) && self.spend_value(value))
            }
            Value::String(text) => self.spend(text.len()),
            _ => self.spend(0),
        }
    }
}

impl<'a> Reader<'a> {
    /// The value that the file has for a parameter, a type of the body or a schema.
    pub(super) fn written(&mut self, json: &'a Value) -> Option<Value> {
        let example = Some(&json["example"]).filter(|value| !value.is_null());
        let example = example.or_else(|| match &json["examples"] {
            Value::Array(examples) => examples.first(),
            Value::Object(examples) => {
                let example = self.follow(examples.values().next()?);
                if example.get("externalValue").is_some() {
                    self.note("Examples in other files");
                }
                example.get("value")
            }
            _ => None,
        });
        let example = example.filter(|value| !value.is_null());
        let value = example
            .or_else(|| json.get("const"))
            .or_else(|| Some(&json["default"]).filter(|value| !value.is_null()))
            .or_else(|| list(&json["enum"]).iter().find(|value| !value.is_null()))?;
        self.budget.spend_value(value).then(|| value.clone())
    }

    /// A value for a schema. `None` if there is none that ends.
    pub(super) fn build(&mut self, schema: &'a Value) -> Option<Value> {
        self.build_inside(schema, &mut Vec::new(), 0)
    }

    fn build_inside(
        &mut self,
        schema: &'a Value,
        open: &mut Vec<&'a str>,
        depth: usize,
    ) -> Option<Value> {
        if depth > MAX_DEPTH {
            self.budget.is_exceeded = true;
            return None;
        }
        if !self.budget.spend(0) {
            return None;
        }
        if let Some(value) = self.written(schema) {
            return Some(value);
        }
        if let Some(name) = schema["$ref"].as_str() {
            if open.contains(&name) {
                return None;
            }
            let target = match target_of(self.root, name) {
                Ok(target) => target,
                Err(problem) => {
                    self.note(problem);
                    return None;
                }
            };
            open.push(name);
            let value = self.build_inside(target, open, depth + 1);
            open.pop();
            return value;
        }
        let mut result = None;
        for part in list(&schema["allOf"]) {
            let part = self.build_inside(part, open, depth + 1);
            merge(&mut result, part);
        }
        let is_choice = ["oneOf", "anyOf"].iter().any(|key| schema[*key].is_array());
        let own = self.build_type(schema, open, depth);
        if !own.is_null() || (result.is_none() && !is_choice) {
            merge(&mut result, Some(own));
        }
        for key in ["oneOf", "anyOf"] {
            if !matches!(result, None | Some(Value::Null | Value::Object(_))) {
                break;
            }
            for option in list(&schema[key]) {
                let value = self.build_inside(option, open, depth + 1);
                if value.as_ref().is_some_and(|value| !value.is_null()) {
                    merge(&mut result, value);
                    break;
                }
            }
        }
        result
    }

    /// From the type and the fields. `null` if the schema does not say.
    fn build_type(&mut self, schema: &'a Value, open: &mut Vec<&'a str>, depth: usize) -> Value {
        match kind_of(schema) {
            "object" => {
                let mut object = Map::new();
                for (name, property) in fields(&schema["properties"]) {
                    if self.is_read_only(property) {
                        continue;
                    }
                    if !self.budget.spend(name.len()) {
                        break;
                    }
                    if let Some(value) = self.build_inside(property, open, depth + 1) {
                        object.insert(name.clone(), value);
                    }
                }
                let others = &schema["additionalProperties"];
                if object.is_empty()
                    && !fields(others).is_empty()
                    && let Some(value) = self.build_inside(others, open, depth + 1)
                {
                    object.insert("key".into(), value);
                }
                object.into()
            }
            "array" => {
                let first = list(&schema["prefixItems"]);
                let items = if first.is_empty() {
                    std::slice::from_ref(&schema["items"])
                } else {
                    first
                };
                let items = items.iter().filter(|item| item.is_object());
                items
                    .filter_map(|item| self.build_inside(item, open, depth + 1))
                    .collect()
            }
            "string" => string(&text(schema, "format")).into(),
            "integer" | "number" => number(schema),
            "boolean" => true.into(),
            _ => Value::Null,
        }
    }

    /// The server sets these, so they are not sent.
    fn is_read_only(&mut self, property: &'a Value) -> bool {
        is_set(property, "readOnly") || is_set(self.follow(property), "readOnly")
    }

    /// The fields of a form, also from the parts of a schema.
    pub(super) fn properties(
        &mut self,
        schema: &'a Value,
        depth: usize,
        found: &mut Properties<'a>,
    ) {
        if depth > MAX_DEPTH || !self.budget.spend(0) {
            return;
        }
        let schema = self.follow(schema);
        let required = list(&schema["required"]).iter().filter_map(Value::as_str);
        found.required.extend(required);
        for part in list(&schema["allOf"]) {
            self.properties(part, depth + 1, found);
        }
        for (name, property) in fields(&schema["properties"]) {
            if !self.budget.spend(name.len()) {
                return;
            }
            if self.is_read_only(property) {
                continue;
            }
            match found.all.iter_mut().find(|(other, _)| other == name) {
                Some(known) => known.1 = property,
                None => found.all.push((name, property)),
            }
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(first) = list(&schema[key]).first() {
                self.properties(first, depth + 1, found);
            }
        }
    }

    pub(super) fn is_file(&mut self, schema: &'a Value) -> bool {
        let schema = self.follow(schema);
        let schema = match kind_of(schema) {
            "array" => self.follow(&schema["items"]),
            _ => schema,
        };
        let is_encoded = schema.get("contentEncoding").is_some();
        text(schema, "format") == "binary"
            || !is_encoded && text(schema, "contentMediaType") == "application/octet-stream"
    }
}

/// Objects are put together. Otherwise, the first value stays.
fn merge(result: &mut Option<Value>, value: Option<Value>) {
    match (result, value) {
        (_, None) => {}
        (Some(Value::Object(fields)), Some(Value::Object(more))) => {
            for (name, value) in more {
                if !value.is_null() || !fields.contains_key(&name) {
                    fields.insert(name, value);
                }
            }
        }
        (result @ (None | Some(Value::Null)), value) => *result = value,
        _ => {}
    }
}

fn kind_of(schema: &Value) -> &str {
    let kind = match &schema["type"] {
        // Version 3.1 writes `[string, "null"]`.
        Value::Array(kinds) => {
            let mut kinds = kinds.iter().filter_map(Value::as_str);
            kinds.find(|kind| *kind != "null")
        }
        kind => kind.as_str(),
    };
    let has = |key| schema.get(key).is_some();
    match kind {
        Some(kind) => kind,
        None if has("properties") || has("additionalProperties") => "object",
        None if has("items") || has("prefixItems") => "array",
        None if has("format") || has("pattern") => "string",
        None => "",
    }
}

fn string(format: &str) -> &'static str {
    match format {
        "date" => "2025-01-31",
        "date-time" => "2025-01-31T12:00:00Z",
        "time" => "12:00:00Z",
        "uuid" => "00000000-0000-0000-0000-000000000000",
        "email" => "user@example.com",
        "uri" | "url" => "https://example.com",
        "hostname" => "example.com",
        "ipv4" => "192.0.2.1",
        "ipv6" => "2001:db8::1",
        "byte" | "binary" => "",
        _ => "string",
    }
}

fn number(schema: &Value) -> Value {
    // Version 3.0 writes `exclusiveMinimum: true`, and 3.1 writes the number there.
    let above = &schema["exclusiveMinimum"];
    let minimum = &schema["minimum"];
    let maximum = &schema["maximum"];
    let next = |value: &Value| {
        value
            .as_i64()
            .and_then(|n| n.checked_add(1))
            .map(Value::from)
    };
    let is_positive = |value: &Value| value.as_f64().is_some_and(|number| number > 0.0);
    let is_negative = |value: &Value| value.as_f64().is_some_and(|number| number < 0.0);
    if above.as_f64().is_some_and(|number| number >= 0.0) {
        return next(above).unwrap_or_else(|| above.clone());
    }
    if above == true && !is_negative(minimum) {
        return next(minimum).unwrap_or_else(|| minimum.clone());
    }
    if is_positive(minimum) {
        return minimum.clone();
    }
    if is_negative(maximum) {
        return maximum.clone();
    }
    0.into()
}
