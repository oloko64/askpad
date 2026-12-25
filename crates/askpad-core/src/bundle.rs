//! A collection, or a part of one, in a single value. Every import and export
//! goes through it.

use std::{collections::BTreeSet, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    model::{
        Auth, Body, Collection, Environment, FORMAT_VERSION, KeyValue, PartValue, Request, Variable,
    },
    state::{COLLECTION_SCOPE, State, Values, environment_scope},
    storage::{Error, Node, Store},
};

/// The end of the name of exported files.
pub const EXTENSION: &str = "askpad.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bundle {
    /// The version of the format. Its name shows which app wrote the file.
    pub askpad: u32,
    /// Missing in an export of a single folder, request or environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<Settings>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<Environment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<Variable>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    #[serde(default)]
    pub auth: Auth,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Item {
    Folder { name: String, items: Vec<Item> },
    Request(Box<Request>),
}

impl Default for Bundle {
    fn default() -> Self {
        Self {
            askpad: FORMAT_VERSION,
            collection: None,
            environments: Vec::new(),
            items: Vec::new(),
        }
    }
}

/// A bundle with a list of what could not be taken over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Converted {
    pub bundle: Bundle,
    pub notes: Vec<String>,
}

impl Bundle {
    /// Collects a whole collection, or one item for a path that is not empty.
    /// Without `with_secrets`, secrets keep only their names.
    pub fn collect(store: &Store, state: &State, path: &Path, with_secrets: bool) -> Converted {
        let mut notes = Vec::new();
        let read = |path: &Path, request: &Request| {
            if with_secrets {
                state.load_request(path, request)
            } else {
                request.without_secrets()
            }
        };
        if !path.as_os_str().is_empty() {
            let node = store.node(path);
            let items = node.and_then(|node| item(node, &read, &mut notes));
            let bundle = Self {
                items: items.into_iter().collect(),
                ..Self::default()
            };
            return Converted { bundle, notes };
        }
        let variables = |scope: &str, variables: &[Variable]| {
            if with_secrets {
                state.load(scope, variables).0
            } else {
                variables.iter().map(Variable::without_secret).collect()
            }
        };
        let collection = store.collection();
        let mut environments = Vec::new();
        for file in store.environments() {
            match &file.environment {
                Ok(environment) => environments.push(Environment {
                    variables: variables(
                        &environment_scope(&file.file),
                        &environment.value.variables,
                    ),
                    ..environment.value.clone()
                }),
                Err(_) => notes.push(format!("{} cannot be read", file.file)),
            }
        }
        let items = store.nodes().iter();
        let bundle = Self {
            collection: Some(Settings {
                name: collection.name.clone(),
                variables: variables(COLLECTION_SCOPE, &collection.variables),
                headers: collection.headers.clone(),
                auth: collection.auth.clone(),
            }),
            environments,
            items: items
                .filter_map(|node| item(node, &read, &mut notes))
                .collect(),
            ..Self::default()
        };
        Converted { bundle, notes }
    }

    /// Creates a new collection inside `parent`.
    pub fn create(self, parent: &Path) -> Result<(Store, State), Error> {
        let settings = self.collection.clone().unwrap_or_default();
        let name = Some(settings.name.trim()).filter(|name| !name.is_empty());
        let mut store = Store::create(parent, &Collection::new(name.unwrap_or("Imported")))?;
        let mut state = State::default();
        match self.fill(&mut store, &mut state, settings) {
            Ok(()) => Ok((store, state)),
            Err(error) => {
                // The folder was created above, so nothing else can be in it.
                let _ = std::fs::remove_dir_all(store.root());
                Err(error)
            }
        }
    }

    fn fill(self, store: &mut Store, state: &mut State, settings: Settings) -> Result<(), Error> {
        let variables = state.store(COLLECTION_SCOPE, &settings.variables, &Values::new());
        store.update_collection(|collection| {
            collection.variables = variables;
            collection.headers = settings.headers;
            collection.auth = settings.auth;
        })?;
        self.add_to(store, state, Path::new(""))
    }

