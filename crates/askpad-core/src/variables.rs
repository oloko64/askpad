//! Finds `{{variables}}` in text and replaces them with their values.

use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
    ops::Range,
};

use zeroize::Zeroizing;

use crate::{
    built_ins::{self, BUILT_INS},
    model::Variable,
};

/// Stops values that refer to each other so often that the result never ends.
const MAX_REPLACEMENTS: usize = 10_000;
const MAX_LENGTH: usize = 50 * 1024 * 1024;

/// Stands for the value of a secret in a preview. It can be a part of an address.
pub const HIDDEN: &str = "askpadhiddenvalue";
/// What the user sees instead.
const DOTS: &str = "•••";

/// Makes a preview readable for the user.
pub fn with_dots(preview: &str) -> String {
    preview.replace(HIDDEN, DOTS)
}

/// Where a value comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Request,
    Environment(String),
    Collection,
    BuiltIn,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request => f.write_str("request"),
            Self::Environment(name) => write!(f, "environment {name}"),
            Self::Collection => f.write_str("collection"),
            Self::BuiltIn => f.write_str("built in"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    Missing(String),
    /// A secret that has no value on this computer.
    NoValue(String),
    /// A variable that is not secret and has no value. Without it, `DELETE /users/{{id}}`
    /// would go to `/users/`.
    Empty(String),
    /// A secret whose value needs the password first.
    Locked(String),
    /// The names in the order in which they refer to each other.
    Cycle(Vec<String>),
    TooLong,
    /// The body was valid JSON until the values were inserted.
    BrokenJson,
    /// The body is not valid JSON as it was typed. Says why, without any values.
    InvalidJson(String),
    /// A file that was named by an imported request.
    ImportedFile(String),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "{{{{{name}}}}} is not defined"),
            Self::NoValue(name) => write!(f, "The secret {{{{{name}}}}} has no value yet"),
            Self::Empty(name) => write!(f, "The variable {{{{{name}}}}} has no value yet"),
            Self::Locked(name) => {
                write!(
                    f,
                    "The secret {{{{{name}}}}} is locked. Unlock your secrets first"
                )
            }
            Self::Cycle(names) => write!(f, "Variables refer to themselves: {}", names.join(" → ")),
            Self::TooLong => f.write_str("The variables expand to too much text"),
            Self::ImportedFile(path) => {
                write!(f, "This request was imported and sends the file {path}")
            }
            Self::InvalidJson(reason) => write!(f, "The JSON body is not valid. {reason}"),
            Self::BrokenJson => {
                f.write_str("The JSON body is not valid once the values are filled in")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Layer {
    source: Source,
    values: BTreeMap<String, Value>,
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = self.text.as_deref().filter(|_| !self.secret);
        f.debug_tuple("Value")
            .field(&text.unwrap_or("Hidden"))
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Value {
    /// `None` if it is empty.
    text: Option<String>,
    secret: bool,
}

/// The variables that a request can use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scopes {
    layers: Vec<Layer>,
    /// The values of secrets are not known until the password is entered.
    pub is_locked: bool,
}

/// What is known about a name, for showing it to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub source: Source,
    /// With nested variables replaced, and without the values of secrets.
    pub value: String,
    pub secret: bool,
    pub problems: Vec<Problem>,
}

impl Scopes {
    /// Adds variables that are used when no scope added before has the name.
    pub fn add(&mut self, source: Source, variables: &[Variable]) {
        let values = variables
            .iter()
            .filter(|variable| variable.enabled && !variable.name.trim().is_empty())
            .map(|variable| {
                let text = Some(&variable.value).filter(|value| !value.is_empty());
                let value = Value {
                    text: text.cloned(),
                    secret: variable.secret,
                };
                (variable.name.trim().to_owned(), value)
            })
            .collect();
        self.layers.push(Layer { source, values });
    }

    /// The scope that defines a name.
    pub fn source(&self, name: &str) -> Option<&Source> {
        self.find(name).map(|(source, _)| source)
    }

    fn find(&self, name: &str) -> Option<(&Source, &Value)> {
        self.layers
            .iter()
            .find_map(|layer| Some((&layer.source, layer.values.get(name)?)))
    }

