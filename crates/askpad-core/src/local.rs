//! Data that stays on this computer: open tabs, secrets, history and the trash.
//! Files are readable only by the current user.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Serialize, de::DeserializeOwned};

/// Where new collections go until the user chooses another place.
pub fn default_collections_dir() -> PathBuf {
    let dirs = directories::UserDirs::new();
    let documents = dirs.as_ref().and_then(|dirs| dirs.document_dir());
    let home = dirs.as_ref().map(directories::UserDirs::home_dir);
    documents
        .or(home)
        .map_or_else(|| PathBuf::from("askpad"), |dir| dir.join("askpad"))
}

#[derive(Debug, Clone)]
pub struct LocalStore {
    root: PathBuf,
}

impl LocalStore {
    /// The usual place for the data of an app on this system.
    pub fn for_user() -> io::Result<Self> {
        let dirs = directories::ProjectDirs::from("", "", "askpad")
            .ok_or_else(|| io::Error::other("The home folder is unknown"))?;
        Self::new(dirs.data_local_dir())
    }

    pub fn new(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            root: root.to_owned(),
        })
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn trash(&self) -> PathBuf {
        self.root.join("trash")
    }

    /// Reads a file. `None` if it does not exist or cannot be understood. In the
    /// second case it is kept under another name, so nothing is lost.
    pub fn load<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let path = self.path(name);
        let text = fs::read_to_string(&path).ok()?;
        let value = serde_json::from_str(&text).ok();
        if value.is_none() {
            let _ = fs::rename(&path, path.with_extension("damaged.json"));
        }
        value
    }

    /// Deletes a file. Nothing happens if there is none.
    pub fn remove(&self, name: &str) {
        let _ = fs::remove_file(self.path(name));
    }

    pub fn save<T: Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        let path = self.path(name);
        let dir = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(dir)?;
        // Temporary files are created with access for the owner only.
        let mut file = tempfile::Builder::new()
            .prefix(".askpad-")
            .tempfile_in(dir)?;
        file.write_all(&serde_json::to_vec_pretty(value)?)?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_loads() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(&dir.path().join("askpad")).unwrap();
        assert_eq!(store.load::<Vec<u32>>("a/b.json"), None);
        store.save("a/b.json", &[1, 2]).unwrap();
        assert_eq!(store.load("a/b.json"), Some(vec![1, 2]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mode = fs::metadata(store.path("a/b.json")).unwrap().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn keeps_damaged_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path()).unwrap();
        fs::write(store.path("x.json"), "{").unwrap();
        assert_eq!(store.load::<Vec<u32>>("x.json"), None);
        assert_eq!(
            fs::read_to_string(store.path("x.damaged.json")).unwrap(),
            "{"
        );
    }
}
