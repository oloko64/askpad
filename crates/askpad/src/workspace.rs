//! The collections that are open.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use askpad_core::storage::{Error, Store};

pub struct Entry {
    pub root: PathBuf,
    pub store: Result<Store, Error>,
    pub is_open: bool,
    /// Folders whose content is visible.
    pub open_folders: HashSet<PathBuf>,
}

impl Entry {
    pub fn load(root: PathBuf) -> Self {
        Self {
            store: Store::load(&root),
            root,
            is_open: true,
            open_folders: HashSet::new(),
        }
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
    pub entries: Vec<Entry>,
}

impl Workspace {
    pub fn entry_mut(&mut self, root: &Path) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|entry| entry.root == root)
    }

    pub fn store(&self, root: &Path) -> Option<&Store> {
        let entry = self.entries.iter().find(|entry| entry.root == root)?;
        entry.store.as_ref().ok()
    }

    pub fn store_mut(&mut self, root: &Path) -> Result<&mut Store, Error> {
        match self.entry_mut(root) {
            Some(Entry {
                store: Ok(store), ..
            }) => Ok(store),
            _ => Err(Error::Other("The collection is not open".into())),
        }
    }

    /// Opens a collection. Opening it a second time changes nothing.
    pub fn open(&mut self, root: &Path) -> Result<(), Error> {
        let root = std::path::absolute(root).unwrap_or_else(|_| root.to_owned());
        if self.entries.iter().any(|entry| entry.root == root) {
            return Ok(());
        }
        let store = Store::load(&root)?;
        self.entries.push(Entry {
            store: Ok(store),
            ..Entry::load(root)
        });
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