    pub fn info(&self, name: &str) -> Option<Info> {
        let Some((source, value)) = self.find(name) else {
            return Some(Info {
                source: Source::BuiltIn,
                value: built_ins::value(name, true)?,
                secret: false,
                problems: Vec::new(),
            });
        };
        let mut resolver = Resolver::preview(self);
        let text = resolver.resolve(&format!("{{{{{name}}}}}"));
        Some(Info {
            source: source.clone(),
            value: if value.text.is_none() && !value.secret {
                String::new()
            } else {
                with_dots(&text)
            },
            secret: value.secret,
            problems: resolver.problems,
        })
    }

    /// All names in alphabetical order, with the built-in ones at the end.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .layers
            .iter()
            .flat_map(|layer| layer.values.keys().cloned())
            .collect();
        names.sort_by_key(|name| name.to_lowercase());
        names.dedup();
        let built_ins = BUILT_INS.map(|(name, _)| name.to_owned());
        let built_ins = built_ins
            .into_iter()
            .filter(|name| self.find(name).is_none());
        names.extend(built_ins.collect::<Vec<_>>());
        names
    }
}

/// A secret variable that was put into a request.
#[derive(Clone, PartialEq, Eq)]
pub struct UsedSecret {
    pub name: String,
    pub source: Source,
    /// `None` if it has no value, so that `{{name}}` stays in the text.
    pub value: Option<Zeroizing<String>>,
}

impl fmt::Debug for UsedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UsedSecret")
            .field("name", &self.name)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// What a [`Resolver`] put into the texts.
#[derive(Default)]
pub struct Trace {
    /// Names and values in the order in which they were used.
    built_ins: VecDeque<(String, String)>,
    pub secrets: Vec<UsedSecret>,
}

impl Trace {
    fn add(&mut self, name: &str, source: &Source, value: Option<&str>) {
        let is_known = |used: &UsedSecret| used.name == name && used.source == *source;
        if !self.secrets.iter().any(is_known) {
            self.secrets.push(UsedSecret {
                name: name.to_owned(),
                source: source.clone(),
                value: value.map(|value| Zeroizing::new(value.to_owned())),
            });
        }
    }
}

/// Replaces variables and collects what went wrong. Text with a problem stays as it is.
pub struct Resolver<'a> {
    scopes: &'a Scopes,
    pub problems: Vec<Problem>,
    replacements: usize,
    mode: Mode,
    hides_secrets: bool,
    /// What was put into the text for each variable in [`Mode::Placeholders`].
    placeholders: Vec<(String, String)>,
    trace: Option<Trace>,
    /// Values of built-in variables that are used again instead of new ones.
    replay: Option<VecDeque<(String, String)>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Values,
    /// Uses the same random values every time, so that a preview stands still.
    Preview,
    /// Puts in text that survives encoding, to be replaced by the variables later.
    Placeholders,
}

impl<'a> Resolver<'a> {
    pub fn new(scopes: &'a Scopes) -> Self {
        Self {
            scopes,
            problems: Vec::new(),
            replacements: 0,
            mode: Mode::Values,
            hides_secrets: false,
            placeholders: Vec::new(),
            trace: None,
            replay: None,
        }
    }

    /// Remembers what it puts in. [`Self::take_trace`] returns it.
    pub fn traced(scopes: &'a Scopes) -> Self {
        Self {
            trace: Some(Trace::default()),
            ..Self::new(scopes)
        }
    }

    pub fn take_trace(&mut self) -> Trace {
        self.trace.take().unwrap_or_default()
    }

    /// Gives the same text as the resolver that `trace` is from, with [`HIDDEN`] in the
    /// place of secrets. The texts must come in the same order.
    pub fn repeat_hidden(scopes: &'a Scopes, trace: &Trace) -> Self {
        Self {
            hides_secrets: true,
            replay: Some(trace.built_ins.clone()),
            ..Self::new(scopes)
        }
    }

    /// Puts [`HIDDEN`] in the place of secrets.
    pub fn preview(scopes: &'a Scopes) -> Self {
        Self {
            mode: Mode::Preview,
            hides_secrets: true,
            ..Self::new(scopes)
        }
    }

    pub fn placeholders(scopes: &'a Scopes) -> Self {
        Self {
            mode: Mode::Placeholders,
            ..Self::new(scopes)
        }
    }