    /// Adds the environments and the items to a collection that exists.
    pub fn add_to(self, store: &mut Store, state: &mut State, folder: &Path) -> Result<(), Error> {
        state.unconfirmed_files.extend(self.files());
        for environment in self.environments {
            let name = or_untitled(&environment.name);
            let empty = Environment {
                variables: environment
                    .variables
                    .iter()
                    .map(Variable::without_secret)
                    .collect(),
                ..Environment::new(name)
            };
            let file = store.create_environment(&empty)?;
            let scope = environment_scope(&file);
            state.store(&scope, &environment.variables, &Values::new());
        }
        let paths = store.add_items(folder, &self.items)?;
        for (path, request) in paths.iter().zip(requests(&self.items)) {
            state.store_request(path, request);
        }
        Ok(())
    }

    pub fn count_requests(&self) -> usize {
        requests(&self.items).len()
    }

    /// Every file that a request would read when it is sent.
    pub fn files(&self) -> BTreeSet<String> {
        requests(&self.items)
            .into_iter()
            .flat_map(files_of)
            .map(str::to_owned)
            .collect()
    }

    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text
    }
}

fn requests(items: &[Item]) -> Vec<&Request> {
    let mut found = Vec::new();
    for item in items {
        match item {
            Item::Request(request) => found.push(request.as_ref()),
            Item::Folder { items, .. } => found.extend(requests(items)),
        }
    }
    found
}

