//! Reads and writes collections as folders of JSON files.
//!
//! ```text
//! my-api/
//!   collection.json
//!   environments/dev.json
//!   requests/login.json
//!   requests/users/folder.json
//!   requests/users/list.json
//! ```
//!
//! People edit these files by hand and with git, so one broken file must not
//! hide the others, and a file that changed on disk is never overwritten silently.

use std::{
    collections::HashSet,
    ffi::OsStr,
    fmt, fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use base64::{Engine as _, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

use crate::{
    bundle::{Item, or_untitled},
    files,
    model::{
        Auth, Collection, EXTENDED_VERSION, Environment, FORMAT_VERSION, Folder, Request, Versioned,
    },
    resolve::{active_rows, add_headers},
    trash::Trash,
};

/// Every folder with this file is a collection.
pub const COLLECTION_FILE: &str = "collection.json";
pub(crate) const FOLDER_FILE: &str = "folder.json";
pub(crate) const ENVIRONMENTS: &str = "environments";
pub(crate) const REQUESTS: &str = "requests";
const MAX_SLUG_CHARS: usize = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The file changed on disk since it was read.
    Conflict,
    /// The file was written by a newer version of askpad.
    Newer,
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict => f.write_str("The file was changed by another program"),
            Self::Newer => {
                f.write_str("This was saved by a newer version of askpad and cannot be changed")
            }
            Self::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Error {}

type Result<T, E = Error> = std::result::Result<T, E>;

pub(crate) fn io_error(action: &str, path: &Path) -> impl FnOnce(io::Error) -> Error {
    let text = format!("Could not {action} {}", path.display());
    move |error| Error::Other(format!("{text}: {error}"))
}

/// A value together with the text it was read from, which is used to notice
/// changes made by other programs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored<T> {
    pub value: T,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Folder {
        /// Path below `requests`.
        path: PathBuf,
        /// The text is empty if the folder has no file. An error is shown at the folder,
        /// and its file is left alone.
        folder: std::result::Result<Stored<Folder>, String>,
        children: Vec<Node>,
    },
    Request {
        path: PathBuf,
        /// The error is shown in place of the request.
        request: std::result::Result<Box<Stored<Request>>, String>,
    },
}

impl Node {
    pub fn path(&self) -> &Path {
        match self {
            Self::Folder { path, .. } | Self::Request { path, .. } => path,
        }
    }

    /// Whether a request here has a variable that is secret.
    pub fn has_secrets(&self) -> bool {
        match self {
            Self::Folder { children, .. } => children.iter().any(Self::has_secrets),
            Self::Request { request, .. } => request
                .as_ref()
                .is_ok_and(|request| request.value.variables.iter().any(|v| v.secret)),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Folder {
                folder: Ok(folder), ..
            } => &folder.value.name,
            Self::Request {
                request: Ok(request),
                ..
            } => &request.value.name,
            Self::Folder { path, .. } | Self::Request { path, .. } => path
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or("unreadable"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentFile {
    /// File name inside `environments`.
    pub file: String,
    pub environment: std::result::Result<Stored<Environment>, String>,
}

/// A collection on disk. Every change goes to disk first and then to memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    root: PathBuf,
    collection: Stored<Collection>,
    environments: Vec<EnvironmentFile>,
    nodes: Vec<Node>,
}

/// What an item gets from the collection and the folders around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inherited {
    /// Its headers and auth already include those of the folders.
    pub collection: Collection,
    /// The name of the folder that the auth comes from. `None` for the collection.
    pub auth_from: Option<String>,
}

/// Something that was moved to the trash and can be put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deleted {
    pub packed: Packed,
    /// Its name in the trash.
    pub file: String,
}

/// A request, folder or environment with the content of its files.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Packed {
    pub collection: Uuid,
    pub name: String,
    /// Below the folder of the collection.
    path: PathBuf,
    /// The place among the other items.
    index: usize,
    entries: Vec<PackedEntry>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PackedEntry {
    /// Below the item, and empty for the item itself.
    path: PathBuf,
    /// In Base64. `None` for a folder.
    content: Option<String>,
}

impl fmt::Debug for Packed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Packed")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Where a request or folder is after it, or a folder around it, was moved from `old` to
/// `new`. `None` if it stayed where it is.
pub fn moved_path(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(old).ok()?;
    Some(if rest.as_os_str().is_empty() {
        new.to_owned()
    } else {
        new.join(rest)
    })
}

impl Store {
    /// Creates a collection in a new folder inside `parent`.
    pub fn create(parent: &Path, collection: &Collection) -> Result<Self> {
        fs::create_dir_all(parent).map_err(io_error("create", parent))?;
        let root = parent.join(unique_name(parent, &collection.name, "")?);
        for folder in [ENVIRONMENTS, REQUESTS] {
            let folder = root.join(folder);
            fs::create_dir_all(&folder).map_err(io_error("create", &folder))?;
        }
        write_json(&root.join(COLLECTION_FILE), collection)?;
        Self::load(&root)
    }

    pub fn load(root: &Path) -> Result<Self> {
        let file = root.join(COLLECTION_FILE);
        if !file.is_file() {
            return Err(Error::Other(format!(
                "{} is not a collection, it has no {COLLECTION_FILE}",
                root.display()
            )));
        }
        let collection: Stored<Collection> = read_json(&file)
            .map_err(|error| Error::Other(format!("{COLLECTION_FILE}: {error}")))?;
        let nodes = load_nodes(&root.join(REQUESTS), Path::new(""), &collection.value.order)?;
        Ok(Self {
            environments: load_environments(&root.join(ENVIRONMENTS))?,
            root: root.to_owned(),
            collection,
            nodes,
        })
    }

    /// Reads everything again. Returns whether something changed.
    pub fn reload(&mut self) -> Result<bool> {
        let fresh = Self::load(&self.root)?;
        let changed = *self != fresh;
        *self = fresh;
        Ok(changed)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn id(&self) -> Uuid {
        self.collection.value.id
    }

    pub fn collection(&self) -> &Collection {
        &self.collection.value
    }

    pub fn environments(&self) -> &[EnvironmentFile] {
        &self.environments
    }

    pub fn environment(&self, file: &str) -> Option<&Environment> {
        let entry = self.environments.iter().find(|entry| entry.file == file)?;
        entry.environment.as_ref().ok().map(|stored| &stored.value)
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn node(&self, path: &Path) -> Option<&Node> {
        fn find<'a>(nodes: &'a [Node], path: &Path) -> Option<&'a Node> {
            nodes.iter().find_map(|node| match node {
                node if node.path() == path => Some(node),
                Node::Folder {
                    path: folder,
                    children,
                    ..
                } if path.starts_with(folder) => find(children, path),
                _ => None,
            })
        }
        find(&self.nodes, path)
    }

    pub fn request(&self, path: &Path) -> Option<&Stored<Request>> {
        match self.node(path)? {
            Node::Request {
                request: Ok(request),
                ..
            } => Some(request),
            _ => None,
        }
    }

    /// The settings around an item. The innermost folder wins. Fails if one of the folders
    /// cannot be read, because the request would then get the auth of something else.
    pub fn settings_for(&self, path: &Path) -> Result<Inherited> {
        let mut auth = None;
        let mut headers = Vec::new();
        for path in path.ancestors().skip(1) {
            if path.as_os_str().is_empty() {
                break;
            }
            let Some(Node::Folder { folder, .. }) = self.node(path) else {
                return Err(missing(path));
            };
            let folder = folder
                .as_ref()
                .map_err(|error| broken_folder(path, error))?;
            let folder = &folder.value;
            if auth.is_none() && folder.auth != Auth::Inherit {
                auth = Some((folder.auth.clone(), folder.name.clone()));
            }
            let own: Vec<_> = active_rows(&folder.headers).cloned().collect();
            add_headers(&mut headers, &own);
        }
        let mut collection = self.collection.value.clone();
        let own: Vec<_> = active_rows(&collection.headers).cloned().collect();
        add_headers(&mut headers, &own);
        collection.headers = headers;
        let (auth, auth_from) = auth.unzip();
        if let Some(auth) = auth {
            collection.auth = auth;
        }
        Ok(Inherited {
            collection,
            auth_from,
        })
    }

    fn requests_dir(&self) -> PathBuf {
        self.root.join(REQUESTS)
    }

    fn full_path(&self, path: &Path) -> Result<PathBuf> {
        let is_inside = path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        if !is_inside {
            return Err(Error::Other(format!(
                "{} is outside of the collection",
                path.display()
            )));
        }
        Ok(self.requests_dir().join(path))
    }

    /// The path of a folder, which is created if git left it out for being empty.
    fn existing_folder(&self, path: &Path) -> Result<PathBuf> {
        let dir = self.full_path(path)?;
        fs::create_dir_all(&dir).map_err(io_error("create", &dir))?;
        Ok(dir)
    }

    /// Reads everything again and makes sure that the order of these folders can be
    /// written. Called before the first step of a change, so that none is left half done.
    pub(crate) fn check_folders(&mut self, folders: &[&Path]) -> Result<()> {
        self.reload()?;
        for path in folders {
            let text = if path.as_os_str().is_empty() {
                &self.collection.text
            } else if let Some(Node::Folder { folder, .. }) = self.node(path) {
                &folder
                    .as_ref()
                    .map_err(|error| broken_folder(path, error))?
                    .text
            } else {
                continue;
            };
            if is_newer(text) {
                return Err(Error::Newer);
            }
        }
        Ok(())
    }

    /// Changes the settings of the collection.
    pub fn update_collection(&mut self, change: impl FnOnce(&mut Collection)) -> Result<()> {
        let mut collection = self.collection.value.clone();
        change(&mut collection);
        if collection != self.collection.value {
            self.save_collection(&collection, false)?;
        }
        Ok(())
    }

    fn save_collection(&mut self, collection: &Collection, force: bool) -> Result<()> {
        let file = self.root.join(COLLECTION_FILE);
        let expected = (!force).then_some(self.collection.text.as_str());
        let text = replace_json(&file, collection, expected)?;
        self.collection = Stored {
            value: collection.clone(),
            text,
        };
        Ok(())
    }

    /// Saves a request. Fails with [`Error::Conflict`] if the file is no longer
    /// the one that was loaded, unless `force` is set.
    pub fn save_request(&mut self, path: &Path, request: &Request, force: bool) -> Result<()> {
        let file = self.full_path(path)?;
        let expected = self.request(path).map(|stored| stored.text.clone());
        if !force && expected.is_none() {
            return Err(Error::Conflict);
        }
        let expected = expected.as_deref().filter(|_| !force);
        replace_json(&file, request, expected)?;
        self.reload()?;
        Ok(())
    }

    /// Creates a request in a folder, or at the top level for an empty path.
    pub fn create_request(&mut self, folder: &Path, request: &Request) -> Result<PathBuf> {
        self.check_folders(&[folder])?;
        let dir = self.existing_folder(folder)?;
        let name = unique_name(&dir, &request.name, ".json")?;
        write_json(&dir.join(&name), request)?;
        self.reload()?;
        self.place(folder, &name, None)?;
        Ok(folder.join(name))
    }

    /// Creates many items at once, at the end of a folder. The values of secrets are
    /// left out. Returns the paths of the requests in the given order.
    pub fn add_items(&mut self, folder: &Path, items: &[Item]) -> Result<Vec<PathBuf>> {
        self.check_folders(&[folder])?;
        let dir = self.existing_folder(folder)?;
        let mut order: Vec<_> = self
            .children(folder)
            .iter()
            .map(|node| file_name(node.path()))
            .collect();
        let mut files = Vec::new();
        order.extend(write_items(&dir, items, &mut files)?);
        let base = self.requests_dir();
        let requests = files.iter().filter(|file| file_name(file) != FOLDER_FILE);
        let requests = requests.filter_map(|file| file.strip_prefix(&base).ok());
        let requests = requests.map(Path::to_owned).collect();
        files::sync_later(files);
        self.reload()?;
        self.write_order(folder, order)?;
        Ok(requests)
    }

    pub fn create_folder(&mut self, parent: &Path, name: &str) -> Result<PathBuf> {
        self.check_folders(&[parent])?;
        let dir = self.existing_folder(parent)?;
        let file_name = unique_name(&dir, name, "")?;
        let folder = dir.join(&file_name);
        fs::create_dir(&folder).map_err(io_error("create", &folder))?;
        write_json(&folder.join(FOLDER_FILE), &Folder::new(name))?;
        self.reload()?;
        self.place(parent, &file_name, None)?;
        Ok(parent.join(file_name))
    }

    /// Changes the settings of a folder.
    pub fn update_folder(&mut self, path: &Path, change: impl FnOnce(&mut Folder)) -> Result<()> {
        let Some(Node::Folder { folder, .. }) = self.node(path) else {
            return Err(missing(path));
        };
        let stored = folder
            .as_ref()
            .map_err(|error| broken_folder(path, error))?;
        let mut folder = stored.value.clone();
        change(&mut folder);
        if folder != stored.value {
            let file = self.full_path(path)?.join(FOLDER_FILE);
            replace_json(&file, &folder, Some(&stored.text))?;
            self.reload()?;
        }
        Ok(())
    }

    /// Changes the name of a request or folder and of its file. Returns the new path.
    pub fn rename(&mut self, path: &Path, name: &str) -> Result<PathBuf> {
        let old = self.full_path(path)?;
        let parent = parent_of(path);
        self.check_folders(&[parent, path])?;
        let node = self.node(path).ok_or_else(|| missing(path))?.clone();
        let index = self.index_of(path);
        let suffix = match &node {
            Node::Folder { .. } => "",
            Node::Request { .. } => ".json",
        };
        match node {
            Node::Folder { folder, .. } => {
                let stored = folder.map_err(|error| broken_folder(path, &error))?;
                let folder = Folder {
                    name: name.to_owned(),
                    ..stored.value
                };
                replace_json(&old.join(FOLDER_FILE), &folder, Some(&stored.text))?;
            }
            Node::Request { request, .. } => {
                let stored = request.map_err(Error::Other)?;
                let request = Request {
                    name: name.to_owned(),
                    ..stored.value
                };
                replace_json(&old, &request, Some(&stored.text))?;
            }
        }

        let old_name = file_name(path);
        if format!("{}{suffix}", slug(name)) == old_name {
            self.reload()?;
            return Ok(path.to_owned());
        }
        let dir = self.full_path(parent)?;
        let new_name = unique_name(&dir, name, suffix)?;
        let new = dir.join(&new_name);
        fs::rename(&old, &new).map_err(io_error("rename", &old))?;
        self.reload()?;
        self.place(parent, &new_name, Some(index))?;
        Ok(parent.join(new_name))
    }

    pub fn duplicate(&mut self, path: &Path) -> Result<PathBuf> {
        let parent = parent_of(path).to_owned();
        self.check_folders(&[&parent, path])?;
        let node = self.node(path).ok_or_else(|| missing(path))?.clone();
        let index = self.index_of(path) + 1;
        let copy = match node {
            Node::Request { request, .. } => {
                let mut request = request.map_err(Error::Other)?.value;
                request.name = format!("{} copy", request.name);
                self.create_request(&parent, &request)?
            }
            Node::Folder { folder, .. } => {
                let folder = folder.map_err(|error| broken_folder(path, &error))?.value;
                let name = format!("{} copy", folder.name);
                let dir = self.full_path(&parent)?;
                let file_name = unique_name(&dir, &name, "")?;
                let target = dir.join(&file_name);
                copy_dir(&self.full_path(path)?, &target)?;
                replace_json(&target.join(FOLDER_FILE), &Folder { name, ..folder }, None)?;
                self.reload()?;
                parent.join(file_name)
            }
        };
        self.place(&parent, &file_name(&copy), Some(index))?;
        Ok(copy)
    }

    /// Moves a request or folder. `index` is the position among the other items
    /// of the target folder. Returns the new path.
    pub fn move_to(&mut self, path: &Path, folder: &Path, index: usize) -> Result<PathBuf> {
        if folder.starts_with(path) {
            return Err(Error::Other(
                "A folder cannot be moved into itself".to_owned(),
            ));
        }
        self.check_folders(&[folder])?;
        if parent_of(path) == folder {
            self.place(folder, &file_name(path), Some(index))?;
            return Ok(path.to_owned());
        }
        let old = self.full_path(path)?;
        let dir = self.full_path(folder)?;
        let name = free_file_name(&dir, &file_name(path));
        let new = dir.join(&name);
        fs::rename(&old, &new).map_err(io_error("move", &old))?;
        self.reload()?;
        self.place(folder, &name, Some(index))?;
        Ok(folder.join(name))
    }

    /// Moves a request or folder to the trash.
    pub fn delete(&mut self, path: &Path, trash: &Trash) -> Result<Deleted> {
        let name = self.node(path).map_or("", Node::name).to_owned();
        self.full_path(path)?;
        self.move_to_trash(&Path::new(REQUESTS).join(path), name, trash)
    }

    fn move_to_trash(&mut self, path: &Path, name: String, trash: &Trash) -> Result<Deleted> {
        let place = path.strip_prefix(REQUESTS).unwrap_or(path);
        let packed = Packed {
            collection: self.id(),
            name,
            path: path.to_owned(),
            index: self.index_of(place),
            entries: pack(&self.root.join(path))?,
        };
        let target = self.root.join(path);
        let kept = trash.add(&packed);
        let file = kept.map_err(|error| Error::Other(format!("Could not delete it: {error}")))?;
        let removed = if target.is_dir() {
            fs::remove_dir_all(&target)
        } else {
            fs::remove_file(&target)
        };
        removed.map_err(io_error("remove", &target))?;
        self.reload()?;
        Ok(Deleted { packed, file })
    }

    /// Puts something back. Returns the path of a request or folder.
    pub fn restore(&mut self, packed: &Packed) -> Result<Option<PathBuf>> {
        let Ok(path) = packed.path.strip_prefix(REQUESTS) else {
            let dir = self.root.join(ENVIRONMENTS);
            fs::create_dir_all(&dir).map_err(io_error("create", &dir))?;
            let name = free_file_name(&dir, &file_name(&packed.path));
            unpack(&packed.entries, &dir.join(name))?;
            self.reload()?;
            return Ok(None);
        };
        // The folder may be gone by now.
        let parent = Some(parent_of(path))
            .filter(|parent| self.requests_dir().join(parent).is_dir())
            .unwrap_or(Path::new(""));
        self.check_folders(&[parent])?;
        let dir = self.existing_folder(parent)?;
        let name = free_file_name(&dir, &file_name(path));
        unpack(&packed.entries, &dir.join(&name))?;
        self.reload()?;
        self.place(parent, &name, Some(packed.index))?;
        Ok(Some(parent.join(name)))
    }

    pub fn create_environment(&mut self, environment: &Environment) -> Result<String> {
        let dir = self.root.join(ENVIRONMENTS);
        fs::create_dir_all(&dir).map_err(io_error("create", &dir))?;
        let file = unique_name(&dir, &environment.name, ".json")?;
        write_json(&dir.join(&file), environment)?;
        self.reload()?;
        Ok(file)
    }

    /// Changes an environment. The file name stays the same when the name changes,
    /// since secrets and the selected environment refer to it.
    pub fn update_environment(
        &mut self,
        file: &str,
        change: impl FnOnce(&mut Environment),
    ) -> Result<()> {
        let entry = self
            .environments
            .iter_mut()
            .find(|entry| entry.file == file);
        let stored = match entry.map(|entry| &mut entry.environment) {
            Some(Ok(stored)) => stored,
            Some(Err(error)) => return Err(Error::Other(error.clone())),
            None => return Err(missing(Path::new(file))),
        };
        let mut environment = stored.value.clone();
        change(&mut environment);
        if environment != stored.value {
            let path = self.root.join(ENVIRONMENTS).join(file);
            stored.text = replace_json(&path, &environment, Some(&stored.text))?;
            stored.value = environment;
        }
        Ok(())
    }

    pub fn delete_environment(&mut self, file: &str, trash: &Trash) -> Result<()> {
        let Some(environment) = self.environment(file) else {
            return Err(missing(Path::new(file)));
        };
        let name = environment.name.clone();
        self.move_to_trash(&Path::new(ENVIRONMENTS).join(file), name, trash)?;
        Ok(())
    }

    fn children(&self, folder: &Path) -> &[Node] {
        if folder.as_os_str().is_empty() {
            return &self.nodes;
        }
        match self.node(folder) {
            Some(Node::Folder { children, .. }) => children,
            _ => &[],
        }
    }

    fn index_of(&self, path: &Path) -> usize {
        self.children(parent_of(path))
            .iter()
            .position(|node| node.path() == path)
            .unwrap_or(0)
    }

    /// Writes the order of a folder with `name` at `index`, or at the end.
    fn place(&mut self, folder: &Path, name: &str, index: Option<usize>) -> Result<()> {
        let mut order: Vec<String> = self
            .children(folder)
            .iter()
            .map(|node| file_name(node.path()))
            .filter(|other| other != name)
            .collect();
        order.insert(
            index.unwrap_or(order.len()).min(order.len()),
            name.to_owned(),
        );
        self.write_order(folder, order)
    }

    fn write_order(&mut self, folder: &Path, order: Vec<String>) -> Result<()> {
        if folder.as_os_str().is_empty() {
            self.update_collection(|collection| collection.order = order)?;
        } else if self.node(folder).is_some() {
            self.update_folder(folder, |folder| folder.order = order)?;
        }
        self.reload()?;
        Ok(())
    }
}

fn load_environments(dir: &Path) -> Result<Vec<EnvironmentFile>> {
    let mut files = Vec::new();
    for (name, is_dir) in list(dir)? {
        if !is_dir && is_json(&name) {
            files.push(EnvironmentFile {
                environment: read_json(&dir.join(&name)),
                file: name,
            });
        }
    }
    Ok(files)
}

fn load_nodes(base: &Path, folder: &Path, order: &[String]) -> Result<Vec<Node>> {
    let dir = base.join(folder);
    let mut entries = list(&dir)?;
    entries.sort_by_key(|(name, _)| {
        // Entries that are not in the list go to the end and keep their order.
        order
            .iter()
            .position(|other| other == name)
            .unwrap_or(usize::MAX)
    });
    let mut nodes = Vec::new();
    for (name, is_dir) in entries {
        let path = folder.join(&name);
        if is_dir {
            let settings = read_folder(&dir.join(&name).join(FOLDER_FILE), &name);
            let order = settings.as_ref().map_or(&[][..], |s| &s.value.order);
            nodes.push(Node::Folder {
                children: load_nodes(base, &path, order)?,
                folder: settings,
                path,
            });
        } else if is_json(&name) && name != FOLDER_FILE {
            nodes.push(Node::Request {
                request: read_json(&dir.join(&name)).map(Box::new),
                path,
            });
        }
    }
    Ok(nodes)
}

/// Files and folders sorted by name. Hidden ones and links are left out, since
/// links can lead in circles or out of the collection.
pub(crate) fn list(dir: &Path) -> Result<Vec<(String, bool)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // Git does not keep empty folders.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error("read", dir)(error)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(io_error("read", dir))?;
        let kind = entry.file_type().map_err(io_error("read", dir))?;
        if let Ok(name) = entry.file_name().into_string()
            && !name.starts_with('.')
            && !kind.is_symlink()
        {
            names.push((name, kind.is_dir()));
        }
    }
    names.sort();
    Ok(names)
}

