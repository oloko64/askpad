//! What belongs to a collection but must not be shared with it: secrets,
//! values taken from responses and the selected environment.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::Path,
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    model::{Request, Variable},
    storage::Store,
    variables::{Scopes, Source},
};

pub const COLLECTION_SCOPE: &str = "collection";

pub type Values = BTreeMap<String, String>;

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = self
            .values
            .iter()
            .map(|(scope, v)| (scope, v.keys().collect::<Vec<_>>()));
        f.debug_struct("State")
            .field("environment", &self.environment)
            .field("names", &names.collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// File name of the selected environment.
    pub environment: Option<String>,
    /// Values by scope and name. They replace the values in the files.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, Values>,
    /// Files that imported requests name. Someone else wrote those requests, so the
    /// user is asked before such a file is sent for the first time.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub unconfirmed_files: BTreeSet<String>,
}

pub fn environment_scope(file: &str) -> String {
    format!("environments/{file}")
}

/// The scope of a request, or the start of the scopes in a folder. The same on every system.
pub fn request_scope(path: &Path) -> String {
    let parts = path.iter().map(|part| part.to_string_lossy());
    let parts: Vec<_> = std::iter::once("requests".into()).chain(parts).collect();
    parts.join("/")
}

/// The secrets of a request or of all requests in a folder, with the rest of
/// their scopes below it.
pub type RequestValues = Vec<(String, Values)>;

/// Where the values of secrets are kept. Names can repeat, for example to switch
/// between two values. The row that is used gets the plain name, like a captured value.
pub(crate) fn secret_keys(variables: &[Variable]) -> Vec<(usize, String)> {
    let secrets = variables.iter().enumerate().filter(|(_, v)| v.secret);
    let mut secrets: Vec<_> = secrets.collect();
    secrets.sort_by_key(|(index, variable)| (!variable.enabled, Reverse(*index)));
    let mut counts = BTreeMap::new();
    let keys = secrets.into_iter().map(|(index, variable)| {
        let name = variable.name.trim();
        let count = counts.entry(name).or_insert(0);
        *count += 1;
        let key = match *count {
            1 => name.to_owned(),
            count => format!("{name}\n{count}"),
        };
        (index, key)
    });
    keys.collect()
}

/// The name of the file that holds the state of a collection.
pub fn file_name(collection: Uuid) -> String {
    format!("collections/{collection}.json")
}

impl State {
    /// The variables of a scope with the values of this computer. Values from responses
    /// are secret, since they are often tokens.
    pub fn apply(&self, scope: &str, variables: &[Variable]) -> Vec<Variable> {
        let (mut variables, captured) = self.load(scope, variables);
        for (name, value) in &captured {
            let mut existing = variables
                .iter_mut()
                .filter(|variable| variable.enabled && variable.name.trim() == name)
                .peekable();
            // An empty secret would count as one that is missing.
            let secret = !value.is_empty();
            if existing.peek().is_none() {
                variables.push(Variable {
                    secret,
                    ..Variable::new(name, value)
                });
            } else {
                existing.for_each(|variable| {
                    variable.value.clone_from(value);
                    variable.secret = secret;
                });
            }
        }
        variables
    }

    /// Everything a request can use, with the most specific scope first.
    pub fn scopes(&self, request: &Request, store: Option<&Store>) -> Scopes {
        let mut scopes = Scopes::default();
        scopes.add(Source::Request, &request.variables);
        let Some(store) = store else { return scopes };
        if let Some(file) = &self.environment
            && let Some(environment) = store.environment(file)
        {
            let variables = self.apply(&environment_scope(file), &environment.variables);
            scopes.add(Source::Environment(environment.name.clone()), &variables);
        }
        let variables = self.apply(COLLECTION_SCOPE, &store.collection().variables);
        scopes.add(Source::Collection, &variables);
        scopes
    }

    /// Keeps a value from a response in the scope that has the name now. New names
    /// go to the environment, or to the collection if none is selected.
    /// Returns the scope for showing it.
    pub fn capture(
        &mut self,
        store: &Store,
        environment: Option<&str>,
        name: &str,
        value: String,
    ) -> Source {
        let has = |state: &Self, scope: &str, variables: &[Variable]| {
            let is_same = |v: &Variable| v.enabled && v.name.trim() == name;
            state
                .values
                .get(scope)
                .is_some_and(|v| v.contains_key(name))
                || variables.iter().any(is_same)
        };
        let is_in_collection = has(self, COLLECTION_SCOPE, &store.collection().variables);
        let environment = environment
            .and_then(|file| Some((environment_scope(file), store.environment(file)?)))
            .filter(|(scope, environment)| {
                has(self, scope, &environment.variables) || !is_in_collection
            });
        let (scope, source) = match environment {
            Some((scope, environment)) => (scope, Source::Environment(environment.name.clone())),
            None => (COLLECTION_SCOPE.to_owned(), Source::Collection),
        };
        let values = self.values.entry(scope).or_default();
        values.insert(name.to_owned(), value);
        source
    }

