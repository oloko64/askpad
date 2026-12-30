//! Deletes whole collections, puts them back, and removes what is kept for them on this
//! computer.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    certificates, cookies,
    local::LocalStore,
    oauth, state,
    storage::{
        COLLECTION_FILE, ENVIRONMENTS, Error, REQUESTS, Store, free_file_name, io_error, is_json,
        list,
    },
    trash::Trash,
};

type Result<T> = std::result::Result<T, Error>;

/// The collections whose local data is not deleted yet.
const WAITING_FILE: &str = "deleted.json";

/// A collection with the content of its files. Versions that only know
/// [`Packed`](crate::storage::Packed) leave it out, because the fields have other names.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackedCollection {
    pub collection: Uuid,
    pub name: String,
    /// Where it was.
    folder: PathBuf,
    /// Below the folder. An outer one comes first.
    folders: Vec<PathBuf>,
    /// Below the folder, in Base64. The file of the collection comes first.
    files: Vec<(PathBuf, String)>,
}

impl fmt::Debug for PackedCollection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PackedCollection")
            .field("folder", &self.folder)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct DeletedCollection {
    pub packed: PackedCollection,
    /// The name of the file in the trash.
    pub file: String,
    /// Whether the folder is still there, because it has files that askpad does not know.
    pub is_folder_left: bool,
}

/// A deleted collection whose local data stays until nobody can undo it any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub collection: Uuid,
    folder: PathBuf,
}

/// Moves a collection to the trash. Its local data stays until [`forget`].
pub fn delete(store: &mut Store, local: &LocalStore) -> Result<DeletedCollection> {
    store.reload()?;
    let packed = pack(store)?;
    let trash = Trash::new(local);
    let not_kept = |error: io::Error| Error::Other(format!("Could not delete it: {error}"));
    let file = trash.add_collection(&packed).map_err(not_kept)?;
    let mut waiting = waiting(local);
    waiting.retain(|other| other.collection != packed.collection);
    waiting.push(Waiting {
        collection: packed.collection,
        folder: packed.folder.clone(),
    });
    let removed = local
        .save(WAITING_FILE, &waiting)
        .map_err(not_kept)
        .and_then(|()| {
            // Without this file, it is no collection any more.
            let path = packed.folder.join(COLLECTION_FILE);
            fs::remove_file(&path).map_err(io_error("remove", &path))
        });
    if let Err(error) = removed {
        trash.remove(&file);
        let _ = stop_waiting(local, packed.collection);
        return Err(error);
    }
    packed.remove_files();
    Ok(DeletedCollection {
        is_folder_left: packed.folder.exists(),
        packed,
        file,
    })
}

fn pack(store: &Store) -> Result<PackedCollection> {
    let root = store.root();
    let mut packed = PackedCollection {
        collection: store.id(),
        name: store.collection().name.clone(),
        folder: root.to_owned(),
        folders: Vec::new(),
        files: Vec::new(),
    };
    packed.add_file(PathBuf::from(COLLECTION_FILE))?;
    for (folder, is_deep) in [(ENVIRONMENTS, false), (REQUESTS, true)] {
        let full = root.join(folder);
        match fs::symlink_metadata(&full) {
            Ok(data) if data.is_symlink() => {
                // What it points to can be anywhere, and others can use it too.
                return Err(Error::Other(format!(
                    "{} is a link. Delete it outside of askpad first",
                    full.display()
                )));
            }
            Ok(_) => packed.add_folder(Path::new(folder), is_deep)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("read", &full)(error)),
        }
    }
    Ok(packed)
}

impl PackedCollection {
    fn add_file(&mut self, path: PathBuf) -> Result<()> {
        let full = self.folder.join(&path);
        let content = fs::read(&full).map_err(io_error("read", &full))?;
        self.files.push((path, BASE64_STANDARD.encode(content)));
        Ok(())
    }