pub(crate) fn is_json(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
}

fn parent_of(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new(""))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn missing(path: &Path) -> Error {
    Error::Other(format!("{} no longer exists", path.display()))
}

fn broken_folder(path: &Path, error: &str) -> Error {
    let file = path.join(FOLDER_FILE);
    Error::Other(format!("{} cannot be read: {error}", file.display()))
}

/// A folder made by hand has no file, and gets the name of its directory.
fn read_folder(path: &Path, name: &str) -> std::result::Result<Stored<Folder>, String> {
    match fs::read_to_string(path) {
        Ok(text) => parse_json(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Stored {
            value: Folder::new(name),
            text: String::new(),
        }),
        Err(error) => Err(error.to_string()),
    }
}

fn read_json<T: DeserializeOwned + Versioned>(
    path: &Path,
) -> std::result::Result<Stored<T>, String> {
    parse_json(fs::read_to_string(path).map_err(|error| error.to_string())?)
}

fn parse_json<T: DeserializeOwned + Versioned>(
    text: String,
) -> std::result::Result<Stored<T>, String> {
    let mut value: T = serde_json::from_str(&text).map_err(|error| {
        if is_newer(&text) {
            Error::Newer.to_string()
        } else {
            error.to_string()
        }
    })?;
    *value.version_mut() = FORMAT_VERSION;
    Ok(Stored { value, text })
}