    /// Takes the value of a variable out of `variables`, which go to a file, and keeps
    /// it here. Changes nothing and returns false if the name is not unique.
    pub fn keep_secret(&mut self, scope: &str, variables: &mut [Variable], name: &str) -> bool {
        let name = name.trim();
        let mut same = variables.iter_mut().filter(|v| v.name.trim() == name);
        let (Some(variable), None) = (same.next(), same.next()) else {
            return false;
        };
        variable.secret = true;
        let value = std::mem::take(&mut variable.value);
        if !value.is_empty() {
            let values = self.values.entry(scope.to_owned()).or_default();
            values.insert(name.to_owned(), value);
        }
        true
    }

    /// Splits edited variables into what goes to the file and what stays here.
    /// `captured` are the values that replace others only on this computer.
    pub fn store(
        &mut self,
        scope: &str,
        variables: &[Variable],
        captured: &Values,
    ) -> Vec<Variable> {
        let mut values = captured.clone();
        let mut public = variables.to_vec();
        for (index, key) in secret_keys(variables) {
            let value = std::mem::take(&mut public[index].value);
            if value.is_empty() {
                values.remove(&key);
            } else {
                values.insert(key, value);
            }
        }
        if values.is_empty() {
            self.values.remove(scope);
        } else {
            self.values.insert(scope.to_owned(), values);
        }
        public
    }

    /// The opposite of [`State::store`].
    pub fn load(&self, scope: &str, variables: &[Variable]) -> (Vec<Variable>, Values) {
        let mut captured = self.values.get(scope).cloned().unwrap_or_default();
        let mut variables = variables.to_vec();
        for (index, key) in secret_keys(&variables) {
            if let Some(value) = captured.remove(&key) {
                variables[index].value = value;
            }
        }
        (variables, captured)
    }

    /// Keeps the secrets of a request here. Returns what goes to its file.
    pub fn store_request(&mut self, path: &Path, request: &Request) -> Request {
        Request {
            variables: self.store(&request_scope(path), &request.variables, &Values::new()),
            ..request.clone()
        }
    }

    /// The opposite of [`State::store_request`].
    pub fn load_request(&self, path: &Path, request: &Request) -> Request {
        Request {
            variables: self.load(&request_scope(path), &request.variables).0,
            ..request.clone()
        }
    }

    /// The secrets of a request, or of all requests in a folder.
    pub fn request_values(&self, path: &Path) -> RequestValues {
        let start = request_scope(path);
        let values = self.values.iter().filter_map(|(scope, values)| {
            let rest = scope.strip_prefix(&start)?;
            let is_inside = rest.is_empty() || rest.starts_with('/');
            is_inside.then(|| (rest.to_owned(), values.clone()))
        });
        values.collect()
    }

    /// Removes the secrets of a request, or of all requests in a folder.
    pub fn take_request_values(&mut self, path: &Path) -> RequestValues {
        let taken = self.request_values(path);
        let start = request_scope(path);
        for (rest, _) in &taken {
            self.values.remove(&format!("{start}{rest}"));
        }
        taken
    }

    /// Puts secrets at a path and replaces what is left there of an older request.
    pub fn put_request_values(&mut self, path: &Path, values: RequestValues) {
        self.take_request_values(path);
        let start = request_scope(path);
        for (rest, values) in values {
            self.values.insert(format!("{start}{rest}"), values);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Collection, Environment},
        variables::Resolver,
    };

    fn secret(name: &str, value: &str) -> Variable {
        Variable {
            secret: true,
            ..Variable::new(name, value)
        }
    }

    #[test]
    fn secrets_never_reach_the_files() {
        let mut state = State::default();
        let edited = [Variable::new("host", "a.io"), secret("token", "hush")];
        let captured = Values::from([("session".into(), "42".into())]);
        let public = state.store(COLLECTION_SCOPE, &edited, &captured);
        assert!(!serde_json::to_string(&public).unwrap().contains("hush"));

        let (variables, again) = state.load(COLLECTION_SCOPE, &public);
        assert_eq!(variables, edited);
        assert_eq!(again, captured);
        let applied = state.apply(COLLECTION_SCOPE, &public);
        assert_eq!(applied.len(), 3);
        assert_eq!(applied[1].value, "hush");

        // A value that is no longer secret moves to the file.
        let shared = [Variable::new("token", "hush")];
        assert_eq!(
            state.store(COLLECTION_SCOPE, &shared, &Values::new()),
            shared
        );
        assert_eq!(state, State::default());
    }

