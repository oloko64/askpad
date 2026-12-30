//! The secrets of a collection in a file of their own.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    bundle::Encrypted,
    files,
    library::resolved,
    model::{Request, Variable},
    state::{COLLECTION_SCOPE, State, Values, environment_scope, request_scope, secret_keys},
    storage::{COLLECTION_FILE, Node, Store},
    typed::{
        hide_in_collection, hide_in_request, names_around_requests, names_inside_collection,
        names_of,
    },
    vault,
};

/// Higher than every version of a bundle, so that versions of askpad that do not know
/// these files refuse them instead of importing nothing.
pub(crate) const SECRETS_VERSION: u32 = 4;

/// The end of the name of these files. The ignore rules for Git cover it.
pub const SECRETS_EXTENSION: &str = "secrets.askpad.json";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Secrets {
    askpad: u32,
    /// The name of the collection, only for showing it.
    pub collection: String,
    /// By scope and name, like [`State::values`].
    #[serde(rename = "secrets")]
    values: BTreeMap<String, Values>,
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("collection", &self.collection)
            .field("count", &self.count())
            .finish_non_exhaustive()
    }
}

/// What an import changes. It never has a value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub new: usize,
    pub replaced: usize,
    pub unchanged: usize,
    /// The names and places of the values that have no secret variable.
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretsFile {
    Readable(Secrets),
    Encrypted(Encrypted),
}

impl SecretsFile {
    /// `None` for every other kind of file.
    pub fn read(text: &str) -> Option<Self> {
        let text = text.trim_start_matches('\u{FEFF}');
        if let Some(file) = Encrypted::read_version(text, SECRETS_VERSION) {
            return Some(Self::Encrypted(file));
        }
        let secrets: Secrets = serde_json::from_str(text).ok()?;
        (secrets.askpad == SECRETS_VERSION).then_some(Self::Readable(secrets))
    }
}

impl Secrets {
    /// Also returns the names of files that cannot be read, whose secrets are left out.
    pub fn collect(store: &Store, state: &State) -> (Self, Vec<String>) {
        let mut found = State::default();
        let mut notes = Vec::new();
        let collection = store.collection();
        let (mut variables, captured) = state.load(COLLECTION_SCOPE, &collection.variables);
        let mut others = names_inside_collection(store, state);
        others.extend(captured.into_keys());
        hide_in_collection(
            &mut variables,
            &mut collection.headers.clone(),
            &mut collection.auth.clone(),
            &others,
        );
        hide_in_folders(store.nodes(), &mut variables, &others, &mut notes);
        found.store(COLLECTION_SCOPE, &variables, &Values::new());

        for file in store.environments() {
            let Ok(environment) = &file.environment else {
                notes.push(format!("{} cannot be read", file.file));
                continue;
            };
            let scope = environment_scope(&file.file);
            let (variables, _) = state.load(&scope, &environment.value.variables);
            found.store(&scope, &variables, &Values::new());
        }

        let mut others = names_around_requests(store, state);
        others.extend(names_of(&variables));
        for_each_request(store.nodes(), &mut |path, request| match request {
            Some(request) => {
                let mut request = state.load_request(path, request);
                hide_in_request(&mut request, &others);
                found.store_request(path, &request);
            }
            None => notes.push(format!("{} cannot be read", path.display())),
        });
        let secrets = Self {
            askpad: SECRETS_VERSION,
            collection: collection.name.clone(),
            values: found.values,
        };
        (secrets, notes)
    }

    pub fn count(&self) -> usize {
        self.values.values().map(Values::len).sum()
    }

    /// The names and values of all scopes.
    pub(crate) fn values(&self) -> impl Iterator<Item = (&str, &str)> {
        let values = self.values.values().flatten();
        values.map(|(key, value)| (name_of(key), value.as_str()))
    }

    /// What [`Secrets::add_to`] would do.
    pub fn compare(&self, store: &Store, state: &State) -> Changes {
        self.add_to(store, &mut state.clone())
    }

