//! Deleted collections, requests, folders and environments. They stay encrypted on this computer until
//! the user restores them or deletes them for good.

use std::{
    io,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use uuid::Uuid;

use crate::{deletion::PackedCollection, local::LocalStore, model::Request, storage::Packed};

const FOLDER: &str = "trash/";

#[derive(Debug, Clone)]
pub struct Trash(LocalStore);

#[derive(Debug, Clone)]
pub enum Content {
    Packed(Packed),
    Collection(Box<PackedCollection>),
    /// From an older version, which did not keep the place of a request.
    Request(Box<Request>),
}

#[derive(Debug, Clone)]
pub struct Item {
    pub file: String,
    /// Seconds since 1970.
    pub time: Option<i64>,
    pub content: Content,
}

impl Item {
    pub fn name(&self) -> &str {
        match &self.content {
            Content::Packed(packed) => &packed.name,
            Content::Collection(packed) => &packed.name,
            Content::Request(request) => &request.name,
        }
    }
}

impl Trash {
    pub fn new(local: &LocalStore) -> Self {
        Self(local.clone())
    }

    /// Returns the name of the file. Fails while the secrets are locked.
    pub fn add(&self, packed: &Packed) -> io::Result<String> {
        self.save(packed)
    }

    pub fn add_collection(&self, packed: &PackedCollection) -> io::Result<String> {
        self.save(packed)
    }

    fn save(&self, packed: &impl Serialize) -> io::Result<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let seconds = now.map_or(0, |time| time.as_secs());
        let file = format!("{FOLDER}{seconds}-{}.json", Uuid::new_v4());
        self.0.save(&file, packed)?;
        Ok(file)
    }

    /// The newest first. Other files of older versions are left out.
    pub fn list(&self) -> Vec<Item> {
        let mut items: Vec<_> = self
            .0
            .names(FOLDER)
            .into_iter()
            .filter_map(|file| {
                let value: serde_json::Value = self.0.load(&file)?;
                let content = if let Ok(packed) = serde_json::from_value::<Packed>(value.clone()) {
                    Content::Packed(packed)
                } else if let Ok(packed) = serde_json::from_value::<PackedCollection>(value.clone())
                {
                    Content::Collection(Box::new(packed))
                } else {
                    Content::Request(serde_json::from_value(value).ok()?)
                };
                let time = file.strip_prefix(FOLDER)?.split('-').next()?;
                Some(Item {
                    time: time.parse().ok(),
                    content,
                    file,
                })
            })
            .collect();
        items.sort_by_key(|item| std::cmp::Reverse(item.time));
        items
    }

    pub fn remove(&self, file: &str) {
        self.0.remove(file);
    }

    /// Deletes everything for good, also what the list does not show.
    pub fn clear(&self) {
        for file in self.0.names(FOLDER) {
            self.0.remove(&file);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::{
        model::{Collection, Environment},
        storage::Store,
    };

    #[test]
    fn deleted_items_are_encrypted_and_can_be_restored() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(&dir.path().join("local"));
        let trash = Trash::new(&local);
        let mut store = Store::create(dir.path(), &Collection::new("Api")).unwrap();
        let folder = store.create_folder(Path::new(""), "Users").unwrap();
        let request = Request {
            name: "Login".into(),
            url: "https://hush.io".into(),
            ..Request::default()
        };
        store.create_request(&folder, &request).unwrap();
        let environment = store.create_environment(&Environment::new("hush")).unwrap();
        store.delete(&folder, &trash).unwrap();
        store.delete_environment(&environment, &trash).unwrap();
        assert!(store.nodes().is_empty() && store.environments().is_empty());

        let items = trash.list();
        assert_eq!(items.len(), 2);
        for item in &items {
            let text = std::fs::read(local.path(&item.file.replace(".json", ".enc"))).unwrap();
            assert!(!text.windows(4).any(|part| part == b"hush"));
            let Content::Packed(packed) = &item.content else {
                panic!("not packed");
            };
            store.restore(packed).unwrap();
            trash.remove(&item.file);
        }
        assert_eq!(
            store.request(Path::new("users/login.json")).unwrap().value,
            request
        );
        assert_eq!(store.environments().len(), 1);
        assert!(trash.list().is_empty());
    }

    #[test]
    fn nothing_is_deleted_if_it_cannot_be_kept() {
        let dir = tempfile::tempdir().unwrap();
        let keys = std::sync::Arc::new(crate::key_store::MemoryKeyStore::default());
        let locked = LocalStore::new(&dir.path().join("local"), keys).unwrap();
        let mut store = Store::create(dir.path(), &Collection::new("Api")).unwrap();
        let path = store
            .create_request(Path::new(""), &Request::default())
            .unwrap();
        assert!(store.delete(&path, &Trash::new(&locked)).is_err());
        assert!(store.request(&path).is_some());
    }

    #[test]
    fn deleted_requests_of_older_versions_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("trash/20-users");
        std::fs::create_dir_all(&folder).unwrap();
        let request = Request {
            name: "Login".into(),
            ..Request::default()
        };
        let text = serde_json::to_string(&request).unwrap();
        std::fs::write(dir.path().join("trash/10-login.json"), &text).unwrap();
        std::fs::write(folder.join("login.json"), &text).unwrap();
        std::fs::write(folder.join("folder.json"), "{}").unwrap();
        let trash = Trash::new(&LocalStore::for_tests(dir.path()));
        let times: Vec<_> = trash.list().iter().map(|item| item.time).collect();
        assert_eq!(times, [Some(20), Some(10)]);
        assert!(!dir.path().join("trash/10-login.json").exists());
        trash.clear();
        assert!(!folder.join("folder.enc").exists());
    }
}