fn is_newer(text: &str) -> bool {
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    serde_json::from_str::<Version>(text).is_ok_and(|file| file.version > EXTENDED_VERSION)
}

fn to_text<T: Serialize + Versioned + Clone>(value: &T) -> Result<String> {
    let mut value = value.clone();
    *value.version_mut() = value.needed_version();
    let mut text =
        serde_json::to_string_pretty(&value).map_err(|error| Error::Other(error.to_string()))?;
    text.push('\n');
    Ok(text)
}

/// Overwrites a file if it still has the expected text, which is empty for a file that
/// does not exist. Returns the new text.
fn replace_json<T: Serialize + Versioned + Clone>(
    path: &Path,
    value: &T,
    expected: Option<&str>,
) -> Result<String> {
    let current = match fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(io_error("read", path)(error)),
    };
    if current.as_deref().is_some_and(is_newer) {
        return Err(Error::Newer);
    }
    if expected.is_some_and(|expected| current.as_deref().unwrap_or_default() != expected) {
        return Err(Error::Conflict);
    }
    let text = to_text(value)?;
    if current.as_deref() != Some(&text) {
        write_text(path, &text)?;
    }
    Ok(text)
}

fn write_json<T: Serialize + Versioned + Clone>(path: &Path, value: &T) -> Result<()> {
    write_text(path, &to_text(value)?)
}

