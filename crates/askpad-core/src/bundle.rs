//! A collection, or a part of one, in a single value. Every import and export
//! goes through it.

use std::{collections::BTreeSet, path::Path};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    model::{
        Auth, Body, Collection, Environment, FORMAT_VERSION, KeyValue, PartValue, Request,
        Variable, Versioned,
    },
    secrets::{SECRETS_VERSION, Secrets},
    state::{COLLECTION_SCOPE, State, Values, environment_scope},
    storage::{Error, Node, Store},
    typed::{
        hide_in_collection, hide_in_request, names_around_requests, names_inside_collection,
        names_of, used_names,
    },
    vault::{self, Sealed},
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
    Folder {
        name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        headers: Vec<KeyValue>,
        #[serde(default, skip_serializing_if = "Auth::is_inherited")]
        auth: Auth,
        items: Vec<Item>,
    },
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

/// The version of a file whose content is encrypted. Older versions of askpad would
/// otherwise take it for an empty collection.
pub(crate) const ENCRYPTED_VERSION: u32 = 2;

/// The version of a readable file with settings that older versions would leave out.
pub(crate) const EXTENDED_BUNDLE_VERSION: u32 = 3;

/// An export with secrets, or only the secrets of a collection. It has its own password,
/// so that it opens on every computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Encrypted {
    askpad: u32,
    encrypted: Sealed,
}

impl Encrypted {
    /// Slow on purpose, like [`Encrypted::open`].
    pub fn new(bundle: &Bundle, password: &str) -> Result<Self, vault::Error> {
        Self::seal(ENCRYPTED_VERSION, bundle.to_json(), password)
    }

    pub(crate) fn with_secrets(secrets: &Secrets, password: &str) -> Result<Self, vault::Error> {
        Self::seal(SECRETS_VERSION, secrets.to_json(), password)
    }

    fn seal(askpad: u32, text: String, password: &str) -> Result<Self, vault::Error> {
        let text = Zeroizing::new(text);
        Ok(Self {
            askpad,
            encrypted: Sealed::new(password, text.as_bytes())?,
        })
    }

    pub fn open(&self, password: &str) -> Result<Bundle, vault::Error> {
        if self.askpad != ENCRYPTED_VERSION {
            return Err(vault::Error::Damaged);
        }
        let text = self.encrypted.open(password)?;
        serde_json::from_slice(&text).map_err(|_| vault::Error::Damaged)
    }

    /// Like [`Encrypted::open`], for a file that has only secrets.
    pub fn open_secrets(&self, password: &str) -> Result<Secrets, vault::Error> {
        let text = self.encrypted.open(password)?;
        serde_json::from_slice(&text).map_err(|_| vault::Error::Damaged)
    }

    /// `None` for every other kind of file.
    pub fn read(text: &str) -> Option<Self> {
        Self::read_version(text, ENCRYPTED_VERSION)
    }

    pub(crate) fn read_version(text: &str, version: u32) -> Option<Self> {
        let file: Self = serde_json::from_str(text).ok()?;
        (file.askpad == version).then_some(file)
    }

    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text
    }
}

impl Bundle {
    /// The bundle as others may see it. Secrets that are written out in a field become
    /// variables first.
    #[must_use]
    pub fn without_secrets(mut self) -> Self {
        // Without a collection, only the names of the secrets of folders are left.
        hide_in_folders(&mut self.items, &mut Vec::new(), &BTreeSet::new());
        self.hide_typed_secrets(&BTreeSet::new());
        let settings = self.collection.iter_mut().map(|s| &mut s.variables);
        let environments = self.environments.iter_mut().map(|e| &mut e.variables);
        for variable in settings.chain(environments).flatten() {
            *variable = variable.without_secret();
        }
        change_requests(&mut self.items, &mut |request| {
            *request = request.without_secrets();
        });
        self
    }