    /// Adds what askpad shows. Everything else belongs to somebody else.
    fn add_folder(&mut self, path: &Path, is_deep: bool) -> Result<()> {
        let entries = list(&self.folder.join(path))?;
        self.folders.push(path.to_owned());
        for (name, is_dir) in entries {
            let path = path.join(&name);
            if is_dir && is_deep {
                self.add_folder(&path, true)?;
            } else if !is_dir && is_json(&name) {
                self.add_file(path)?;
            }
        }
        Ok(())
    }

    /// Leaves everything that is not in the package, and the folders around it.
    fn remove_files(&self) {
        for (path, _) in &self.files {
            let _ = fs::remove_file(self.folder.join(path));
        }
        for path in self.folders.iter().rev() {
            let _ = fs::remove_dir(self.folder.join(path));
        }
        let _ = fs::remove_dir(&self.folder);
    }

    fn fits_into(&self, folder: &Path) -> bool {
        let is_free = |path: &Path| fs::symlink_metadata(folder.join(path)).is_err();
        let is_real = |path: &Path| {
            fs::symlink_metadata(folder.join(path)).map_or(true, |data| data.is_dir())
        };
        is_real(Path::new(""))
            && self.folders.iter().all(|path| is_real(path))
            && self.files.iter().all(|(path, _)| is_free(path))
    }

    /// Puts the collection back where it was, or next to it if something is there now.
    /// `other` is for a place that is gone. Returns its folder.
    pub fn restore(&self, other: &Path) -> Result<PathBuf> {
        let parent = self.folder.parent().filter(|parent| parent.is_dir());
        let parent = parent.unwrap_or(other);
        let name = self.folder.file_name().unwrap_or_default();
        let mut folder = parent.join(name);
        if !self.fits_into(&folder) {
            folder = parent.join(free_file_name(parent, &name.to_string_lossy()));
        }
        let restored = self.write_to(&folder);
        if restored.is_err() {
            Self {
                folder,
                ..self.clone()
            }
            .remove_files();
            return restored.map(|()| PathBuf::new());
        }
        Ok(folder)
    }

    fn write_to(&self, folder: &Path) -> Result<()> {
        fs::create_dir_all(folder).map_err(io_error("create", folder))?;
        for path in &self.folders {
            let full = folder.join(path);
            fs::create_dir_all(&full).map_err(io_error("create", &full))?;
        }
        // The file of the collection comes last, so that a part is never taken for a whole.
        for (path, content) in self.files.iter().rev() {
            let full = folder.join(path);
            let content = BASE64_STANDARD.decode(content);
            let content = content.map_err(|_| Error::Other("The data is damaged".into()))?;
            fs::write(&full, content).map_err(io_error("write", &full))?;
        }
        Ok(())
    }
}

/// None while the secrets are locked.
pub fn waiting(local: &LocalStore) -> Vec<Waiting> {
    local.load(WAITING_FILE).unwrap_or_default()
}

fn stop_waiting(local: &LocalStore, collection: Uuid) -> io::Result<()> {
    let mut waiting = waiting(local);
    waiting.retain(|other| other.collection != collection);
    if waiting.is_empty() {
        return local.try_remove(WAITING_FILE);
    }
    local.save(WAITING_FILE, &waiting)
}