    /// Gives the values to the secret variables with the same place and name. Everything
    /// else is left out, because it would have to go into a file of the collection.
    pub fn add_to(&self, store: &Store, state: &mut State) -> Changes {
        let mut changes = Changes::default();
        for (scope, values) in &self.values {
            let public = variables_of(store, scope).unwrap_or_default();
            let (mut variables, captured) = state.load(scope, public);
            let keys: BTreeMap<_, _> = secret_keys(&variables)
                .into_iter()
                .map(|(index, key)| (key, index))
                .collect();
            let mut is_changed = false;
            for (key, value) in values.iter().filter(|(_, value)| !value.is_empty()) {
                let Some(index) = keys.get(key) else {
                    let missing = format!("{} ({})", name_of(key), describe(scope));
                    changes.missing.push(missing);
                    continue;
                };
                let current = &mut variables[*index].value;
                if current == value {
                    changes.unchanged += 1;
                    continue;
                }
                if current.is_empty() {
                    changes.new += 1;
                } else {
                    changes.replaced += 1;
                }
                current.clone_from(value);
                is_changed = true;
            }
            if is_changed {
                state.store(scope, &variables, &captured);
            }
        }
        changes
    }

    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text
    }

    /// Writes an encrypted file. This is slow on purpose.
    pub fn write_encrypted(&self, password: &str, target: &Path) -> Result<(), vault::Error> {
        let file = Encrypted::with_secrets(self, password)?;
        let written = write_private(target, &file.to_json());
        written.map_err(|error| vault::Error::Other(error.to_string()))
    }

    /// Writes the only readable file with secrets that askpad ever makes. Call it only
    /// after the user confirmed the warning. `folders` hold collections, which others can
    /// get through Git, so the file is refused there.
    pub fn write_readable(&self, target: &Path, folders: &[PathBuf]) -> io::Result<()> {
        if is_in_collections(target, folders) {
            return Err(io::Error::other(
                "a file that is not encrypted cannot be saved with your collections. \
                 Choose another folder",
            ));
        }
        write_private(target, &Zeroizing::new(self.to_json()))
    }
}

/// Only the user can read the file. A link in its place is replaced, not followed.
fn write_private(target: &Path, text: &str) -> io::Result<()> {
    let dir = target.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::Builder::new()
        .prefix(".askpad-")
        .tempfile_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    files::replace(file, target)
}

fn is_in_collections(target: &Path, folders: &[PathBuf]) -> bool {
    let target = std::path::absolute(target).unwrap_or_else(|_| target.to_owned());
    let Some(dir) = target.parent().map(resolved) else {
        return true;
    };
    folders
        .iter()
        .any(|folder| dir.starts_with(resolved(folder)))
        || dir
            .ancestors()
            .any(|folder| folder.join(COLLECTION_FILE).is_file())
}

/// Repeated names have a number in the next line.
fn name_of(key: &str) -> &str {
    key.lines().next().unwrap_or_default()
}

fn describe(scope: &str) -> String {
    match scope.split_once('/') {
        Some(("environments", file)) => format!("environment {file}"),
        Some(("requests", path)) => format!("request {path}"),
        _ => scope.to_owned(),
    }
}

fn variables_of<'a>(store: &'a Store, scope: &str) -> Option<&'a [Variable]> {
    if scope == COLLECTION_SCOPE {
        return Some(&store.collection().variables);
    }
    match scope.split_once('/')? {
        ("environments", file) => Some(&store.environment(file)?.variables),
        ("requests", path) => {
            let path = Path::new(path);
            let is_same = request_scope(path) == scope;
            let request = store.request(path).filter(|_| is_same)?;
            Some(&request.value.variables)
        }
        _ => None,
    }
}

fn hide_in_folders(
    nodes: &[Node],
    variables: &mut Vec<Variable>,
    others: &BTreeSet<String>,
    unreadable: &mut Vec<String>,
) {
    for node in nodes {
        let Node::Folder {
            path,
            folder,
            children,
        } = node
        else {
            continue;
        };
        match folder {
            Ok(folder) => {
                let (mut headers, mut auth) =
                    (folder.value.headers.clone(), folder.value.auth.clone());
                hide_in_collection(variables, &mut headers, &mut auth, others);
            }
            Err(_) => unreadable.push(format!("{}/folder.json cannot be read", path.display())),
        }
        hide_in_folders(children, variables, others, unreadable);
    }
}