    /// `others` are the names of the collection that this is added to.
    fn hide_typed_secrets(&mut self, others: &BTreeSet<String>) {
        let mut others = others.clone();
        for environment in &self.environments {
            others.extend(names_of(&environment.variables));
        }
        if let Some(settings) = &mut self.collection {
            let mut others = others.clone();
            for request in requests(&self.items) {
                others.extend(names_of(&request.variables));
            }
            let mut used = used_names(&(&settings.headers, &settings.auth));
            add_used_names(&self.items, &mut used);
            for name in names_of(&settings.variables) {
                used.remove(&name);
            }
            others.extend(used);
            hide_in_collection(
                &mut settings.variables,
                &mut settings.headers,
                &mut settings.auth,
                &others,
            );
            hide_in_folders(&mut self.items, &mut settings.variables, &others);
        }
        if let Some(settings) = &self.collection {
            others.extend(names_of(&settings.variables));
        }
        change_requests(&mut self.items, &mut |request| {
            hide_in_request(request, &others);
        });
    }

    /// Collects a whole collection, or one item for a path that is not empty.
    /// Without `with_secrets`, secrets keep only their names.
    pub fn collect(store: &Store, state: &State, path: &Path, with_secrets: bool) -> Converted {
        let mut converted = Self::collect_all(store, state, path);
        if !with_secrets {
            converted.bundle = converted.bundle.without_secrets();
        }
        converted
    }