    pub fn take_placeholders(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.placeholders)
    }

    /// Like [`Resolver::resolve`]. Placeholders in a URL depend on their place in it.
    pub fn resolve_url(&mut self, text: &str) -> String {
        if self.mode != Mode::Placeholders {
            return self.resolve(text);
        }
        let text = text.trim();
        let mut out = String::new();
        let mut copied = 0;
        for (range, _) in references(text) {
            out.push_str(&text[copied..range.start]);
            copied = range.end;
            let variable = &text[range.clone()];
            let index = self.placeholders.len();
            let before = &text[..range.start];
            let is_port = before.ends_with(':')
                && !before.split("://").last().unwrap_or_default().contains('/');
            let has_scheme = || {
                let mut values = Resolver::preview(self.scopes);
                values.hides_secrets = false;
                values.resolve(variable).contains("://")
            };
            let placeholder = if is_port {
                format!("{}", 60_000 + index)
            } else if range.start == 0 && has_scheme() {
                let placeholder = format!("https://askpad-variable-{index}-x");
                if range.end == text.len() {
                    // The slash is added when the URL is parsed.
                    let entry = (format!("{placeholder}/"), variable.to_owned());
                    self.placeholders.push(entry);
                }
                placeholder
            } else {
                format!("askpad-variable-{index}-x")
            };
            out.push_str(&placeholder);
            let key = if is_port {
                format!(":{placeholder}")
            } else {
                placeholder
            };
            let original = if is_port {
                format!(":{variable}")
            } else {
                variable.to_owned()
            };
            self.placeholders.push((key, original));
        }
        out.push_str(&text[copied..]);
        out
    }

    /// Digits stay the same in JSON, in headers and when a URL is encoded.
    fn placeholder(&mut self, variable: &str) -> String {
        let placeholder = format!("7203948561{:04}1", self.placeholders.len());
        self.placeholders
            .push((placeholder.clone(), variable.to_owned()));
        placeholder
    }

    pub fn resolve(&mut self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        self.append(text, &mut Vec::new(), &mut out);
        out
    }

    fn append(&mut self, text: &str, open: &mut Vec<String>, out: &mut String) {
        let mut copied = 0;
        for (range, name) in references(text) {
            out.push_str(&text[copied..range.start]);
            copied = range.end;
            if self.mode == Mode::Placeholders {
                let placeholder = self.placeholder(&text[range]);
                out.push_str(&placeholder);
                continue;
            }
            if let Some(problem) = self.append_value(name, open, out) {
                out.push_str(&text[range]);
                if !self.problems.contains(&problem) {
                    self.problems.push(problem);
                }
            }
        }
        out.push_str(&text[copied..]);
    }

    fn built_in(&mut self, name: &str) -> Option<String> {
        if let Some(replay) = &mut self.replay {
            if replay.front().is_some_and(|(used, _)| used == name) {
                return replay.pop_front().map(|(_, value)| value);
            }
            // A new value would not be the one that was sent.
            return built_ins::value(name, true).map(|_| HIDDEN.to_owned());
        }
        let value = built_ins::value(name, self.mode == Mode::Preview)?;
        if let Some(trace) = &mut self.trace {
            let entry = (name.to_owned(), value.clone());
            trace.built_ins.push_back(entry);
        }
        Some(value)
    }

    fn append_value(
        &mut self,
        name: &str,
        open: &mut Vec<String>,
        out: &mut String,
    ) -> Option<Problem> {
        self.replacements += 1;
        if self.replacements > MAX_REPLACEMENTS || out.len() > MAX_LENGTH {
            return Some(Problem::TooLong);
        }
        // An own variable wins, but its value can still use the built-in one.
        let is_own = self.scopes.find(name).is_some() && !open.iter().any(|other| other == name);
        if !is_own && let Some(value) = self.built_in(name) {
            out.push_str(&value);
            return None;
        }
        if let Some(start) = open.iter().position(|other| other == name) {
            let mut names = open[start..].to_vec();
            names.push(name.to_owned());
            return Some(Problem::Cycle(names));
        }
        let scopes = self.scopes;
        let Some((source, value)) = scopes.find(name) else {
            return Some(Problem::Missing(name.to_owned()));
        };
        let Some(text) = &value.text else {
            let name = name.to_owned();
            if !value.secret {
                return Some(Problem::Empty(name));
            }
            if let Some(trace) = &mut self.trace {
                trace.add(&name, source, None);
            }
            return Some(if scopes.is_locked {
                Problem::Locked(name)
            } else {
                Problem::NoValue(name)
            });
        };
        open.push(name.to_owned());
        if self.hides_secrets && value.secret {
            let mut hidden = String::new();
            self.append(text, open, &mut hidden);
            // The scheme says nothing, but an address is not valid without it.
            let scheme = hidden.split_once("://").map(|(scheme, _)| scheme);
            if let Some(scheme) = scheme
                .filter(|scheme| out.is_empty() && ["http", "https", "ws", "wss"].contains(scheme))
            {
                out.push_str(scheme);
                out.push_str("://");
            }
            out.push_str(HIDDEN);
        } else {
            let start = out.len();
            self.append(text, open, out);
            if let Some(trace) = self.trace.as_mut().filter(|_| value.secret) {
                trace.add(name, source, Some(&out[start..]));
            }
        }
        open.pop();
        None
    }
}

