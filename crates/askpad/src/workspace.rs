//! The collections that are open.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use askpad_core::{
    certificates::{self, Certificate},
    cookies::Jar,
    local::LocalStore,
    model::Request,
    oauth::Tokens,
    state::{self, State},
    storage::{Error, Store},
};

use uuid::Uuid;

pub struct Entry {
    pub root: PathBuf,
    pub store: Result<Store, Error>,
    pub state: State,
    pub cookies: Arc<Jar>,
    pub tokens: Arc<Tokens>,
    /// Empty while they are locked.
    pub certificates: Arc<Vec<Certificate>>,
    pub is_open: bool,
    /// Folders whose content is visible.
    pub open_folders: HashSet<PathBuf>,
}

fn cookie_file(collection: Uuid) -> String {
    format!("cookies/{collection}.json")
}

impl Entry {
    pub fn save_cookies(&self, local: &LocalStore) -> io::Result<()> {
        match (&self.store, self.cookies.save()) {
            (Ok(store), Some(content)) => local.save(&cookie_file(store.id()), &content),
            _ => Ok(()),
        }
    }

    pub fn save_tokens(&self, local: &LocalStore) -> io::Result<()> {
        match &self.store {
            Ok(store) => self.tokens.save(local, store.id()),
            Err(_) => Ok(()),
        }
    }

    /// Starts closed, because only the caller knows whether the user asked for it.
    pub fn load(root: PathBuf, local: &LocalStore) -> Self {
        let mut entry = Self {
            store: Store::load(&root),
            state: State::default(),
            cookies: Arc::default(),
            tokens: Arc::default(),
            certificates: Arc::default(),
            root,
            is_open: false,
            open_folders: HashSet::new(),
        };
        entry.load_local(local);
        entry
    }

    /// Reads what belongs to the collection but is not in its folder.
    pub fn load_local(&mut self, local: &LocalStore) {
        let Ok(store) = &self.store else { return };
        self.state = local
            .load(&state::file_name(store.id()))
            .unwrap_or_default();
        self.certificates = Arc::new(certificates::load(local, store.id()));
        self.tokens = Arc::new(Tokens::load(local, store.id()));
        let cookies = local.load(&cookie_file(store.id()));
        self.cookies = Arc::new(cookies.map_or_else(Jar::default, |saved| Jar::load(&saved)));
    }

    /// Reads the collection again. Returns whether something changed.
    pub fn reload(&mut self, local: &LocalStore) -> bool {
        let Ok(store) = &mut self.store else {
            *self = Self {
                is_open: self.is_open,
                open_folders: std::mem::take(&mut self.open_folders),
                ..Self::load(self.root.clone(), local)
            };
            return true;
        };
        store.reload().unwrap_or_else(|error| {
            self.store = Err(error);
            true
        })
    }

    pub fn name(&self) -> String {
        match &self.store {
            Ok(store) => store.collection().name.clone(),
            Err(_) => self.root.file_name().map_or_else(
                || self.root.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            ),
        }
    }
}

#[derive(Default)]
pub struct Workspace {
    /// Sorted by [`Workspace::sort`], so an index is only valid until something changes.
    pub entries: Vec<Entry>,
}

impl Workspace {
    /// Sorts by the shown names. Call it after the list changed or a collection was read again.
    pub fn sort(&mut self) {
        self.entries
            .sort_by_cached_key(|entry| (entry.name().to_lowercase(), entry.root.clone()));
    }

    pub fn entry_mut(&mut self, root: &Path) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|entry| entry.root == root)
    }

    pub fn entry(&self, root: &Path) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.root == root)
    }

    pub fn store(&self, root: &Path) -> Option<&Store> {
        self.entry(root)?.store.as_ref().ok()
    }

    /// A request as it is on disk, with the values of its secrets.
    pub fn request(&self, root: &Path, path: &Path) -> Option<Request> {
        let entry = self.entry(root)?;
        let stored = entry.store.as_ref().ok()?.request(path)?;
        Some(entry.state.load_request(path, &stored.value))
    }

    pub fn store_mut(&mut self, root: &Path) -> Result<&mut Store, Error> {
        match self.entry_mut(root) {
            Some(Entry {
                store: Ok(store), ..
            }) => Ok(store),
            _ => Err(Error::Other("The collection is not open".into())),
        }
    }

    /// Opens a collection for the user, and shows its content.
    pub fn open(&mut self, root: &Path, local: &LocalStore) -> Result<(), Error> {
        let root = std::path::absolute(root).unwrap_or_else(|_| root.to_owned());
        if let Some(entry) = self.entry_mut(&root) {
            entry.is_open = true;
            return Ok(());
        }
        let mut entry = Entry::load(root, local);
        entry.is_open = true;
        if let Err(error) = &entry.store {
            return Err(error.clone());
        }
        self.entries.push(entry);
        self.sort();
        Ok(())
    }

    /// Makes an item visible by opening everything around it.
    pub fn reveal(&mut self, root: &Path, path: &Path) {
        if let Some(entry) = self.entry_mut(root) {
            entry.is_open = true;
            entry.open_folders.extend(
                path.ancestors()
                    .skip(1)
                    .filter(|folder| !folder.as_os_str().is_empty())
                    .map(Path::to_owned),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use askpad_core::{key_store::MemoryKeyStore, model::Collection, storage::COLLECTION_FILE};

    use super::*;

    fn roots(workspace: &Workspace) -> Vec<&str> {
        let roots = workspace.entries.iter().map(|entry| &entry.root);
        roots
            .filter_map(|root| root.file_name()?.to_str())
            .collect()
    }

    #[test]
    fn collections_are_sorted_by_name_and_then_by_path() {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(MemoryKeyStore::default());
        let local = LocalStore::new(&dir.path().join("local"), keys).unwrap();
        for (folder, name) in [("1", "Zeta"), ("2", "same"), ("3", "Same"), ("4", "alpha")] {
            let store = Store::create(dir.path(), &Collection::new(name)).unwrap();
            std::fs::rename(store.root(), dir.path().join(folder)).unwrap();
        }
        let mut workspace = Workspace::default();
        for folder in ["3", "1", "4", "2"] {
            workspace.open(&dir.path().join(folder), &local).unwrap();
        }
        assert_eq!(roots(&workspace), ["4", "2", "3", "1"]);

        // One that cannot be read is shown with the name of its folder.
        let alpha = dir.path().join("4");
        std::fs::write(alpha.join(COLLECTION_FILE), "<<<<<<< ours").unwrap();
        std::fs::rename(&alpha, dir.path().join("Still")).unwrap();
        workspace.entries.retain(|entry| entry.root != alpha);
        let broken = Entry::load(dir.path().join("Still"), &local);
        workspace.entries.insert(0, broken);
        workspace.sort();
        assert_eq!(roots(&workspace), ["2", "3", "Still", "1"]);
    }
}