/// The files that the body of a request names.
pub fn files_of(request: &Request) -> Vec<&str> {
    let paths = match &request.body {
        Body::File { path, .. } => vec![path.as_str()],
        Body::Multipart { parts } => parts
            .iter()
            .filter_map(|part| match &part.value {
                PartValue::File(path) => Some(path.as_str()),
                PartValue::Text(_) => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    paths
        .into_iter()
        .filter(|path| !path.trim().is_empty())
        .collect()
}

pub(crate) fn or_untitled(name: &str) -> &str {
    Some(name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or("Untitled")
}

fn item(
    node: &Node,
    read: &impl Fn(&Path, &Request) -> Request,
    notes: &mut Vec<String>,
) -> Option<Item> {
    match node {
        Node::Folder {
            folder, children, ..
        } => Some(Item::Folder {
            name: folder.name.clone(),
            items: children
                .iter()
                .filter_map(|node| item(node, read, notes))
                .collect(),
        }),
        Node::Request { path, request } => {
            if let Ok(request) = request {
                return Some(Item::Request(Box::new(read(path, &request.value))));
            }
            notes.push(format!("{} cannot be read", path.display()));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{import, model::Part};

    fn request(name: &str) -> Item {
        Item::Request(Box::new(Request {
            name: name.into(),
            url: format!("https://a.io/{name}"),
            ..Request::default()
        }))
    }

    fn bundle() -> Bundle {
        let secret = |name: &str, value: &str| Variable {
            secret: true,
            ..Variable::new(name, value)
        };
        let mut dev = Environment::new("Dev");
        dev.variables = vec![Variable::new("host", "a.io"), secret("key", "dev-key")];
        Bundle {
            collection: Some(Settings {
                name: "Payments".into(),
                variables: vec![secret("token", "abc"), Variable::new("x", "1")],
                headers: vec![KeyValue::new("X-Team", "{{x}}")],
                auth: Auth::Bearer {
                    token: "{{token}}".into(),
                },
            }),
            environments: vec![dev],
            items: vec![
                request("z"),
                Item::Folder {
                    name: "Users".into(),
                    items: vec![request("b"), request("a"), request("a")],
                },
                request("c"),
            ],
            ..Bundle::default()
        }
    }

    #[test]
    fn a_collection_survives_a_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let (store, state) = bundle().create(dir.path()).unwrap();
        let all = Path::new("");
        let full = Bundle::collect(&store, &state, all, true);
        assert_eq!(full.bundle, bundle());
        assert_eq!(full.notes, [""; 0]);

        let shared = Bundle::collect(&store, &state, all, false).bundle.to_json();
        assert!(shared.contains("\"token\""));
        assert!(!shared.contains("abc") && !shared.contains("dev-key"));
        for file in ["collection.json", "environments/dev.json"] {
            let text = std::fs::read_to_string(store.root().join(file)).unwrap();
            assert!(!text.contains("abc") && !text.contains("dev-key"), "{file}");
        }

        // A second import gets an identity of its own.
        let copy = import::read(&full.bundle.to_json()).unwrap().bundle;
        let (copy, _) = copy.create(dir.path()).unwrap();
        assert_ne!(copy.id(), store.id());
        assert_ne!(copy.root(), store.root());
    }

    #[test]
    fn secrets_of_requests_stay_out_of_the_files() {
        let with_token = |name: &str, token: &str| {
            let Item::Request(mut request) = request(name) else {
                panic!("no request");
            };
            request.variables = vec![Variable {
                secret: true,
                ..Variable::new("token", token)
            }];
            Item::Request(request)
        };
        let bundle = Bundle {
            collection: Some(Settings {
                name: "Api".into(),
                ..Settings::default()
            }),
            items: vec![
                Item::Folder {
                    name: "Users".into(),
                    items: vec![with_token("a", "hush-1"), with_token("a", "hush-2")],
                },
                with_token("b", "hush-3"),
            ],
            ..Bundle::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let (store, state) = bundle.clone().create(dir.path()).unwrap();
        for file in ["users/a.json", "users/a-2.json", "b.json"] {
            let text = std::fs::read_to_string(store.root().join("requests").join(file)).unwrap();
            assert!(text.contains("token") && !text.contains("hush"), "{file}");
        }
        for path in ["", "users"].map(Path::new) {
            let shared = Bundle::collect(&store, &state, path, false).bundle;
            assert!(!shared.to_json().contains("hush"));
        }
        let full = Bundle::collect(&store, &state, Path::new(""), true).bundle;
        assert_eq!(full, bundle);
    }

    #[test]
    fn a_folder_is_added_to_another_collection() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, mut state) = bundle().create(dir.path()).unwrap();
        let part = Bundle::collect(&store, &state, Path::new("users"), false).bundle;
        assert!(part.collection.is_none() && part.environments.is_empty());
        assert_eq!(part.count_requests(), 3);
        part.add_to(&mut store, &mut state, Path::new("users"))
            .unwrap();
        let store = Store::load(store.root()).unwrap();
        let folder = store.node(Path::new("users/users")).unwrap();
        assert_eq!(folder.name(), "Users");
        let Some(Node::Folder { children, .. }) = store.node(Path::new("users")) else {
            panic!("no folder");
        };
        let names: Vec<_> = children.iter().map(Node::name).collect();
        assert_eq!(names, ["b", "a", "a", "Users"]);
    }

    #[test]
    fn hostile_names_stay_inside_the_collection() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("collections");
        let hostile = Bundle {
            collection: Some(Settings {
                name: "../../evil".into(),
                ..Settings::default()
            }),
            environments: vec![Environment::new("../../../evil")],
            items: vec![
                request("../../.bashrc"),
                request("/etc/passwd"),
                request(""),
                Item::Folder {
                    name: "..".into(),
                    items: vec![request("folder")],
                },
            ],
            ..Bundle::default()
        };
        let (store, _) = hostile.create(&parent).unwrap();
        assert!(store.root().starts_with(&parent));
        assert_eq!(store.nodes().len(), 4);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
    }

    #[test]
    fn a_large_import_does_not_run_out_of_files() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = Bundle {
            items: (0..3000).map(|_| request("same name")).collect(),
            ..Bundle::default()
        };
        let (store, _) = bundle.create(dir.path()).unwrap();
        assert_eq!(store.nodes().len(), 3000);
    }

    #[test]
    fn files_must_be_confirmed() {
        let file = |path: &str| PartValue::File(path.into());
        let part = |value| Part {
            value,
            ..Part::default()
        };
        let upload = Request {
            body: Body::Multipart {
                parts: vec![part(file("~/.ssh/id_rsa")), part(file(" "))],
            },
            ..Request::default()
        };
        let bundle = Bundle {
            items: vec![Item::Request(Box::new(upload))],
            ..Bundle::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let (_, state) = bundle.create(dir.path()).unwrap();
        assert_eq!(state.unconfirmed_files, ["~/.ssh/id_rsa".to_owned()].into());
    }
}