/// The variables in a text: their place, including the braces, and their name.
pub fn references(text: &str) -> Vec<(Range<usize>, &str)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(start) = text[from..].find("{{").map(|at| from + at) {
        let inside = start + 2;
        let Some(end) = text[inside..].find(['{', '}', '\n']).map(|at| inside + at) else {
            break;
        };
        let name = text[inside..end].trim();
        if text[end..].starts_with("}}") && is_name(name) {
            found.push((start..end + 2, name));
            from = end + 2;
        } else {
            // In `{{{a}}`, the variable starts at the second brace.
            from = start + 1;
        }
    }
    found
}

/// Template languages also use double braces, such as `{{#if x}}`. Those are left alone.
fn is_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$'))
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '-' | '.' | ' '))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_has_no_secrets() {
        let secret = |name: &str, value: &str| Variable {
            secret: true,
            ..Variable::new(name, value)
        };
        let mut scopes = Scopes::default();
        let variables = [
            secret("host", "https://hush.io"),
            secret("token", "hush"),
            Variable::new("nested", "a-{{token}}"),
            secret("broken", "{{missing}}"),
        ];
        scopes.add(Source::Request, &variables);
        let mut preview = Resolver::preview(&scopes);
        let text = preview.resolve("{{host}}/x?key={{token}}&n={{nested}}");
        assert_eq!(with_dots(&text), "https://•••/x?key=•••&n=a-•••");
        assert_eq!(scopes.info("nested").unwrap().value, "a-•••");
        assert_eq!(scopes.info("token").unwrap().value, "•••");
        // Problems inside of a secret are still found.
        assert_eq!(scopes.info("broken").unwrap().problems.len(), 1);
        // What is sent does not change.
        let sent = Resolver::new(&scopes).resolve("{{host}}/{{nested}}");
        assert_eq!(sent, "https://hush.io/a-hush");
    }

    fn variables(pairs: &[(&str, &str)]) -> Vec<Variable> {
        pairs.iter().map(|(n, v)| Variable::new(*n, *v)).collect()
    }

    fn scopes() -> Scopes {
        let mut scopes = Scopes::default();
        scopes.add(Source::Request, &variables(&[("id", "7")]));
        scopes.add(
            Source::Environment("dev".into()),
            &variables(&[
                ("id", "env"),
                ("host", "dev.io"),
                ("url", "https://{{host}}"),
            ]),
        );
        scopes.add(
            Source::Collection,
            &variables(&[
                ("host", "prod.io"),
                ("bearer", "abc"),
                ("a", "{{b}}"),
                ("b", "x{{a}}"),
                ("broken", "{{nope}}"),
            ]),
        );
        scopes
    }

    #[test]
    fn replaces_variables() {
        use Problem::{Cycle, Missing};
        let missing = |name: &str| vec![Missing(name.into())];
        let cycle = |names: &[&str]| vec![Cycle(names.iter().map(|n| (*n).into()).collect())];
        for (text, expected, problems) in [
            ("no variables", "no variables", vec![]),
            ("{{id}}", "7", vec![]),
            ("{{url}}/u/{{ id }}?x", "https://dev.io/u/7?x", vec![]),
            ("Bearer {{bearer}}", "Bearer abc", vec![]),
            ("{{x}} {{x}}", "{{x}} {{x}}", missing("x")),
            ("{{broken}}", "{{nope}}", missing("nope")),
            ("{{a}}", "x{{a}}", cycle(&["a", "b", "a"])),
            ("{{ID}}", "{{ID}}", missing("ID")),
            ("{{{id}}}", "{7}", vec![]),
            (
                "{{#if id}}{{/if}} {{}} {{ }} {{id",
                "{{#if id}}{{/if}} {{}} {{ }} {{id",
                vec![],
            ),
            ("ação {{id}} 日本", "ação 7 日本", vec![]),
            (r#"{"a":{"b":{{id}}}}"#, r#"{"a":{"b":7}}"#, vec![]),
        ] {
            let scopes = scopes();
            let mut resolver = Resolver::new(&scopes);
            assert_eq!(resolver.resolve(text), expected, "{text}");
            assert_eq!(resolver.problems, problems, "{text}");
        }
    }

    #[test]
    fn knows_where_a_value_comes_from() {
        let scopes = scopes();
        let info = scopes.info("url").unwrap();
        assert_eq!(info.source.to_string(), "environment dev");
        assert_eq!(info.value, "https://dev.io");
        assert_eq!(scopes.source("id"), Some(&Source::Request));
        assert_eq!(scopes.source("bearer"), Some(&Source::Collection));
        assert_eq!(scopes.info("nope"), None);
        assert_eq!(scopes.info("$uuid").unwrap().source, Source::BuiltIn);
        assert_eq!(scopes.names()[..3], ["a", "b", "bearer"]);
    }

    #[test]
    fn disabled_and_empty_variables() {
        let off = Variable {
            enabled: false,
            ..Variable::new("x", "off")
        };
        let secret = Variable {
            secret: true,
            ..Variable::new("s", "")
        };
        let mut scopes = Scopes::default();
        scopes.add(Source::Request, &[off, secret, Variable::new("e", "")]);
        scopes.add(Source::Collection, &variables(&[("x", "on"), ("s", "no")]));
        let mut resolver = Resolver::new(&scopes);
        assert_eq!(resolver.resolve("{{x}}[{{e}}]{{s}}"), "on[{{e}}]{{s}}");
        let problems = [Problem::Empty("e".into()), Problem::NoValue("s".into())];
        assert_eq!(resolver.problems, problems);
        assert_eq!(
            problems.map(|problem| problem.to_string()),
            [
                "The variable {{e}} has no value yet",
                "The secret {{s}} has no value yet"
            ]
        );
        assert_eq!(scopes.info("e").unwrap().value, "");
    }

    #[test]
    fn built_ins_are_new_every_time() {
        let scopes = Scopes::default();
        let text = Resolver::new(&scopes).resolve("{{$uuid}} {{$uuid}}");
        let (a, b) = text.split_once(' ').unwrap();
        assert!(a.len() == 36 && a != b, "{text}");
        let preview = |text| Resolver::preview(&scopes).resolve(text);
        assert_eq!(preview("{{$uuid}}"), preview("{{$uuid}}"));
    }

    #[test]
    fn own_variables_win_over_built_ins() {
        let own = [
            ("$randomCity", "Atlantis"),
            ("$randomInt", "0{{$randomInt}}"),
        ];
        let mut scopes = Scopes::default();
        scopes.add(Source::Request, &variables(&own));
        let mut resolver = Resolver::new(&scopes);
        assert_eq!(resolver.resolve("{{$randomCity}}"), "Atlantis");
        let number = resolver.resolve("{{$randomInt}}");
        assert!(number.starts_with('0') && number.parse::<u32>().is_ok());
        assert_eq!(resolver.problems, []);
        assert_eq!(scopes.info("$randomCity").unwrap().source, Source::Request);
        let names = scopes.names();
        assert_eq!(names.iter().filter(|n| *n == "$randomCity").count(), 1);
    }

    #[test]
    fn exploding_values_stop() {
        let mut list = variables(&[("v0", "xxxxxxxxxx")]);
        for i in 1..40 {
            let previous = format!("{{{{v{}}}}}", i - 1);
            list.push(Variable::new(format!("v{i}"), previous.repeat(10)));
        }
        let mut scopes = Scopes::default();
        scopes.add(Source::Collection, &list);
        let mut resolver = Resolver::new(&scopes);
        assert!(resolver.resolve("{{v39}}").len() < 2_000_000);
        assert_eq!(resolver.problems, [Problem::TooLong]);
    }
}