    fn collect_all(store: &Store, state: &State, path: &Path) -> Converted {
        let mut notes = Vec::new();
        let read = |path: &Path, request: &Request| state.load_request(path, request);
        if !path.as_os_str().is_empty() {
            let node = store.node(path);
            let items = node.and_then(|node| item(node, &read, &mut notes));
            let bundle = Self {
                items: items.into_iter().collect(),
                ..Self::default()
            };
            return Converted { bundle, notes };
        }
        let collection = store.collection();
        let mut environments = Vec::new();
        for file in store.environments() {
            match &file.environment {
                Ok(environment) => {
                    let environment = &environment.value;
                    let scope = environment_scope(&file.file);
                    environments.push(Environment {
                        variables: state.load(&scope, &environment.variables).0,
                        ..environment.clone()
                    });
                }
                Err(_) => notes.push(format!("{} cannot be read", file.file)),
            }
        }
        let items = store.nodes().iter();
        let bundle = Self {
            collection: Some(Settings {
                name: collection.name.clone(),
                variables: state.load(COLLECTION_SCOPE, &collection.variables).0,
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
    pub fn create(mut self, parent: &Path) -> Result<(Store, State), Error> {
        self.collection.get_or_insert_default();
        self.hide_typed_secrets(&BTreeSet::new());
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
    /// Secrets that are written out in the fields of a request or folder become variables.
    pub fn add_to(
        mut self,
        store: &mut Store,
        state: &mut State,
        folder: &Path,
    ) -> Result<(), Error> {
        store.check_folders(&[folder])?;
        self.hide_secrets_of_folders(store, state)?;
        self.hide_typed_secrets(&names_around_requests(store, state));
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

    /// Folders have no variables, so their secrets go to the collection.
    fn hide_secrets_of_folders(
        &mut self,
        store: &mut Store,
        state: &mut State,
    ) -> Result<(), Error> {
        let mut others = names_inside_collection(store, state);
        for environment in &self.environments {
            others.extend(names_of(&environment.variables));
        }
        for request in requests(&self.items) {
            others.extend(names_of(&request.variables));
        }
        let (mut variables, captured) = state.load(COLLECTION_SCOPE, &store.collection().variables);
        others.extend(captured.keys().cloned());
        let mut used = BTreeSet::new();
        add_used_names(&self.items, &mut used);
        for name in names_of(&variables) {
            used.remove(&name);
        }
        others.extend(used);
        let count = variables.len();
        hide_in_folders(&mut self.items, &mut variables, &others);
        if variables.len() > count {
            let public = state.store(COLLECTION_SCOPE, &variables, &captured);
            store.update_collection(|collection| collection.variables = public)?;
        }
        Ok(())
    }

    /// Older versions would leave out the settings that need a higher one.
    fn needed_version(&self) -> u32 {
        let settings = self.collection.iter();
        let is_extended = settings.clone().any(|settings| {
            let mut collection = Collection::new("");
            collection.auth.clone_from(&settings.auth);
            collection.needed_version() > FORMAT_VERSION
        });
        if is_extended || needs_extended(&self.items) {
            EXTENDED_BUNDLE_VERSION
        } else {
            FORMAT_VERSION
        }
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
        let bundle = Self {
            askpad: self.needed_version(),
            ..self.clone()
        };
        let mut text = serde_json::to_string_pretty(&bundle).unwrap_or_default();
        text.push('\n');
        text
    }
}

fn needs_extended(items: &[Item]) -> bool {
    items.iter().any(|item| match item {
        Item::Request(request) => request.needed_version() > FORMAT_VERSION,
        Item::Folder {
            headers,
            auth,
            items,
            ..
        } => !headers.is_empty() || !auth.is_inherited() || needs_extended(items),
    })
}

/// Moves the secrets of folders into `variables`, which belong to the collection.
fn hide_in_folders(items: &mut [Item], variables: &mut Vec<Variable>, others: &BTreeSet<String>) {
    for item in items {
        if let Item::Folder {
            headers,
            auth,
            items,
            ..
        } = item
        {
            hide_in_collection(variables, headers, auth, others);
            hide_in_folders(items, variables, others);
        }
    }
}

fn add_used_names(items: &[Item], names: &mut BTreeSet<String>) {
    for item in items {
        if let Item::Folder {
            headers,
            auth,
            items,
            ..
        } = item
        {
            names.extend(used_names(&(headers, auth)));
            add_used_names(items, names);
        }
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

fn change_requests(items: &mut [Item], change: &mut impl FnMut(&mut Request)) {
    for item in items {
        match item {
            Item::Request(request) => change(request),
            Item::Folder { items, .. } => change_requests(items, change),
        }
    }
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
            path,
            folder,
            children,
        } => {
            let settings = folder.as_ref().map(|folder| &folder.value);
            if settings.is_err() {
                notes.push(format!("{}/folder.json cannot be read", path.display()));
            }
            Some(Item::Folder {
                name: node.name().to_owned(),
                headers: settings.map_or_else(|_| Vec::new(), |folder| folder.headers.clone()),
                auth: settings.map_or(Auth::Inherit, |folder| folder.auth.clone()),
                items: children
                    .iter()
                    .filter_map(|node| item(node, read, notes))
                    .collect(),
            })
        }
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
                variables: vec![secret("token", "hush-token"), Variable::new("x", "1")],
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
                    headers: Vec::new(),
                    auth: Auth::Inherit,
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
        assert!(!shared.contains("hush-token") && !shared.contains("dev-key"));
        for file in ["collection.json", "environments/dev.json"] {
            let text = std::fs::read_to_string(store.root().join(file)).unwrap();
            assert!(
                !text.contains("hush-token") && !text.contains("dev-key"),
                "{file}"
            );
        }

        // A second import gets an identity of its own.
        let copy = import::read(&full.bundle.to_json()).unwrap().bundle;
        let (copy, _) = copy.create(dir.path()).unwrap();
        assert_ne!(copy.id(), store.id());
        assert_ne!(copy.root(), store.root());
    }

    #[test]
    fn typed_secrets_of_an_import_stay_out_of_the_files() {
        let bearer = |token: &str| Auth::Bearer {
            token: token.into(),
        };
        let mut bundle = bundle();
        let settings = bundle.collection.as_mut().unwrap();
        settings.auth = bearer("hush-collection");
        let Item::Request(request) = &mut bundle.items[0] else {
            panic!("no request");
        };
        request.auth = bearer("hush-request");
        let dir = tempfile::tempdir().unwrap();
        let (store, state) = bundle.create(dir.path()).unwrap();
        let shared = Bundle::collect(&store, &state, Path::new(""), false);
        assert!(!shared.bundle.to_json().contains("hush"));
        // "token" is taken by the collection.
        assert_eq!(store.collection().auth, bearer("{{token2}}"));
        let request = store.request(Path::new("z.json")).unwrap();
        assert_eq!(request.value.auth, bearer("{{token3}}"));
        let request = state.load_request(Path::new("z.json"), &request.value);
        assert_eq!(request.variables[0].value, "hush-request");
    }

    fn with_folder(headers: Vec<KeyValue>, auth: Auth) -> Bundle {
        let mut bundle = bundle();
        bundle.items.push(Item::Folder {
            name: "Admin".into(),
            headers,
            auth,
            items: vec![request("list")],
        });
        bundle
    }

    #[test]
    fn typed_secrets_of_a_folder_go_to_the_collection() {
        let token = "hush-folder".into();
        let bundle = with_folder(
            vec![KeyValue::new("X-Api-Key", "hush-header")],
            Auth::Bearer { token },
        );
        assert!(!bundle.clone().without_secrets().to_json().contains("hush"));
        let part = Bundle {
            collection: None,
            environments: Vec::new(),
            items: vec![bundle.items.last().unwrap().clone()],
            ..Bundle::default()
        };
        assert!(!part.clone().without_secrets().to_json().contains("hush"));

        let dir = tempfile::tempdir().unwrap();
        let (mut store, mut state) = bundle.create(dir.path()).unwrap();
        part.clone()
            .add_to(&mut store, &mut state, Path::new(""))
            .unwrap();
        let (alone, _) = part.create(dir.path()).unwrap();
        for file in [
            "collection.json",
            "requests/admin/folder.json",
            "requests/admin-2/folder.json",
        ] {
            let text = std::fs::read_to_string(store.root().join(file)).unwrap();
            assert!(!text.contains("hush"), "{file}");
        }
        assert_eq!(alone.collection().variables.len(), 2);
        for path in ["admin/list.json", "admin-2/list.json"].map(Path::new) {
            let settings = store.settings_for(path).unwrap().collection;
            let request = &store.request(path).unwrap().value;
            let scopes = state.scopes(request, Some(&store));
            let sent = crate::resolve::resolve(request, Some(&settings), &scopes);
            assert_eq!(sent.problems, []);
            let token = "hush-folder".into();
            assert_eq!(sent.request.auth, Auth::Bearer { token });
            let key = KeyValue::new("X-Api-Key", "hush-header");
            assert!(sent.request.headers.contains(&key));
        }
        // Both folders have the same secrets, which are kept once.
        assert_eq!(store.collection().variables.len(), 4);
    }

    #[test]
    fn older_versions_refuse_only_files_with_new_settings() {
        let version = |bundle: &Bundle| {
            let json: serde_json::Value = serde_json::from_str(&bundle.to_json()).unwrap();
            json["askpad"].as_u64().unwrap()
        };
        assert_eq!(version(&bundle()), 1);
        for bundle in [
            with_folder(Vec::new(), Auth::None),
            with_folder(vec![KeyValue::new("a", "b")], Auth::Inherit),
            Bundle {
                items: vec![Item::Request(Box::new(Request {
                    auth: Auth::OAuth2(Box::default()),
                    ..Request::default()
                }))],
                ..Bundle::default()
            },
        ] {
            assert_eq!(version(&bundle), 3);
            assert_eq!(import::read(&bundle.to_json()).unwrap().bundle, bundle);
        }
        let encrypted = Encrypted::new(&bundle(), "seven quiet otters paint")
            .unwrap()
            .to_json();
        assert!(import::read(&encrypted).is_err());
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
                    headers: Vec::new(),
                    auth: Auth::Inherit,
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
    fn a_broken_folder_is_exported_with_a_note_and_refuses_an_import() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, mut state) = bundle().create(dir.path()).unwrap();
        std::fs::write(store.root().join("requests/users/folder.json"), "<<<<<<<").unwrap();
        store.reload().unwrap();
        let Converted { bundle, notes } =
            Bundle::collect(&store, &state, Path::new("users"), false);
        assert_eq!(notes, ["users/folder.json cannot be read"]);
        assert_eq!(bundle.count_requests(), 3);

        let import = Bundle {
            environments: vec![Environment::new("new")],
            ..bundle
        };
        let before = (store.clone(), state.clone());
        let result = import.add_to(&mut store, &mut state, Path::new("users"));
        assert!(result.is_err());
        assert_eq!((store, state), before);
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
                    headers: Vec::new(),
                    auth: Auth::Inherit,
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