/// Writes to a temporary file first, so a crash cannot leave half a file.
pub(crate) fn write_text(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".askpad-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Temporary files are private by default. The system applies the umask to this.
        builder.permissions(fs::Permissions::from_mode(0o666));
    }
    let write = || {
        let mut file = builder.tempfile_in(dir)?;
        file.write_all(text.as_bytes())?;
        files::replace(file, path)?;
        files::sync_later(vec![path.to_owned()]);
        Ok(())
    };
    write().map_err(io_error("write", path))
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to).map_err(io_error("create", to))?;
    for (name, is_dir) in list(from)? {
        let (source, target) = (from.join(&name), to.join(&name));
        if is_dir {
            copy_dir(&source, &target)?;
        } else {
            fs::copy(&source, &target).map_err(io_error("copy", &source))?;
        }
    }
    Ok(())
}

/// Reads an item with everything inside, also files that askpad does not know.
fn pack(item: &Path) -> Result<Vec<PackedEntry>> {
    let mut entries = Vec::new();
    let mut open = vec![PathBuf::new()];
    while let Some(path) = open.pop() {
        // Joining an empty path would add a slash.
        let full = if path.as_os_str().is_empty() {
            item.to_owned()
        } else {
            item.join(&path)
        };
        let is_link = |data: fs::Metadata| data.file_type().is_symlink();
        if fs::symlink_metadata(&full).is_ok_and(is_link) {
            // What it points to can be anywhere, even around this folder.
            let full = full.display();
            return Err(Error::Other(format!(
                "{full} is a link. Delete it outside of askpad first"
            )));
        }
        let content = if full.is_dir() {
            for entry in fs::read_dir(&full).map_err(io_error("read", &full))? {
                let entry = entry.map_err(io_error("read", &full))?;
                open.push(path.join(entry.file_name()));
            }
            None
        } else {
            let content = fs::read(&full).map_err(io_error("read", &full))?;
            Some(BASE64_STANDARD.encode(content))
        };
        entries.push(PackedEntry { path, content });
    }
    Ok(entries)
}