fn for_each_request(nodes: &[Node], found: &mut impl FnMut(&Path, Option<&Request>)) {
    for node in nodes {
        match node {
            Node::Folder { children, .. } => for_each_request(children, found),
            Node::Request { path, request } => {
                found(path, request.as_ref().ok().map(|request| &request.value));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{
        bundle::{Bundle, Item, Settings},
        import::{self, Import},
        model::{Auth, Environment, KeyValue},
        sync::leaks::scan,
    };

    const PASSWORD: &str = "seven quiet otters paint";

    fn secret(name: &str, value: &str) -> Variable {
        Variable {
            secret: true,
            ..Variable::new(name, value)
        }
    }

    fn request(name: &str, value: &str) -> Item {
        Item::Request(Box::new(Request {
            name: name.into(),
            variables: vec![secret("token", value)],
            ..Request::default()
        }))
    }

    /// A collection with four secrets, whose values start with `start`.
    fn create(parent: &Path, start: &str) -> (Store, State) {
        let value = |name: &str| {
            if start.is_empty() {
                String::new()
            } else {
                format!("{start}-{name}")
            }
        };
        let off = Variable {
            enabled: false,
            ..secret("token", &value("off"))
        };
        let mut dev = Environment::new("Dev");
        dev.variables = vec![secret("key", &value("dev"))];
        let bundle = Bundle {
            collection: Some(Settings {
                name: "Shop".into(),
                variables: vec![
                    secret("token", &value("shared")),
                    off,
                    Variable::new("host", "a.io"),
                ],
                ..Settings::default()
            }),
            environments: vec![dev],
            items: vec![Item::Folder {
                name: "Users".into(),
                headers: Vec::new(),
                auth: Auth::Inherit,
                items: vec![request("Login", &value("request"))],
            }],
            ..Bundle::default()
        };
        bundle.create(parent).unwrap()
    }

    fn contents(dir: &Path) -> String {
        let mut all = String::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                all.push_str(&contents(&path));
            } else {
                all.push_str(&fs::read_to_string(path).unwrap());
            }
        }
        all
    }

    #[test]
    fn exported_secrets_come_back_in_every_scope() {
        let dir = tempfile::tempdir().unwrap();
        let (store, mut state) = create(dir.path(), "hush");
        let captured = Values::from([("session".into(), "from a response".into())]);
        let (variables, _) = state.load(COLLECTION_SCOPE, &store.collection().variables);
        state.store(COLLECTION_SCOPE, &variables, &captured);
        let (secrets, notes) = Secrets::collect(&store, &state);
        assert_eq!((secrets.count(), notes.len()), (4, 0));
        assert!(!secrets.to_json().contains("from a response"));

        let encrypted = dir.path().join("encrypted.json");
        let readable = dir.path().join("readable.json");
        secrets.write_encrypted(PASSWORD, &encrypted).unwrap();
        secrets
            .write_readable(&readable, &[store.root().to_owned()])
            .unwrap();
        assert!(!fs::read_to_string(&encrypted).unwrap().contains("hush"));
        let Ok(Import::Secrets(SecretsFile::Encrypted(file))) = import::read_path(&encrypted)
        else {
            panic!("not encrypted");
        };
        assert_eq!(
            file.open_secrets("another"),
            Err(vault::Error::WrongPassword)
        );
        assert_eq!(file.open_secrets(PASSWORD).unwrap(), secrets);
        assert!(file.open(PASSWORD).is_err());
        assert_eq!(
            import::read_path(&readable).unwrap(),
            Import::Secrets(SecretsFile::Readable(secrets.clone()))
        );

        let other = tempfile::tempdir().unwrap();
        let (store, mut empty) = create(other.path(), "");
        let before = contents(store.root());
        let changes = secrets.compare(&store, &empty);
        assert_eq!(empty.values.len(), 0);
        assert_eq!(secrets.add_to(&store, &mut empty), changes);
        assert_eq!((changes.new, changes.replaced), (4, 0));
        assert_eq!(changes.missing, [""; 0]);
        assert_eq!(Secrets::collect(&store, &empty).0, secrets);
        assert_eq!(contents(store.root()), before);
        let again = secrets.add_to(&store, &mut empty);
        assert_eq!((again.new, again.replaced, again.unchanged), (0, 0, 4));
    }

    #[test]
    fn another_collection_takes_only_the_values_that_match() {
        let dir = tempfile::tempdir().unwrap();
        let (store, state) = create(dir.path(), "hush");
        let (secrets, _) = Secrets::collect(&store, &state);
        let bundle = Bundle {
            collection: Some(Settings {
                name: "Other".into(),
                variables: vec![secret("token", "old")],
                ..Settings::default()
            }),
            environments: vec![Environment {
                variables: vec![Variable::new("key", "readable")],
                ..Environment::new("Dev")
            }],
            ..Bundle::default()
        };
        let (store, mut state) = bundle.create(dir.path()).unwrap();
        let captured = Values::from([("session".into(), "42".into())]);
        state.store(COLLECTION_SCOPE, &[secret("token", "old")], &captured);
        let before = contents(store.root());
        let changes = secrets.add_to(&store, &mut state);
        assert_eq!((changes.new, changes.replaced), (0, 1));
        // A value never goes to a variable whose value is in the file.
        assert_eq!(
            changes.missing,
            [
                "token (collection)",
                "key (environment dev.json)",
                "token (request users/login.json)"
            ]
        );
        let values = &state.values[COLLECTION_SCOPE];
        assert_eq!(values["token"], "hush-shared");
        assert_eq!(values["session"], "42");
        assert_eq!(state.values.len(), 1);
        assert_eq!(contents(store.root()), before);
        assert!(!format!("{changes:?} {secrets:?}").contains("hush"));
    }

    #[test]
    fn typed_secrets_are_exported_too() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, state) = create(dir.path(), "");
        store
            .update_collection(|collection| {
                collection.headers = vec![KeyValue::new("X-Api-Key", "hush-header")];
            })
            .unwrap();
        store
            .update_folder(Path::new("users"), |folder| {
                folder.auth = Auth::Bearer {
                    token: "hush-folder".into(),
                };
            })
            .unwrap();
        let path = Path::new("users/login.json");
        let mut login = store.request(path).unwrap().value.clone();
        login.auth = Auth::Basic {
            username: "me".into(),
            password: "hush-request".into(),
        };
        store.save_request(path, &login, false).unwrap();
        let (secrets, _) = Secrets::collect(&store, &state);
        let mut values: Vec<_> = secrets.values().map(|(_, value)| value).collect();
        values.sort_unstable();
        assert_eq!(values, ["hush-folder", "hush-header", "hush-request"]);
    }

    #[test]
    fn files_that_cannot_be_read_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, state) = create(dir.path(), "hush");
        for file in ["environments/dev.json", "requests/users/login.json"] {
            fs::write(store.root().join(file), "<<<<<<<").unwrap();
        }
        store.reload().unwrap();
        let (secrets, notes) = Secrets::collect(&store, &state);
        assert_eq!(secrets.count(), 2);
        assert_eq!(notes.len(), 2);
    }

    #[test]
    fn a_readable_file_is_refused_inside_the_collections() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("collections");
        let (store, state) = create(&folder, "hush");
        let (elsewhere, _) = create(&dir.path().join("elsewhere"), "");
        let (secrets, _) = Secrets::collect(&store, &state);
        let folders = [folder.clone()];
        for target in [
            folder.join("a.json"),
            folder.join("../collections/a.json"),
            store.root().join("requests/a.json"),
            elsewhere.root().join("requests/a.json"),
        ] {
            assert!(secrets.write_readable(&target, &folders).is_err());
            assert!(!target.exists(), "{}", target.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let link = dir.path().join("link");
            symlink(&folder, &link).unwrap();
            let target = link.join("a.json");
            assert!(secrets.write_readable(&target, &folders).is_err());

            let target = dir.path().join("a.json");
            symlink(folder.join("a.json"), &target).unwrap();
            secrets.write_readable(&target, &folders).unwrap();
            assert!(!folder.join("a.json").exists());
            let mode = fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn other_places_do_not_take_the_files_for_a_collection() {
        let dir = tempfile::tempdir().unwrap();
        let (store, state) = create(dir.path(), "hush");
        let (secrets, _) = Secrets::collect(&store, &state);
        let encrypted = Encrypted::with_secrets(&secrets, PASSWORD).unwrap();
        for text in [secrets.to_json(), encrypted.to_json()] {
            let json: serde_json::Value = serde_json::from_str(&text).unwrap();
            // Released versions refuse everything above 3.
            assert_eq!(json["askpad"], 4);
            assert!(import::read(&text).is_err());
            assert_eq!(Encrypted::read(&text), None);
        }
        assert_eq!(SecretsFile::read(&Bundle::default().to_json()), None);
        assert!(
            import::read(r#"{"askpad": 4, "secrets": 1}"#)
                .unwrap_err()
                .contains("damaged")
        );
    }

    #[test]
    fn the_check_before_a_push_finds_a_readable_file() {
        let dir = tempfile::tempdir().unwrap();
        let (store, state) = create(dir.path(), "hush");
        let (secrets, _) = Secrets::collect(&store, &state);
        for path in ["shop/requests/copy.json", "shop/environments/copy.json"] {
            let found = scan(path, &secrets.to_json());
            assert_eq!(found.len(), 4, "{path}");
            assert!(found.iter().all(|finding| finding.field.contains("Secret")));
        }
        assert!(crate::sync::files::is_private(&format!(
            "shop.{SECRETS_EXTENSION}"
        )));
    }
}