/// Deletes the local data of a deleted collection for good. It stays if the collection is
/// there again, or if one of `roots` is a copy with the same ID.
pub fn forget(local: &LocalStore, waiting: &Waiting, roots: &[PathBuf]) -> io::Result<()> {
    let id = waiting.collection;
    let text = id.to_string();
    // Also finds the ID in a file that cannot be read, for example with a conflict.
    let is_used = |root: &PathBuf| {
        fs::read(root.join(COLLECTION_FILE))
            .is_ok_and(|content| String::from_utf8_lossy(&content).contains(&text))
    };
    if !roots.iter().chain([&waiting.folder]).any(is_used) {
        for name in [
            state::file_name(id),
            cookies::file_name(id),
            oauth::file_name(id),
            certificates::file_name(id),
        ] {
            local.try_remove(&name)?;
            local.try_remove(&name.replace(".json", ".damaged.json"))?;
        }
        local.try_remove_folder(&format!("history/{id}"))?;
    }
    stop_waiting(local, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Collection, Environment, Request},
        trash::Content,
    };

    fn collection(parent: &Path, name: &str) -> Store {
        let mut store = Store::create(parent, &Collection::new(name)).unwrap();
        let folder = store.create_folder(Path::new(""), "Users").unwrap();
        let request = Request {
            name: "Login".into(),
            url: "https://hush.io".into(),
            ..Request::default()
        };
        store.create_request(&folder, &request).unwrap();
        store.create_environment(&Environment::new("Dev")).unwrap();
        store
    }

    fn names(id: Uuid) -> [String; 5] {
        [
            state::file_name(id),
            cookies::file_name(id),
            oauth::file_name(id),
            certificates::file_name(id),
            format!("history/{id}/index.json"),
        ]
    }

    fn save_local_data(local: &LocalStore, id: Uuid) {
        for name in names(id) {
            local.save(&name, &"hush").unwrap();
        }
    }

    fn count_local_data(local: &LocalStore, id: Uuid) -> usize {
        let names = names(id);
        let files = names.iter().map(|name| name.replace(".json", ".enc"));
        files.filter(|name| local.path(name).exists()).count()
    }

    #[test]
    fn a_collection_is_deleted_and_comes_back_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(&dir.path().join("local"));
        let mut store = collection(dir.path(), "Shop");
        let before = store.clone();
        let deleted = delete(&mut store, &local).unwrap();
        assert!(!before.root().exists() && !deleted.is_folder_left);

        let items = Trash::new(&local).list();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name(), "Shop");
        let file = local.path(&items[0].file.replace(".json", ".enc"));
        let text = fs::read(file).unwrap();
        assert!(!text.windows(4).any(|part| part == b"hush"));
        let Content::Collection(packed) = &items[0].content else {
            panic!("not a collection");
        };
        assert_eq!(packed.as_ref(), &deleted.packed);
        assert!(!format!("{packed:?}").contains("Login"));
        // Older versions leave it out.
        let json = serde_json::to_value(packed).unwrap();
        assert!(serde_json::from_value::<crate::storage::Packed>(json.clone()).is_err());
        assert!(serde_json::from_value::<Request>(json).is_err());

        let root = packed.restore(dir.path()).unwrap();
        assert_eq!(Store::load(&root).unwrap(), before);
    }

    #[test]
    fn a_place_that_is_taken_or_gone_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(&dir.path().join("local"));
        let parent = dir.path().join("collections");
        let mut store = collection(&parent, "Shop");
        let packed = delete(&mut store, &local).unwrap().packed;
        let other = collection(&parent, "Shop");
        let root = packed.restore(dir.path()).unwrap();
        assert_eq!(root, parent.join("shop-2"));
        assert_eq!(Store::load(other.root()).unwrap(), other);

        fs::remove_dir_all(&parent).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        assert_eq!(packed.restore(&elsewhere).unwrap(), elsewhere.join("shop"));
    }

    #[test]
    fn files_that_askpad_does_not_know_stay() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(&dir.path().join("local"));
        let mut store = collection(dir.path(), "Shop");
        let root = store.root().to_owned();
        let foreign = [
            "README.md",
            ".git/config",
            "data/a.json",
            "requests/users/notes.md",
            "requests/.hidden.json",
            "environments/old/a.json",
        ];
        for file in foreign {
            fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            fs::write(root.join(file), "mine").unwrap();
        }
        let deleted = delete(&mut store, &local).unwrap();
        assert!(deleted.is_folder_left);
        for file in foreign {
            assert_eq!(fs::read_to_string(root.join(file)).unwrap(), "mine");
        }
        for file in [
            COLLECTION_FILE,
            "requests/users/login.json",
            "requests/users/folder.json",
            "environments/dev.json",
        ] {
            assert!(!root.join(file).exists(), "{file}");
        }
        // It fits between the files that stayed.
        assert_eq!(deleted.packed.restore(dir.path()).unwrap(), root);
        assert!(root.join("requests/users/login.json").exists());
        assert_eq!(fs::read_to_string(root.join("README.md")).unwrap(), "mine");
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(&dir.path().join("local"));
        let mut store = collection(dir.path(), "Shop");
        let requests = store.root().join(REQUESTS);
        let elsewhere = dir.path().join("elsewhere");
        fs::rename(&requests, &elsewhere).unwrap();
        symlink(&elsewhere, &requests).unwrap();
        assert!(delete(&mut store, &local).is_err());
        assert!(store.root().join(COLLECTION_FILE).exists());
        assert!(Trash::new(&local).list().is_empty());

        fs::remove_file(&requests).unwrap();
        let packed = delete(&mut store, &local).unwrap().packed;
        fs::create_dir(store.root()).unwrap();
        symlink(&elsewhere, store.root().join(ENVIRONMENTS)).unwrap();
        let root = packed.restore(dir.path()).unwrap();
        assert_eq!(root, dir.path().join("shop-2"));
        assert!(!elsewhere.join("dev.json").exists());
    }

    #[test]
    fn nothing_is_deleted_if_the_trash_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let keys = std::sync::Arc::new(crate::key_store::MemoryKeyStore::default());
        let locked = LocalStore::new(&dir.path().join("local"), keys).unwrap();
        let mut store = collection(dir.path(), "Shop");
        assert!(delete(&mut store, &locked).is_err());

        let local = LocalStore::for_tests(&dir.path().join("other"));
        fs::write(local.path("trash"), "in the way").unwrap();
        assert!(delete(&mut store, &local).is_err());
        assert_eq!(waiting(&local), []);
        assert_eq!(Store::load(store.root()).unwrap(), store);
    }

    #[test]
    fn local_data_is_deleted_only_for_this_collection() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(&dir.path().join("local"));
        let mut store = collection(dir.path(), "Shop");
        let other = collection(dir.path(), "Other");
        for id in [store.id(), other.id()] {
            save_local_data(&local, id);
        }
        delete(&mut store, &local).unwrap();
        assert_eq!(count_local_data(&local, store.id()), 5);
        // Another start finds it too.
        let found = waiting(&local);
        assert_eq!(found.len(), 1);
        let roots = [other.root().to_owned()];
        forget(&local, &found[0], &roots).unwrap();
        assert_eq!(count_local_data(&local, store.id()), 0);
        let history = format!("history/{}", store.id());
        assert!(!local.path(&history).exists());
        assert_eq!(count_local_data(&local, other.id()), 5);
        assert_eq!(waiting(&local), []);
    }

    #[test]
    fn local_data_stays_if_the_collection_or_a_copy_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalStore::for_tests(&dir.path().join("local"));
        let mut store = collection(dir.path(), "Shop");
        save_local_data(&local, store.id());
        let copy = dir.path().join("copy");
        fs::create_dir(&copy).unwrap();
        let text = fs::read_to_string(store.root().join(COLLECTION_FILE)).unwrap();
        // Also if it cannot be read.
        fs::write(copy.join(COLLECTION_FILE), format!("<<<<<<< ours\n{text}")).unwrap();

        let packed = delete(&mut store, &local).unwrap().packed;
        forget(&local, &waiting(&local)[0], std::slice::from_ref(&copy)).unwrap();
        assert_eq!(count_local_data(&local, store.id()), 5);
        assert_eq!(waiting(&local), []);

        // For example after "Undo", or if askpad stopped before it removed a file.
        fs::remove_dir_all(&copy).unwrap();
        packed.restore(dir.path()).unwrap();
        let again = delete(&mut store, &local).unwrap().packed;
        let found = waiting(&local);
        again.restore(dir.path()).unwrap();
        forget(&local, &found[0], &[]).unwrap();
        assert_eq!(count_local_data(&local, store.id()), 5);
    }
}