fn unpack(entries: &[PackedEntry], target: &Path) -> Result<()> {
    // A folder comes before what is in it.
    for entry in entries {
        let full = if entry.path.as_os_str().is_empty() {
            target.to_owned()
        } else {
            target.join(&entry.path)
        };
        match &entry.content {
            None => fs::create_dir(&full).map_err(io_error("create", &full))?,
            Some(content) => {
                let content = BASE64_STANDARD.decode(content);
                let content = content.map_err(|_| Error::Other("The data is damaged".into()))?;
                fs::write(&full, content).map_err(io_error("write", &full))?;
            }
        }
    }
    Ok(())
}

/// Turns a name into a file name that works on every system.
pub fn slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.chars().take(MAX_SLUG_CHARS).collect();
    let slug = slug.trim_end_matches('-');
    let is_reserved = matches!(slug, "con" | "prn" | "aux" | "nul")
        || (slug.len() == 4
            && (slug.starts_with("com") || slug.starts_with("lpt"))
            && slug.ends_with(|c: char| c.is_ascii_digit()));
    match slug {
        "" => "untitled".into(),
        // Windows does not allow these, and `folder.json` holds folder settings.
        _ if is_reserved || slug == "folder" => format!("{slug}-1"),
        _ => slug.into(),
    }
}

/// Writes new files into a folder. Returns their names in the given order.
fn write_items(dir: &Path, items: &[Item], files: &mut Vec<PathBuf>) -> Result<Vec<String>> {
    let mut taken = taken_names(dir);
    let mut names = Vec::new();
    for item in items {
        let name = match item {
            Item::Request(request) => {
                let mut request = request.without_secrets();
                or_untitled(&request.name.clone()).clone_into(&mut request.name);
                let name = free_name(&taken, &format!("{}.json", slug(&request.name)));
                let path = dir.join(&name);
                write_new(&path, &request)?;
                files.push(path);
                name
            }
            Item::Folder {
                name,
                headers,
                auth,
                items,
            } => {
                let file_name = free_name(&taken, &slug(name));
                let folder = dir.join(&file_name);
                fs::create_dir(&folder).map_err(io_error("create", &folder))?;
                let settings = Folder {
                    headers: headers.clone(),
                    auth: auth.clone(),
                    order: write_items(&folder, items, files)?,
                    ..Folder::new(or_untitled(name))
                };
                let path = folder.join(FOLDER_FILE);
                write_new(&path, &settings)?;
                files.push(path);
                file_name
            }
        };
        taken.insert(name.to_lowercase());
        names.push(name);
    }
    Ok(names)
}

fn write_new<T: Serialize + Versioned + Clone>(path: &Path, value: &T) -> Result<()> {
    let mut file = fs::File::create_new(path).map_err(io_error("create", path))?;
    file.write_all(to_text(value)?.as_bytes())
        .map_err(io_error("write", path))
}

fn unique_name(dir: &Path, name: &str, suffix: &str) -> Result<String> {
    if name.trim().is_empty() {
        return Err(Error::Other("The name is empty".into()));
    }
    Ok(free_file_name(dir, &format!("{}{suffix}", slug(name))))
}

/// Adds a number to a file name if it is taken, ignoring upper and lower case.
pub(crate) fn free_file_name(dir: &Path, name: &str) -> String {
    free_name(&taken_names(dir), name)
}

/// The names in a folder in lower case.
fn taken_names(dir: &Path) -> HashSet<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
        .collect()
}