    #[test]
    fn rows_with_the_same_name_keep_their_own_secrets() {
        let mut state = State::default();
        let off = |value: &str| Variable {
            enabled: false,
            ..secret("token", value)
        };
        let edited = [off("test"), secret("token", "live"), off("old")];
        let public = state.store(COLLECTION_SCOPE, &edited, &Values::new());
        assert!(public.iter().all(|variable| variable.value.is_empty()));
        assert_eq!(state.apply(COLLECTION_SCOPE, &public), edited);

        // A secret that is turned off is not used.
        let edited = [off("test")];
        let public = state.store(COLLECTION_SCOPE, &edited, &Values::new());
        assert_eq!(state.apply(COLLECTION_SCOPE, &public), edited);
    }

    #[test]
    fn secrets_follow_their_requests() {
        let mut state = State::default();
        let request = Request {
            variables: vec![Variable::new("id", "1"), secret("token", "hush")],
            ..Request::default()
        };
        let [old, similar, new] = ["a/login.json", "a-b/login.json", "c/login.json"].map(Path::new);
        for path in [old, similar] {
            let public = state.store_request(path, &request);
            assert_eq!(public, request.without_secrets());
            assert_eq!(state.load_request(path, &public), request);
        }
        let public = request.without_secrets();
        let values = state.take_request_values(Path::new("a"));
        assert_eq!(values.len(), 1);
        assert_eq!(state.load_request(old, &public), public);
        assert_eq!(state.load_request(similar, &public), request);
        state.put_request_values(Path::new("c"), values);
        assert_eq!(state.load_request(new, &public), request);
        state.put_request_values(Path::new("c"), Vec::new());
        assert_eq!(state.load_request(new, &public), public);
    }

    #[test]
    fn a_value_moves_out_of_the_file() {
        let mut state = State::default();
        let mut variables = [Variable::new("a", "1"), Variable::new("key", "hush")];
        assert!(state.keep_secret("collection", &mut variables, " key "));
        assert_eq!(variables[1], secret("key", ""));
        assert_eq!(variables[0], Variable::new("a", "1"));
        assert_eq!(state.apply("collection", &variables)[1].value, "hush");

        let mut twice = [Variable::new("a", "1"), Variable::new("a", "2")];
        assert!(!state.keep_secret("collection", &mut twice, "a"));
        assert_eq!(twice[0].value, "1");
        assert!(!state.keep_secret("collection", &mut [], "a"));
    }

    #[test]
    fn captured_values_go_where_the_name_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::create(dir.path(), &Collection::new("c")).unwrap();
        store
            .update_collection(|c| c.variables = vec![Variable::new("shared", "")])
            .unwrap();
        let mut dev = Environment::new("Dev");
        dev.variables = vec![Variable::new("own", "")];
        let file = store.create_environment(&dev).unwrap();
        let mut state = State::default();
        let environment = Source::Environment("Dev".into());
        for (selected, name, expected) in [
            (Some(file.as_str()), "own", environment.clone()),
            (Some(file.as_str()), "shared", Source::Collection),
            (Some(file.as_str()), "new", environment),
            (None, "own", Source::Collection),
            (Some("gone.json"), "other", Source::Collection),
        ] {
            let source = state.capture(&store, selected, name, "v".into());
            assert_eq!(source, expected, "{name}");
        }
        state.environment = Some(file);
        let scopes = state.scopes(&Request::default(), Some(&store));
        assert!(scopes.info("shared").unwrap().secret);
        assert_eq!(Resolver::new(&scopes).resolve("{{shared}}"), "v");
    }

    #[test]
    fn the_selected_environment_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::create(dir.path(), &Collection::new("c")).unwrap();
        store
            .update_collection(|c| c.variables = vec![Variable::new("host", "default")])
            .unwrap();
        let mut dev = Environment::new("Dev");
        dev.variables = vec![Variable::new("host", "dev"), secret("token", "")];
        let file = store.create_environment(&dev).unwrap();

        let mut state = State::default();
        let mut request = Request::default();
        let value = |state: &State, request: &Request, name| {
            let scopes = state.scopes(request, Some(&store));
            scopes.source(name)?;
            Some(Resolver::new(&scopes).resolve(&format!("{{{{{name}}}}}")))
        };
        assert_eq!(value(&state, &request, "host").as_deref(), Some("default"));
        assert_eq!(value(&state, &request, "token"), None);
        state.environment = Some(file.clone());
        let scope = environment_scope(&file);
        state
            .values
            .insert(scope, [("token".into(), "t".into())].into());
        assert_eq!(value(&state, &request, "host").as_deref(), Some("dev"));
        assert_eq!(value(&state, &request, "token").as_deref(), Some("t"));
        request.variables = vec![Variable::new("host", "mine")];
        assert_eq!(value(&state, &request, "host").as_deref(), Some("mine"));
        // An environment that was deleted is ignored.
        state.environment = Some("gone.json".into());
        assert_eq!(
            value(&state, &Request::default(), "host").as_deref(),
            Some("default")
        );
    }
}