fn free_name(taken: &HashSet<String>, name: &str) -> String {
    let is_free = |name: &str| !taken.contains(&name.to_lowercase());
    if is_free(name) {
        return name.to_owned();
    }
    let (stem, suffix) = name
        .strip_suffix(".json")
        .map_or((name, ""), |stem| (stem, ".json"));
    (2..=u32::MAX)
        .map(|number| format!("{stem}-{number}{suffix}"))
        .find(|name| is_free(name))
        .expect("there is always a free number")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::model::{KeyValue, Variable};

    struct Fixture {
        dir: TempDir,
        store: Store,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::create(dir.path(), &Collection::new("My API")).unwrap();
        Fixture { dir, store }
    }

    fn trash_in(dir: &tempfile::TempDir) -> Trash {
        let folder = dir.path().join(format!("local-{}", Uuid::new_v4()));
        Trash::new(&crate::local::LocalStore::for_tests(&folder))
    }

    fn named(name: &str) -> Request {
        Request {
            name: name.into(),
            ..Request::default()
        }
    }

    fn names(nodes: &[Node]) -> Vec<&str> {
        nodes.iter().map(Node::name).collect()
    }

    const TOP: &str = "";

    #[test]
    fn creates_and_loads_a_collection() {
        let Fixture { dir, mut store } = fixture();
        assert_eq!(store.root(), dir.path().join("my-api"));
        let users = store.create_folder(TOP.as_ref(), "Users").unwrap();
        let list = store.create_request(&users, &named("List all")).unwrap();
        store.create_request(TOP.as_ref(), &named("Login")).unwrap();
        assert_eq!(list, Path::new("users/list-all.json"));
        assert_eq!(names(store.nodes()), ["Users", "Login"]);
        assert_eq!(Store::load(store.root()).unwrap(), store);

        let second = Store::create(dir.path(), &Collection::new("My API")).unwrap();
        assert!(second.root().ends_with("my-api-2"));
    }

    #[test]
    fn a_clone_without_empty_folders_works() {
        let Fixture { dir, mut store } = fixture();
        fs::remove_dir(store.root().join(REQUESTS)).unwrap();
        fs::remove_dir(store.root().join(ENVIRONMENTS)).unwrap();
        store.reload().unwrap();
        let path = store.create_request(TOP.as_ref(), &named("a")).unwrap();
        store.create_environment(&Environment::new("dev")).unwrap();
        let trash = trash_in(&dir);
        let deleted = store.delete(&path, &trash).unwrap();
        fs::remove_dir(store.root().join(REQUESTS)).unwrap();
        assert_eq!(store.restore(&deleted.packed).unwrap(), Some(path));
    }

    #[test]
    fn keeps_the_order_and_accepts_files_made_by_hand() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        for name in ["c", "a", "b"] {
            store.create_request(TOP.as_ref(), &named(name)).unwrap();
        }
        assert_eq!(names(store.nodes()), ["c", "a", "b"]);
        store.move_to("b.json".as_ref(), TOP.as_ref(), 0).unwrap();
        assert_eq!(names(store.nodes()), ["b", "c", "a"]);

        let requests = store.requests_dir();
        write_json(&requests.join("by-hand.json"), &named("By hand")).unwrap();
        fs::create_dir(requests.join("new-folder")).unwrap();
        fs::remove_file(requests.join("c.json")).unwrap();
        assert!(store.reload().unwrap());
        assert_eq!(names(store.nodes()), ["b", "a", "By hand", "new-folder"]);
        assert!(!store.reload().unwrap());
    }

    #[test]
    fn renames_requests_and_folders_in_place() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        let folder = store.create_folder(TOP.as_ref(), "Old").unwrap();
        store.create_request(&folder, &named("inside")).unwrap();
        store.create_request(TOP.as_ref(), &named("last")).unwrap();

        let folder = store.rename(&folder, "New name").unwrap();
        assert_eq!(folder, Path::new("new-name"));
        assert_eq!(names(store.nodes()), ["New name", "last"]);
        let request = store
            .rename(&folder.join("inside.json"), "INSIDE!")
            .unwrap();
        assert_eq!(request, folder.join("inside.json"));
        assert_eq!(store.request(&request).unwrap().value.name, "INSIDE!");
        assert!(store.rename(&request, "  ").is_err());
    }

    #[test]
    fn duplicates_next_to_the_original() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        let folder = store.create_folder(TOP.as_ref(), "Folder A").unwrap();
        store.create_request(&folder, &named("x")).unwrap();
        store.create_request(TOP.as_ref(), &named("last")).unwrap();
        let copy = store.duplicate(&folder).unwrap();
        assert_eq!(names(store.nodes()), ["Folder A", "Folder A copy", "last"]);
        assert!(store.request(&copy.join("x.json")).is_some());
        store.duplicate("last.json".as_ref()).unwrap();
        assert_eq!(names(store.nodes()).last(), Some(&"last copy"));
    }

    #[test]
    fn moves_between_folders() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        let a = store.create_folder(TOP.as_ref(), "a").unwrap();
        let b = store.create_folder(&a, "b").unwrap();
        store.create_request(&b, &named("x")).unwrap();
        let x = store.create_request(TOP.as_ref(), &named("x")).unwrap();
        // The name is taken in the target folder.
        assert_eq!(store.move_to(&x, &b, 0).unwrap(), b.join("x-2.json"));
        assert_eq!(store.children(&b)[0].path(), b.join("x-2.json"));
        assert!(store.move_to(&a, &b, 0).is_err());
        assert!(store.move_to(&a, &a, 0).is_err());
        assert_eq!(store.move_to(&b, TOP.as_ref(), 0).unwrap(), Path::new("b"));
        assert_eq!(names(store.nodes()), ["b", "a"]);
    }

    #[test]
    fn deletes_to_the_trash_and_restores() {
        let Fixture { dir, mut store } = fixture();
        let trash = trash_in(&dir);
        let folder = store.create_folder(TOP.as_ref(), "a").unwrap();
        store.create_request(&folder, &named("x")).unwrap();
        store.create_request(TOP.as_ref(), &named("b")).unwrap();

        let request = store.delete(&folder.join("x.json"), &trash).unwrap();
        let deleted = store.delete(&folder, &trash).unwrap();
        assert_eq!(names(store.nodes()), ["b"]);
        // The folder of this request is gone, so it goes to the top level.
        let restored = store.restore(&request.packed).unwrap();
        assert_eq!(restored, Some("x.json".into()));
        assert_eq!(store.restore(&deleted.packed).unwrap(), Some(folder));
        assert_eq!(names(store.nodes()), ["a", "x", "b"]);
    }

    fn bearer(token: &str) -> Auth {
        Auth::Bearer {
            token: token.into(),
        }
    }

    #[test]
    fn the_innermost_folder_with_a_setting_wins() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        let outer = store.create_folder(TOP.as_ref(), "Outer").unwrap();
        let inner = store.create_folder(&outer, "Inner").unwrap();
        let path = store.create_request(&inner, &named("a")).unwrap();
        let off = |name: &str| KeyValue {
            enabled: false,
            ..KeyValue::new(name, "off")
        };
        store
            .update_collection(|collection| {
                collection.auth = bearer("all");
                collection.headers =
                    vec![KeyValue::new("X-All", "all"), KeyValue::new("X-A", "all")];
            })
            .unwrap();
        let change = |store: &mut Store, path: &Path, headers: Vec<KeyValue>, auth: Auth| {
            store
                .update_folder(path, |folder| {
                    folder.headers = headers;
                    folder.auth = auth;
                })
                .unwrap();
        };
        let auth_for = |store: &Store, path: &Path| {
            let found = store.settings_for(path).unwrap();
            (found.collection.auth, found.auth_from)
        };
        assert_eq!(auth_for(&store, &path), (bearer("all"), None));
        let headers = vec![KeyValue::new("X-a", "outer"), off("X-All")];
        change(&mut store, &outer, headers, bearer("outer"));
        assert_eq!(
            auth_for(&store, &path),
            (bearer("outer"), Some("Outer".into()))
        );
        assert_eq!(auth_for(&store, &outer), (bearer("all"), None));
        change(&mut store, &inner, vec![off("X-A")], Auth::None);
        assert_eq!(auth_for(&store, &path), (Auth::None, Some("Inner".into())));

        let headers = store.settings_for(&path).unwrap().collection.headers;
        let expected = [KeyValue::new("X-All", "all"), KeyValue::new("X-a", "outer")];
        assert_eq!(headers, expected);
        assert!(store.settings_for("gone/a.json".as_ref()).is_err());
    }

    #[test]
    fn folders_keep_their_settings() {
        let Fixture { dir, mut store } = fixture();
        let trash = trash_in(&dir);
        let folder = store.create_folder(TOP.as_ref(), "A").unwrap();
        let file = |store: &Store, path: &Path| {
            fs::read_to_string(store.requests_dir().join(path).join(FOLDER_FILE)).unwrap()
        };
        assert!(file(&store, &folder).contains("\"version\": 1"));
        store
            .update_folder(&folder, |folder| folder.auth = bearer("{{x}}"))
            .unwrap();
        store.create_request(&folder, &named("r")).unwrap();
        let renamed = store.rename(&folder, "B").unwrap();
        let copy = store.duplicate(&renamed).unwrap();
        let other = store.create_folder(TOP.as_ref(), "Other").unwrap();
        let moved = store.move_to(&renamed, &other, 0).unwrap();
        let deleted = store.delete(&moved, &trash).unwrap();
        let restored = store.restore(&deleted.packed).unwrap().unwrap();
        for path in [&copy, &restored] {
            let found = store.settings_for(&path.join("r.json")).unwrap();
            assert_eq!(found.collection.auth, bearer("{{x}}"));
            // An older version would remove the auth when it changes the order.
            assert!(file(&store, path).contains("\"version\": 2"));
        }
        store
            .update_folder(&copy, |folder| folder.auth = Auth::Inherit)
            .unwrap();
        assert!(file(&store, &copy).contains("\"version\": 1"));
    }

    #[test]
    fn a_broken_file_does_not_hide_the_others() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        store.create_request(TOP.as_ref(), &named("good")).unwrap();
        let broken = store.requests_dir().join("broken.json");
        fs::write(&broken, "<<<<<<< HEAD\n{}").unwrap();
        store.reload().unwrap();
        assert_eq!(names(store.nodes()), ["good", "broken.json"]);
        assert!(matches!(
            &store.nodes()[1],
            Node::Request { request: Err(error), .. } if error.contains("line 1")
        ));
        // It is never overwritten by accident.
        let path = Path::new("broken.json");
        assert_eq!(
            store.save_request(path, &named("x"), false),
            Err(Error::Conflict)
        );
        assert!(fs::read_to_string(&broken).unwrap().starts_with("<<<"));
    }

    /// The name and the content of every file, to see that nothing changed.
    fn contents(dir: &Path) -> Vec<(PathBuf, String)> {
        let mut found = Vec::new();
        for (name, is_dir) in list(dir).unwrap() {
            let path = dir.join(name);
            if is_dir {
                found.push((path.clone(), String::new()));
                found.extend(contents(&path));
            } else {
                let text = fs::read_to_string(&path).unwrap();
                found.push((path, text));
            }
        }
        found
    }

    #[test]
    fn a_broken_folder_file_is_shown_and_never_replaced() {
        let Fixture { dir, mut store } = fixture();
        let trash = trash_in(&dir);
        let folder = store.create_folder(TOP.as_ref(), "Admin area").unwrap();
        for name in ["b", "a", "c"] {
            store.create_request(&folder, &named(name)).unwrap();
        }
        store.create_folder(TOP.as_ref(), "Fine").unwrap();
        let other = store.create_request(TOP.as_ref(), &named("x")).unwrap();
        let (a, c) = (folder.join("a.json"), folder.join("c.json"));
        let deleted = store.delete(&c, &trash).unwrap();
        let file = store.requests_dir().join(&folder).join(FOLDER_FILE);
        let good = fs::read_to_string(&file).unwrap();

        for broken in ["<<<<<<< ours\n{}", r#"{"version":1,"name":"A",}"#, "", "[]"] {
            fs::write(&file, broken).unwrap();
            // The first change notices it, also without reading the files before.
            let before = contents(&store.requests_dir());
            let results = [
                store.create_request(&folder, &named("new")).map(drop),
                store.create_folder(&folder, "new").map(drop),
                store
                    .add_items(&folder, &[Item::Request(Box::new(named("new")))])
                    .map(drop),
                store.move_to(&other, &folder, 0).map(drop),
                store.move_to(&a, &folder, 0).map(drop),
                store.rename(&folder, "New name").map(drop),
                store.rename(&a, "New name").map(drop),
                store.duplicate(&folder).map(drop),
                store.duplicate(&a).map(drop),
                store.restore(&deleted.packed).map(drop),
                store.settings_for(&a).map(drop),
                store.update_folder(&folder, |folder| folder.order.clear()),
            ];
            for result in results {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("folder.json cannot be read"), "{error}");
            }
            assert_eq!(contents(&store.requests_dir()), before);

            assert_eq!(names(store.nodes()), ["admin-area", "Fine", "x"]);
            assert_eq!(names(store.children(&folder)), ["a", "b"]);
            assert!(matches!(
                &store.nodes()[0],
                Node::Folder { folder: Err(_), .. }
            ));
            let request = Request {
                url: broken.len().to_string(),
                ..named("a")
            };
            store.save_request(&a, &request, false).unwrap();
        }

        fs::write(&file, good).unwrap();
        store.reload().unwrap();
        assert_eq!(names(store.nodes()), ["Admin area", "Fine", "x"]);
        store.restore(&deleted.packed).unwrap();
        assert_eq!(names(store.children(&folder)), ["b", "a", "c"]);
    }

    #[test]
    fn a_broken_folder_can_be_moved_and_deleted_as_it_is() {
        let Fixture { dir, mut store } = fixture();
        let trash = trash_in(&dir);
        let folder = store.create_folder(TOP.as_ref(), "a").unwrap();
        let target = store.create_folder(TOP.as_ref(), "b").unwrap();
        let file = store.requests_dir().join(&folder).join(FOLDER_FILE);
        fs::write(file, "<<<<<<<").unwrap();

        let moved = store.move_to(&folder, &target, 0).unwrap();
        let deleted = store.delete(&moved, &trash).unwrap();
        assert_eq!(store.restore(&deleted.packed).unwrap(), Some(moved.clone()));
        let file = store.requests_dir().join(moved).join(FOLDER_FILE);
        assert_eq!(fs::read_to_string(file).unwrap(), "<<<<<<<");
    }

    #[test]
    fn changes_of_a_folder_by_other_programs_are_kept() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        let folder = store.create_folder(TOP.as_ref(), "a").unwrap();
        store.create_request(&folder, &named("x")).unwrap();
        store.create_request(&folder, &named("y")).unwrap();
        let file = store.requests_dir().join(&folder).join(FOLDER_FILE);
        let theirs = Folder {
            order: vec!["y.json".into(), "x.json".into()],
            ..Folder::new("Theirs")
        };
        write_json(&file, &theirs).unwrap();
        // Between reading and writing, only a conflict is possible.
        let order = vec!["x.json".into()];
        assert_eq!(store.write_order(&folder, order), Err(Error::Conflict));

        store.create_request(&folder, &named("z")).unwrap();
        assert_eq!(names(store.nodes()), ["Theirs"]);
        assert_eq!(names(store.children(&folder)), ["y", "x", "z"]);

        let newer = r#"{"version":99,"name":"a","future":1}"#;
        fs::write(&file, newer).unwrap();
        let before = contents(&store.requests_dir());
        let result = store.create_request(&folder, &named("new"));
        assert_eq!(result, Err(Error::Newer));
        assert_eq!(contents(&store.requests_dir()), before);
    }

    #[test]
    fn a_folder_without_a_file_gets_one() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        let dir = store.requests_dir().join("by-hand");
        fs::create_dir(&dir).unwrap();
        let folder = Path::new("by-hand");
        store.create_request(folder, &named("b")).unwrap();
        store.create_request(folder, &named("a")).unwrap();
        assert_eq!(names(store.children(folder)), ["b", "a"]);
        fs::remove_file(dir.join(FOLDER_FILE)).unwrap();
        let renamed = store.rename(folder, "By hand!").unwrap();
        assert_eq!(names(store.nodes()), ["By hand!"]);
        assert_eq!(names(store.children(&renamed)), ["a", "b"]);
    }

    #[test]
    fn notices_changes_by_other_programs() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        let path = store.create_request(TOP.as_ref(), &named("a")).unwrap();
        let file = store.requests_dir().join(&path);
        let theirs = Request {
            url: "https://theirs".into(),
            ..named("a")
        };
        write_json(&file, &theirs).unwrap();

        let ours = Request {
            url: "https://ours".into(),
            ..named("a")
        };
        assert_eq!(
            store.save_request(&path, &ours, false),
            Err(Error::Conflict)
        );
        store.save_request(&path, &ours, true).unwrap();
        assert_eq!(store.request(&path).unwrap().value, ours);
        store.save_request(&path, &theirs, false).unwrap();
    }

    #[test]
    fn files_of_a_newer_version_stay_untouched() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        let path = store.create_request(TOP.as_ref(), &named("a")).unwrap();
        let file = store.requests_dir().join(&path);
        let newer = r#"{"version":99,"name":"a","method":"GET","url":"","future":1}"#;
        fs::write(&file, newer).unwrap();
        store.reload().unwrap();
        for force in [false, true] {
            assert_eq!(
                store.save_request(&path, &named("a"), force),
                Err(Error::Newer)
            );
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), newer);
    }

    #[test]
    fn only_files_with_new_settings_get_a_higher_version() {
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        let version = |path: &Path| {
            let text = fs::read_to_string(path).unwrap();
            serde_json::from_str::<serde_json::Value>(&text).unwrap()["version"].clone()
        };
        let oauth2 = Auth::OAuth2(Box::default());
        let request = Request {
            auth: oauth2.clone(),
            ..named("new")
        };
        let new = store.create_request(TOP.as_ref(), &request).unwrap();
        let old = store.create_request(TOP.as_ref(), &named("old")).unwrap();
        assert_eq!(version(&store.requests_dir().join(&new)), 2);
        assert_eq!(version(&store.requests_dir().join(&old)), 1);
        assert_eq!(store.request(&new).unwrap().value, request);

        let file = store.root().join(COLLECTION_FILE);
        assert_eq!(version(&file), 1);
        let change = |collection: &mut Collection| collection.auth = oauth2;
        store.update_collection(change).unwrap();
        assert_eq!(version(&file), 2);
    }

    #[test]
    fn paths_cannot_leave_the_collection() {
        let Fixture { dir, mut store } = fixture();
        for path in ["../../evil.json", "/tmp/evil.json", "a/../../evil.json"] {
            let path = Path::new(path);
            assert!(store.save_request(path, &named("x"), true).is_err());
            assert!(store.create_request(path, &named("x")).is_err());
            assert!(store.delete(path, &trash_in(&dir)).is_err());
        }
        let path = store
            .create_request(TOP.as_ref(), &named("../../.bashrc"))
            .unwrap();
        assert_eq!(path, Path::new("bashrc.json"));
    }

    #[test]
    fn manages_environments() {
        let Fixture { dir, mut store } = fixture();
        let file = store.create_environment(&Environment::new("Dev")).unwrap();
        store
            .update_environment(&file, |environment| {
                environment.name = "Development".into();
                environment.variables.push(Variable::new("host", "x"));
            })
            .unwrap();
        let loaded = Store::load(store.root()).unwrap();
        assert_eq!(loaded.environment("dev.json").unwrap().name, "Development");
        assert_eq!(loaded, store);
        store.delete_environment(&file, &trash_in(&dir)).unwrap();
        assert_eq!(store.environments(), &[]);
        assert!(
            store
                .delete_environment("../collection.json", &trash_in(&dir))
                .is_err()
        );
    }

    #[test]
    fn slugs_work_on_every_system() {
        for (name, expected) in [
            ("Get user", "get-user"),
            ("get--USER!", "get-user"),
            ("Ação / Início", "ação-início"),
            ("../..", "untitled"),
            ("CON", "con-1"),
            ("com1", "com1-1"),
            ("Folder", "folder-1"),
            ("日本", "日本"),
        ] {
            assert_eq!(slug(name), expected);
        }
        assert!(slug(&"a".repeat(500)).len() <= MAX_SLUG_CHARS);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_ignored_and_files_are_not_private() {
        use std::os::unix::fs::{MetadataExt, symlink};
        let Fixture {
            dir: _dir,
            mut store,
        } = fixture();
        let path = store.create_request(TOP.as_ref(), &named("a")).unwrap();
        symlink(store.root(), store.requests_dir().join("loop")).unwrap();
        store.reload().unwrap();
        assert_eq!(names(store.nodes()), ["a"]);
        let mode = fs::metadata(store.requests_dir().join(path))
            .unwrap()
            .mode();
        assert_ne!(mode & 0o777, 0o600, "should follow the umask");
    }
}
