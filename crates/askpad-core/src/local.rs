//! Data that stays on this computer: open tabs, secrets, history and the trash.
//! Files are readable only by the current user and always encrypted. They end in `.enc`
//! instead of `.json`, so that older versions of askpad do not take them for empty files
//! and replace them.
//!
//! A change of the protection makes a new key and encrypts every file again. The new
//! header, which also has the old key, is written first. So a change that was
//! interrupted can continue, and an old `vault.json` opens nothing afterwards.

use std::{
    fmt, fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    key_store::{Failure, KeyStore, SystemKeyStore},
    vault::{Error, Header, Key, Previous, password_problem},
};

/// Never encrypted, because it is needed before the key.
pub const PREFERENCES_FILE: &str = "preferences.json";
const VAULT_FILE: &str = "vault.json";
const TEMPORARY: &str = ".askpad-";
const PLAIN: &str = ".json";
const ENCRYPTED: &str = ".enc";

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
enum Lock {
    Locked,
    Unlocked(Arc<Key>),
}

/// What is needed to open the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// Nothing was encrypted yet.
    New,
    KeyStore,
    Password,
    Both,
}

impl Protection {
    pub fn has_password(self) -> bool {
        matches!(self, Self::Password | Self::Both)
    }
}

#[derive(Debug, Clone)]
pub struct LocalStore {
    root: PathBuf,
    lock: Lock,
    protection: Protection,
    keys: Arc<dyn KeyStore>,
}

/// What the user should know after the files were opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// The files are encrypted for the first time.
    Encrypted,
    /// The key store now protects them together with the password.
    KeyStoreAdded,
    /// The key store could protect them too, but the user did not want that yet.
    KeyStoreFound,
    /// The password was enough, but the key store could not be added.
    KeyStoreFailed(String),
}

#[derive(Debug)]
pub struct Opened {
    pub store: LocalStore,
    pub note: Option<Note>,
}

/// Changing the protection did not work.
#[derive(Debug)]
pub struct Failed {
    pub error: Error,
    /// What must be used from now on.
    pub store: LocalStore,
}

/// Called before every change on disk. Tests use it to stop at any point.
type Step<'a> = &'a mut dyn FnMut() -> io::Result<()>;

fn other(error: impl fmt::Display) -> Error {
    Error::Other(error.to_string())
}

impl LocalStore {
    /// The usual place for the data of an app on this system.
    pub fn for_user() -> io::Result<Self> {
        let dirs = directories::ProjectDirs::from("", "", "askpad")
            .ok_or_else(|| io::Error::other("The home folder is unknown"))?;
        Self::new(dirs.data_local_dir(), Arc::new(SystemKeyStore))
    }

    /// Always locked at first.
    pub fn new(root: &Path, keys: Arc<dyn KeyStore>) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        }
        let mut store = Self {
            root: root.to_owned(),
            lock: Lock::Locked,
            protection: Protection::New,
            keys,
        };
        if store.path(VAULT_FILE).try_exists()? {
            // Without a readable header, asking for the password is as good as anything.
            let header = store.header();
            store.protection = header.map_or(Protection::Password, |header| protection(&header));
        }
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn is_locked(&self) -> bool {
        matches!(self.lock, Lock::Locked)
    }

    pub fn protection(&self) -> Protection {
        self.protection
    }

    /// Reads a file. `None` if it does not exist, is locked or cannot be understood.
    /// In the last case it is kept under another name, so nothing is lost.
    pub fn load<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let key = match &self.lock {
            Lock::Locked => return None,
            Lock::Unlocked(key) => key,
        };
        let name = encrypted_name(name);
        let path = self.path(&name);
        let data = fs::read(&path).ok()?;
        let value = key
            .decrypt(&name, &data)
            .ok()
            .and_then(|plain| serde_json::from_slice(&plain).ok());
        // After a change in another window, the file is fine and only the key is old.
        if value.is_none() && self.current_key().is_ok() {
            let _ = fs::rename(&path, path.with_extension("damaged.enc"));
        }
        value
    }

    /// Reads a file that is never encrypted.
    pub fn load_plain<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let path = self.path(name);
        let text = Zeroizing::new(fs::read_to_string(&path).ok()?);
        let value = serde_json::from_str(&text).ok();
        if value.is_none() {
            let _ = fs::rename(&path, path.with_extension("damaged.json"));
        }
        value
    }

    /// Deletes a file. Nothing happens if there is none or if it is locked.
    pub fn remove(&self, name: &str) {
        let _ = self.try_remove(name);
    }

    /// Like [`LocalStore::remove`], for a file that must be gone afterwards.
    pub(crate) fn try_remove(&self, name: &str) -> io::Result<()> {
        self.current_key()?;
        remove_if_there(&self.path(&encrypted_name(name)))
    }

    /// Deletes a folder with everything in it.
    pub(crate) fn try_remove_folder(&self, name: &str) -> io::Result<()> {
        self.current_key()?;
        match fs::remove_dir_all(self.path(name)) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    pub fn save<T: Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        let key = self.current_key()?;
        let plain = Zeroizing::new(serde_json::to_vec_pretty(value)?);
        let name = encrypted_name(name);
        let data = key.encrypt(&name, &plain).map_err(io::Error::other)?;
        self.write(&name, &data, false)
    }

    /// Writes a file that is never encrypted, so it must not hold a secret.
    pub fn save_plain<T: Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        self.write(name, &serde_json::to_vec_pretty(value)?, false)
    }

    /// Another window can change the protection at any time. Writing anyway would leave
    /// data behind that nobody can read.
    fn current_key(&self) -> io::Result<&Key> {
        let Lock::Unlocked(key) = &self.lock else {
            return Err(io::Error::other("The secrets are locked"));
        };
        if self.header().is_ok_and(|header| header.id == key.id) {
            Ok(key)
        } else {
            Err(io::Error::other(
                "The protection was changed in another window. Restart askpad",
            ))
        }
    }

    fn write(&self, name: &str, data: &[u8], sync: bool) -> io::Result<()> {
        let path = self.path(name);
        let dir = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(dir)?;
        // Temporary files are created with access for the owner only.
        let mut file = tempfile::Builder::new()
            .prefix(TEMPORARY)
            .tempfile_in(dir)?;
        file.write_all(data)?;
        if sync {
            file.as_file().sync_all()?;
        }
        crate::files::replace(file, &path)?;
        #[cfg(unix)]
        if sync {
            fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    }

    fn header(&self) -> Result<Header, Error> {
        let text = fs::read(self.path(VAULT_FILE)).map_err(other)?;
        serde_json::from_slice(&text).map_err(|_| Error::Damaged)
    }

    fn write_header(&self, header: &Header) -> io::Result<()> {
        self.write(VAULT_FILE, &serde_json::to_vec_pretty(header)?, true)
    }

    /// Never replaces a header, since another window can write its own at the same time.
    fn create_header(&self, header: &Header) -> io::Result<()> {
        let mut file = tempfile::Builder::new()
            .prefix(TEMPORARY)
            .tempfile_in(&self.root)?;
        file.write_all(&serde_json::to_vec_pretty(header)?)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(self.path(VAULT_FILE))?;
        #[cfg(unix)]
        fs::File::open(&self.root)?.sync_all()?;
        Ok(())
    }

    fn unlocked(&self, key: Key, protection: Protection) -> Self {
        Self {
            lock: Lock::Unlocked(Arc::new(key)),
            protection,
            ..self.clone()
        }
    }

    /// The state that is on the disk now.
    fn locked(&self) -> Self {
        Self::new(&self.root, Arc::clone(&self.keys)).unwrap_or_else(|_| Self {
            lock: Lock::Locked,
            ..self.clone()
        })
    }

    /// Makes a second key and checks that the key store really keeps it.
    fn new_store_key(&self) -> Result<Key, Error> {
        let key = Key::generate();
        self.keys.save(key.id, key.bytes())?;
        match self.keys.load(key.id)? {
            Some(saved) if *saved == key.bytes() => Ok(key),
            _ => Err(Failure::NoAnswer("it does not keep the key".into()).into()),
        }
    }

    fn store_key(&self, header: &Header) -> Result<Option<Key>, Error> {
        let Some(id) = header.store else {
            return Ok(None);
        };
        let bytes = self.keys.load(id)?.ok_or(Error::KeyMissing)?;
        Key::from_bytes(id, &bytes).map(Some)
    }

    /// Opens the files without a password. The first time, this makes a key and encrypts
    /// what older versions left readable.
    pub fn open(&self) -> Result<Opened, Error> {
        self.open_in_steps(&mut || Ok(()))
    }

    fn open_in_steps(&self, step: Step) -> Result<Opened, Error> {
        let store = self.locked();
        match store.protection {
            Protection::New => store.create(None, step),
            Protection::KeyStore => {
                let header = store.header()?;
                let key = header.unlock(store.store_key(&header)?.as_ref(), None)?;
                let store = store.finish(header, key, step)?;
                Ok(Opened { store, note: None })
            }
            Protection::Password | Protection::Both => Err(Error::WrongPassword),
        }
    }

    /// Encrypts everything with a password, on a computer without a key store.
    pub fn create_with_password(&self, password: &str) -> Result<Opened, Error> {
        self.create(Some(password), &mut || Ok(()))
    }

    fn create(&self, password: Option<&str>, step: Step) -> Result<Opened, Error> {
        if let Some(problem) = password.and_then(password_problem) {
            return Err(Error::WeakPassword(problem));
        }
        // These need a key that exists somewhere else, so a new one would lose them.
        if !self.files(ENCRYPTED).map_err(other)?.is_empty() {
            return Err(Error::Foreign);
        }
        let store_key = match self.new_store_key() {
            Ok(key) => Some(key),
            Err(Error::KeyStore(Failure::Missing)) if password.is_some() => None,
            Err(error) => return Err(error),
        };
        let key = Key::generate();
        let header = Header::protect(&key, store_key.as_ref(), password, None)?;
        if let Err(error) = step().and_then(|()| self.create_header(&header)) {
            // The header can be there although this failed.
            if self.header().map_or(true, |found| found.id != key.id) {
                if let Some(store_key) = store_key {
                    let _ = self.keys.delete(store_key.id);
                }
                // Another window was faster, so its key is used.
                let store = self.locked();
                return match store.protection {
                    Protection::KeyStore if password.is_none() => store.open_in_steps(step),
                    _ => Err(other(error)),
                };
            }
        }
        let store = self.finish(header, key, step)?;
        let note = Some(Note::Encrypted);
        Ok(Opened { store, note })
    }

    /// Opens the files with the password. Files of older versions get the protection of
    /// the key store too.
    pub fn unlock(&self, password: &str) -> Result<Opened, Error> {
        self.unlock_in_steps(password, &mut || Ok(()))
    }

    fn unlock_in_steps(&self, password: &str, step: Step) -> Result<Opened, Error> {
        let store = self.locked();
        let header = store.header()?;
        let key = header.unlock(store.store_key(&header)?.as_ref(), Some(password))?;
        store.check_files(&header, &key)?;
        if header.is_old() {
            return match store.new_store_key() {
                Ok(second) => {
                    let store = store
                        .change(&header, key, Some(second), Some(password), step)
                        .map_err(|failed| failed.error)?;
                    let note = Some(Note::KeyStoreAdded);
                    Ok(Opened { store, note })
                }
                Err(error) => {
                    let store = store.finish(header, key, step)?;
                    let note = match error {
                        Error::KeyStore(Failure::Missing) => None,
                        error => Some(Note::KeyStoreFailed(error.to_string())),
                    };
                    Ok(Opened { store, note })
                }
            };
        }
        let can_add = header.store.is_none() && store.keys.check().is_ok();
        let store = store.finish(header, key, step)?;
        let note = can_add.then_some(Note::KeyStoreFound);
        Ok(Opened { store, note })
    }

    /// Adds a password to the key store.
    pub fn set_password(&self, password: &str) -> Result<Self, Failed> {
        self.set_password_in_steps(password, &mut || Ok(()))
    }

    fn set_password_in_steps(&self, password: &str, step: Step) -> Result<Self, Failed> {
        let checked = self.current_key().map_err(other).and_then(|key| {
            if let Some(problem) = password_problem(password) {
                return Err(Error::WeakPassword(problem));
            }
            if self.protection != Protection::KeyStore {
                return Err(other("There is a password already"));
            }
            Ok((self.header()?, key.copy(), self.new_store_key()?))
        });
        let (header, key, second) = checked.map_err(|error| self.failed(error))?;
        self.change(&header, key, Some(second), Some(password), step)
    }

    pub fn change_password(&self, old: &str, new: &str) -> Result<Self, Failed> {
        if let Some(problem) = password_problem(new) {
            return Err(self.failed(Error::WeakPassword(problem)));
        }
        let (header, key) = self.confirmed(old)?;
        let second = match header.store {
            Some(_) => Some(self.new_store_key().map_err(|error| self.failed(error))?),
            None => None,
        };
        self.change(&header, key, second, Some(new), &mut || Ok(()))
    }

    /// Leaves only the key store. The files stay encrypted all the time.
    pub fn remove_password(&self, password: &str) -> Result<Self, Failed> {
        self.remove_password_in_steps(password, &mut || Ok(()))
    }

    fn remove_password_in_steps(&self, password: &str, step: Step) -> Result<Self, Failed> {
        let (header, key) = self.confirmed(password)?;
        if header.store.is_none() {
            return Err(self.failed(other(
                "Without the key store, only the password protects your secrets",
            )));
        }
        let second = self.new_store_key().map_err(|error| self.failed(error))?;
        self.change(&header, key, Some(second), None, step)
    }

    /// Adds the key store to a password that was set without one.
    pub fn add_key_store(&self, password: &str) -> Result<Self, Failed> {
        let (header, key) = self.confirmed(password)?;
        let second = self.new_store_key().map_err(|error| self.failed(error))?;
        self.change(&header, key, Some(second), Some(password), &mut || Ok(()))
    }

    /// Checks the password again, although the files are open.
    fn confirmed(&self, password: &str) -> Result<(Header, Key), Failed> {
        let open = || {
            self.current_key().map_err(other)?;
            let header = self.header()?;
            let key = header.unlock(self.store_key(&header)?.as_ref(), Some(password))?;
            Ok((header, key))
        };
        open().map_err(|error| self.failed(error))
    }

    fn failed(&self, error: Error) -> Failed {
        Failed {
            error,
            store: self.clone(),
        }
    }

    /// Replaces the key and what protects it.
    fn change(
        &self,
        old: &Header,
        key: Key,
        second: Option<Key>,
        password: Option<&str>,
        step: Step,
    ) -> Result<Self, Failed> {
        let old_id = key.id;
        let previous = Previous {
            key,
            store: old.store,
        };
        let key = Key::generate();
        let written =
            Header::protect(&key, second.as_ref(), password, Some(&previous)).and_then(|header| {
                step()
                    .and_then(|()| self.write_header(&header))
                    .map_err(other)?;
                Ok(header)
            });
        match written {
            Ok(header) => self.finish(header, key, step).map_err(|error| Failed {
                error,
                store: self.locked(),
            }),
            Err(error) => {
                // Only if the old header is certainly still there, nothing needs the new
                // key.
                if self.header().is_ok_and(|header| header.id == old_id) {
                    if let Some(second) = second {
                        let _ = self.keys.delete(second.id);
                    }
                    return Err(self.failed(error));
                }
                let store = self.locked();
                Err(Failed { error, store })
            }
        }
    }

    /// Does what is left to do after the header was written, now or after a restart.
    fn finish(&self, mut header: Header, key: Key, step: Step) -> Result<Self, Error> {
        self.check_files(&header, &key)?;
        let previous = header.previous(&key)?;
        if let Some(previous) = &previous {
            self.encrypt_again(&previous.key, &key, step)
                .map_err(other)?;
        }
        self.encrypt_files(&key, step).map_err(other)?;
        let old_second = previous.and_then(|previous| previous.store);
        // If this fails, the header stays as it is, and the next start tries it again.
        let is_deleted = old_second.is_none_or(|id| self.keys.delete(id).is_ok());
        if !header.is_finished() && is_deleted {
            header.finish();
            step().map_err(other)?;
            self.write_header(&header).map_err(other)?;
        }
        Ok(self.unlocked(key, protection(&header)))
    }

    /// Makes sure that the key belongs to the files. Otherwise, every file would look
    /// damaged.
    fn check_files(&self, header: &Header, key: &Key) -> Result<(), Error> {
        let previous = header.previous(key)?;
        let mut files = self.files(ENCRYPTED).map_err(other)?;
        files.retain(|name| !name.contains("damaged"));
        let is_ours = |name: &String| {
            fs::read(self.path(name)).is_ok_and(|data| {
                let mut keys = std::iter::once(key).chain(previous.as_ref().map(|old| &old.key));
                keys.any(|key| key.decrypt(name, &data).is_ok())
            })
        };
        if files.is_empty() || files.iter().any(is_ours) {
            Ok(())
        } else {
            Err(Error::Foreign)
        }
    }

    /// The way out if the key is lost. Deletes everything that is encrypted.
    pub fn forget_encrypted(&self) -> io::Result<Self> {
        let second = self.header().ok().and_then(|header| header.store);
        for name in self.files(ENCRYPTED)? {
            remove_if_there(&self.path(&name))?;
        }
        remove_if_there(&self.path(VAULT_FILE))?;
        if let Some(second) = second {
            let _ = self.keys.delete(second);
        }
        Ok(self.locked())
    }

    fn encrypt_again(&self, old: &Key, new: &Key, step: Step) -> io::Result<()> {
        for name in self.files(ENCRYPTED)? {
            let data = fs::read(self.path(&name))?;
            if new.decrypt(&name, &data).is_ok() {
                continue;
            }
            // Not readable with a key that exists.
            let Ok(plain) = old.decrypt(&name, &data) else {
                continue;
            };
            let data = new.encrypt(&name, &plain).map_err(io::Error::other)?;
            step()?;
            self.write(&name, &data, true)?;
        }
        Ok(())
    }

    /// Encrypts the files that older versions left readable.
    fn encrypt_files(&self, key: &Key, step: Step) -> io::Result<()> {
        for name in self.files(PLAIN)? {
            let plain = Zeroizing::new(fs::read(self.path(&name))?);
            let mut target = encrypted_name(&name);
            match fs::read(self.path(&target)) {
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
                Ok(data) => match key.decrypt(&target, &data) {
                    // Only deleting the readable file was left to do.
                    Ok(existing) if *existing == *plain => {
                        step()?;
                        remove_if_there(&self.path(&name))?;
                        continue;
                    }
                    Ok(_) => target = new_name(&target, "backup"),
                    // From a key that is gone.
                    Err(_) => {
                        let old = new_name(&target, "damaged");
                        step()?;
                        fs::rename(self.path(&target), self.path(&old))?;
                    }
                },
            }
            let data = key.encrypt(&target, &plain).map_err(io::Error::other)?;
            step()?;
            self.write(&target, &data, true)?;
            step()?;
            remove_if_there(&self.path(&name))?;
        }
        Ok(())
    }

    /// Names of the files that must be encrypted. A crash can leave temporary
    /// files with readable data behind, which are deleted.
    fn files(&self, ending: &str) -> io::Result<Vec<String>> {
        self.search("", ending, true)
    }

    /// The names for [`LocalStore::load`] of the files in a folder, which ends in a slash.
    pub fn names(&self, folder: &str) -> Vec<String> {
        let files = self.search(folder, ENCRYPTED, false).unwrap_or_default();
        let files = files.iter().filter(|name| !name.contains("damaged"));
        files.map(|name| name.replace(ENCRYPTED, PLAIN)).collect()
    }

    fn search(&self, start: &str, ending: &str, clean: bool) -> io::Result<Vec<String>> {
        let mut found = Vec::new();
        let mut folders = vec![start.to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(self.path(&folder))? {
                let entry = entry?;
                let Ok(file) = entry.file_name().into_string() else {
                    continue;
                };
                let kind = entry.file_type()?;
                let name = format!("{folder}{file}");
                if kind.is_dir() {
                    folders.push(format!("{name}/"));
                } else if kind.is_file() && file.starts_with(TEMPORARY) {
                    if clean {
                        remove_if_there(&entry.path())?;
                    }
                } else if kind.is_file()
                    && file.ends_with(ending)
                    && ![VAULT_FILE, PREFERENCES_FILE].contains(&name.as_str())
                {
                    found.push(name);
                }
            }
        }
        found.sort();
        Ok(found)
    }
}

fn protection(header: &Header) -> Protection {
    match (header.store.is_some(), header.has_password()) {
        (true, true) => Protection::Both,
        (true, false) => Protection::KeyStore,
        (false, _) => Protection::Password,
    }
}

fn new_name(name: &str, label: &str) -> String {
    let stem = name.trim_end_matches(ENCRYPTED);
    format!("{stem}.{label}-{}{ENCRYPTED}", Uuid::new_v4())
}

fn encrypted_name(name: &str) -> String {
    name.trim_end_matches(PLAIN).to_owned() + ENCRYPTED
}

fn remove_if_there(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
#[cfg(test)]
impl LocalStore {
    /// An open store for the tests of other modules.
    pub(crate) fn for_tests(root: &Path) -> Self {
        let keys = Arc::new(crate::key_store::MemoryKeyStore::default());
        Self::new(root, keys).unwrap().open().unwrap().store
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{key_store::MemoryKeyStore, vault::Conversion};

    const PASSWORD: &str = "correct horse battery";
    const OTHER: &str = "lampe gurke segel";
    const SECRET: &str = "hush-hush";
    const NAMES: [&str; 3] = ["session.json", "collections/a.json", "history/b/index.json"];

    struct Computer {
        dir: tempfile::TempDir,
        keys: Arc<MemoryKeyStore>,
    }

    impl Computer {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                keys: Arc::default(),
            }
        }

        fn without_key_store() -> Self {
            let computer = Self::new();
            computer.keys.fail(Some(Failure::Missing));
            computer
        }

        /// What a start of the app sees.
        fn start(&self) -> LocalStore {
            LocalStore::new(self.dir.path(), self.keys.clone()).unwrap()
        }

        /// Files like those of an older version, with a secret in each of them.
        fn fill_readable(&self) {
            for name in NAMES {
                let path = self.dir.path().join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, serde_json::to_string(&[SECRET, name]).unwrap()).unwrap();
            }
            fs::write(self.dir.path().join("cookies.damaged.json"), SECRET).unwrap();
            let store = self.start();
            store.save_plain(PREFERENCES_FILE, &["dark"]).unwrap();
        }

        fn filled(&self) -> LocalStore {
            self.fill_readable();
            let store = self.start().open().unwrap().store;
            check_content(&store);
            store
        }

        /// The files of a version that only knew the password.
        fn filled_by_old_version(&self, conversion: Option<Conversion>) {
            self.fill_readable();
            let key = Key::generate();
            let store = self.start();
            store.encrypt_files(&key, &mut || Ok(())).unwrap();
            let mut header = Header::protect(&key, None, Some(PASSWORD), None).unwrap();
            header.make_old(conversion);
            store.write_header(&header).unwrap();
        }

        fn vault(&self) -> Vec<u8> {
            fs::read(self.dir.path().join(VAULT_FILE)).unwrap()
        }

        fn readable_files(&self) -> Vec<PathBuf> {
            readable_files(self.dir.path())
        }
    }

    fn readable_files(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(readable_files(&path));
            } else if String::from_utf8_lossy(&fs::read(&path).unwrap()).contains(SECRET) {
                found.push(path);
            }
        }
        found
    }

    fn check_content(store: &LocalStore) {
        for name in NAMES {
            let content = store.load::<Vec<String>>(name).expect(name);
            assert_eq!(content, [SECRET, name]);
        }
        let preferences = store.load_plain::<Vec<String>>(PREFERENCES_FILE);
        assert_eq!(preferences.unwrap(), ["dark"]);
    }

    const NOTHING: [PathBuf; 0] = [];

    #[test]
    fn everything_is_encrypted_from_the_first_start() {
        let computer = Computer::new();
        let opened = computer.start().open().unwrap();
        assert_eq!(opened.note, Some(Note::Encrypted));
        let store = opened.store;
        assert_eq!(store.protection(), Protection::KeyStore);
        assert_eq!(store.load::<Vec<String>>("a/b.json"), None);
        store.save("a/b.json", &[SECRET]).unwrap();
        assert_eq!(computer.readable_files(), NOTHING);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mode = fs::metadata(store.path("a/b.enc")).unwrap().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let again = computer.start();
        assert!(again.is_locked());
        let again = again.open().unwrap();
        assert_eq!(again.note, None);
        assert_eq!(
            again.store.load::<Vec<String>>("a/b.json").unwrap(),
            [SECRET]
        );
        assert_eq!(computer.keys.ids().len(), 1);
    }

    #[test]
    fn readable_files_of_older_versions_are_encrypted() {
        let computer = Computer::new();
        computer.fill_readable();
        fs::write(computer.dir.path().join("collections/.askpad-x"), SECRET).unwrap();
        assert_eq!(computer.readable_files().len(), 5);
        check_content(&computer.start().open().unwrap().store);
        assert_eq!(computer.readable_files(), NOTHING);
    }

    #[test]
    fn a_password_needs_the_key_store_too() {
        let computer = Computer::new();
        let store = computer.filled().set_password(PASSWORD).unwrap();
        assert_eq!(store.protection(), Protection::Both);
        check_content(&store);

        // Only the key store.
        assert_eq!(computer.start().open().unwrap_err(), Error::WrongPassword);
        let error = |password| computer.start().unlock(password).unwrap_err();
        assert_eq!(error("wrong"), Error::WrongPassword);
        check_content(&computer.start().unlock(PASSWORD).unwrap().store);
        // Only the password, for example on another computer.
        computer.keys.clear();
        assert_eq!(error(PASSWORD), Error::KeyMissing);
        assert_eq!(error("wrong"), Error::KeyMissing);
    }

    #[test]
    fn without_a_key_store_a_password_is_needed() {
        let computer = Computer::without_key_store();
        computer.fill_readable();
        let missing = Error::KeyStore(Failure::Missing);
        assert_eq!(computer.start().open().unwrap_err(), missing);
        assert!(computer.start().save("new.json", &[SECRET]).is_err());
        assert!(!computer.dir.path().join(VAULT_FILE).exists());

        let weak = computer.start().create_with_password("12345678");
        assert!(matches!(weak.unwrap_err(), Error::WeakPassword(_)));
        let store = computer.start().create_with_password(PASSWORD).unwrap();
        assert_eq!(store.store.protection(), Protection::Password);
        assert_eq!(computer.readable_files(), NOTHING);
        let opened = computer.start().unlock(PASSWORD).unwrap();
        assert_eq!(opened.note, None);
        check_content(&opened.store);
    }

    #[test]
    fn easy_passwords_are_never_accepted() {
        let computer = Computer::new();
        let store = computer.filled();
        let is_weak = |error| matches!(error, Error::WeakPassword(_));
        assert!(is_weak(store.set_password("12345678").unwrap_err().error));
        let store = store.set_password(PASSWORD).unwrap();
        let failed = store.change_password(PASSWORD, "password").unwrap_err();
        assert!(is_weak(failed.error));
        check_content(&computer.start().unlock(PASSWORD).unwrap().store);
    }

    #[test]
    fn a_locked_key_store_never_leads_to_a_new_key() {
        let locked = || Some(Failure::NoAnswer("locked".into()));
        let computer = Computer::new();
        computer.keys.fail(locked());
        for result in [
            computer.start().open(),
            computer.start().create_with_password(PASSWORD),
        ] {
            assert!(matches!(result.unwrap_err(), Error::KeyStore(_)));
        }
        computer.keys.fail(None);
        computer.filled();
        let vault = computer.vault();

        computer.keys.fail(locked());
        let error = computer.start().open().unwrap_err();
        assert!(error.to_string().contains("locked"));
        let missing = Error::KeyStore(Failure::Missing);
        computer.keys.fail(Some(Failure::Missing));
        assert_eq!(computer.start().open().unwrap_err(), missing);
        assert!(computer.start().create_with_password(PASSWORD).is_err());
        assert_eq!(computer.vault(), vault);
        computer.keys.fail(None);
        check_content(&computer.start().open().unwrap().store);

        // Some key stores do not say that they are locked, but that the key is missing.
        let empty = Computer {
            dir: computer.dir,
            keys: Arc::default(),
        };
        assert_eq!(empty.start().open().unwrap_err(), Error::KeyMissing);
        assert_eq!(empty.vault(), vault);
        assert_eq!(empty.keys.ids(), [] as [Uuid; 0]);
        // The same without the file that names the key.
        fs::remove_file(empty.dir.path().join(VAULT_FILE)).unwrap();
        assert_eq!(empty.start().open().unwrap_err(), Error::Foreign);
        let result = empty.start().create_with_password(PASSWORD);
        assert_eq!(result.unwrap_err(), Error::Foreign);
        assert!(!empty.dir.path().join(VAULT_FILE).exists());
    }

    #[test]
    fn old_passwords_stay_and_get_the_key_store() {
        for conversion in [
            None,
            Some(Conversion::Encrypting),
            Some(Conversion::Decrypting),
        ] {
            let computer = Computer::new();
            computer.filled_by_old_version(conversion);
            if conversion.is_some() {
                // It was interrupted between writing one file and deleting the other.
                let text = serde_json::to_string(&[SECRET, NAMES[0]]).unwrap();
                fs::write(computer.dir.path().join(NAMES[0]), text).unwrap();
            }
            let old_vault = computer.vault();
            let error = computer.start().unlock("wrong").unwrap_err();
            assert_eq!(error, Error::WrongPassword);
            assert_eq!(computer.vault(), old_vault);

            let opened = computer.start().unlock(PASSWORD).unwrap();
            assert_eq!(opened.note, Some(Note::KeyStoreAdded));
            assert_eq!(opened.store.protection(), Protection::Both);
            check_content(&opened.store);
            assert_eq!(computer.readable_files(), NOTHING);
            // A copy of the old file with the password alone opens nothing.
            fs::write(computer.dir.path().join(VAULT_FILE), old_vault).unwrap();
            let error = computer.start().unlock(PASSWORD).unwrap_err();
            assert_eq!(error, Error::Foreign);
        }
    }

    #[test]
    fn an_old_password_works_while_the_key_store_does_not() {
        for (failure, is_noted) in [
            (Failure::Missing, false),
            (Failure::NoAnswer("locked".into()), true),
        ] {
            let computer = Computer::new();
            computer.filled_by_old_version(None);
            computer.keys.fail(Some(failure));
            let opened = computer.start().unlock(PASSWORD).unwrap();
            let note = opened.note;
            assert_eq!(matches!(note, Some(Note::KeyStoreFailed(_))), is_noted);
            check_content(&opened.store);
            computer.keys.fail(None);
            let opened = computer.start().unlock(PASSWORD).unwrap();
            assert_eq!(opened.note, Some(Note::KeyStoreAdded));
        }
    }

    #[test]
    fn removing_the_password_leaves_the_key_store() {
        let computer = Computer::new();
        let store = computer.filled().set_password(PASSWORD).unwrap();
        let old_vault = computer.vault();
        let old_ids = computer.keys.ids();
        let failed = store.remove_password("wrong").unwrap_err();
        assert_eq!(failed.error, Error::WrongPassword);
        assert_eq!(computer.vault(), old_vault);

        let mut steps = 0;
        let store = store
            .remove_password_in_steps(PASSWORD, &mut || {
                steps += 1;
                assert_eq!(computer.readable_files(), NOTHING);
                Ok(())
            })
            .unwrap();
        assert!(steps >= NAMES.len());
        assert_eq!(computer.readable_files(), NOTHING);
        assert_eq!(store.protection(), Protection::KeyStore);
        check_content(&store);
        check_content(&computer.start().open().unwrap().store);

        // The old file is worth nothing, even if its key was copied from the key store.
        assert!(computer.keys.ids().iter().all(|id| !old_ids.contains(id)));
        fs::write(computer.dir.path().join(VAULT_FILE), old_vault).unwrap();
        let error = computer.start().unlock(PASSWORD).unwrap_err();
        assert_eq!(error, Error::KeyMissing);
    }

    #[test]
    fn a_copied_key_does_not_open_files_after_a_change() {
        let computer = Computer::new();
        let store = computer.filled().set_password(PASSWORD).unwrap();
        let old_vault = computer.vault();
        let id = store.header().unwrap().store.unwrap();
        let copy = computer.keys.load(id).unwrap().unwrap();
        store.change_password(PASSWORD, OTHER).unwrap();
        let error = computer.start().unlock(PASSWORD).unwrap_err();
        assert_eq!(error, Error::WrongPassword);
        check_content(&computer.start().unlock(OTHER).unwrap().store);
        fs::write(computer.dir.path().join(VAULT_FILE), old_vault).unwrap();
        computer.keys.save(id, &copy).unwrap();
        let error = computer.start().unlock(PASSWORD).unwrap_err();
        assert_eq!(error, Error::Foreign);
    }

    #[test]
    fn the_only_protection_cannot_be_removed() {
        let computer = Computer::without_key_store();
        computer.fill_readable();
        let store = computer.start().create_with_password(PASSWORD).unwrap();
        let store = store.store;
        let vault = computer.vault();
        let failed = store.remove_password(PASSWORD).unwrap_err();
        assert!(failed.error.to_string().contains("only the password"));
        assert_eq!(computer.vault(), vault);
        check_content(&failed.store);

        // Later there is a key store.
        computer.keys.fail(None);
        let opened = computer.start().unlock(PASSWORD).unwrap();
        assert_eq!(opened.note, Some(Note::KeyStoreFound));
        let store = opened.store;
        let failed = store.add_key_store("wrong").unwrap_err();
        assert_eq!(failed.error, Error::WrongPassword);
        let store = store.add_key_store(PASSWORD).unwrap();
        assert_eq!(store.protection(), Protection::Both);
        let store = store.remove_password(PASSWORD).unwrap();
        check_content(&store);
        check_content(&computer.start().open().unwrap().store);
    }

    #[test]
    fn a_locked_store_changes_nothing() {
        let computer = Computer::new();
        computer.filled();
        let locked = computer.start();
        assert_eq!(locked.load::<Vec<String>>("session.json"), None);
        assert!(locked.save("session.json", &[1]).is_err());
        locked.remove("session.json");
        locked.save_plain(PREFERENCES_FILE, &["dark"]).unwrap();
        check_content(&locked.open().unwrap().store);
    }

    #[test]
    fn another_window_cannot_use_an_old_key() {
        let computer = Computer::new();
        let old = computer.filled();
        let first = old.set_password(PASSWORD).unwrap();
        assert!(old.save("session.json", &[1]).is_err());
        assert_eq!(old.load::<Vec<String>>("session.json"), None);
        old.remove("session.json");
        assert!(old.set_password(OTHER).is_err());
        check_content(&first);
        first.remove_password(PASSWORD).unwrap();
        assert!(first.save("session.json", &[1]).is_err());
        check_content(&computer.start().open().unwrap().store);
    }

    #[test]
    fn two_windows_make_only_one_key() {
        let computer = Computer::new();
        let (first, second) = (computer.start(), computer.start());
        let first = first.open().unwrap().store;
        first.save("session.json", &[SECRET]).unwrap();
        // The second one looked at the folder before there was a key.
        let second = second.create(None, &mut || Ok(()));
        assert_eq!(second.unwrap_err(), Error::Foreign);

        let computer = Computer::new();
        let mut first = None;
        let second = computer.start().create(None, &mut || {
            first.get_or_insert_with(|| computer.start().open().unwrap().store);
            Ok(())
        });
        let (first, second) = (first.unwrap(), second.unwrap().store);
        first.save("session.json", &[SECRET]).unwrap();
        assert_eq!(
            second.load::<Vec<String>>("session.json").unwrap(),
            [SECRET]
        );
        assert_eq!(computer.keys.ids().len(), 1);
    }

    #[test]
    fn files_of_an_older_version_do_not_replace_encrypted_ones() {
        let computer = Computer::new();
        computer.filled();
        let old_version = [SECRET, "from the old version"];
        let text = serde_json::to_string(&old_version).unwrap();
        fs::write(computer.dir.path().join("session.json"), text).unwrap();
        let store = computer.start().open().unwrap().store;
        check_content(&store);
        assert_eq!(computer.readable_files(), NOTHING);
        let files = store.files(ENCRYPTED).unwrap();
        let backup = files.iter().find(|name| name.contains("backup")).unwrap();
        let backup: Vec<String> = store.load(&backup.replace(ENCRYPTED, PLAIN)).unwrap();
        assert_eq!(backup, old_version);
    }

    #[test]
    fn damaged_files_are_kept() {
        let computer = Computer::new();
        let store = computer.filled();
        fs::write(store.path("session.enc"), "x").unwrap();
        assert_eq!(store.load::<Vec<u32>>("session.json"), None);
        let kept = fs::read_to_string(store.path("session.damaged.enc"));
        assert_eq!(kept.unwrap(), "x");
    }

    #[test]
    fn lost_keys_are_only_given_up_on_request() {
        let computer = Computer::new();
        computer.filled().set_password(PASSWORD).unwrap();
        let store = computer.start().forget_encrypted().unwrap();
        assert_eq!(store.protection(), Protection::New);
        assert_eq!(computer.keys.ids(), [] as [Uuid; 0]);
        let store = store.open().unwrap().store;
        assert_eq!(store.load::<Vec<String>>("session.json"), None);
        assert!(store.load_plain::<Vec<String>>(PREFERENCES_FILE).is_some());
        store.save("session.json", &[1]).unwrap();
    }

    /// Fails from a certain step on, like a program that was stopped.
    fn stop_after(steps: usize) -> impl FnMut() -> io::Result<()> {
        let mut left = steps;
        move || {
            left = left
                .checked_sub(1)
                .ok_or_else(|| io::Error::other("stopped"))?;
            Ok(())
        }
    }

    /// Stops a change at every point and continues it at the next start, which is
    /// stopped once more.
    fn interrupt(
        prepare: impl Fn(&Computer),
        change: impl Fn(&Computer, Step) -> bool,
        finish: impl Fn(&Computer, Step) -> Option<LocalStore>,
        is_encrypted_before: bool,
    ) {
        for steps in 0.. {
            let computer = Computer::new();
            prepare(&computer);
            let is_done = change(&computer, &mut stop_after(steps));
            if is_encrypted_before {
                assert_eq!(computer.readable_files(), NOTHING, "{steps} steps");
            }
            finish(&computer, &mut stop_after(2));
            let store = finish(&computer, &mut || Ok(())).expect("it continues");
            check_content(&store);
            assert_eq!(computer.readable_files(), NOTHING, "{steps} steps");
            assert!(store.header().unwrap().is_finished());
            assert_eq!(computer.keys.ids().len(), 1, "{steps} steps");
            if is_done {
                assert!(steps > 3);
                return;
            }
        }
    }

    /// Opens the files with whatever protects them now.
    fn open_somehow(computer: &Computer, step: Step) -> Option<LocalStore> {
        let store = computer.start();
        let opened = if store.protection().has_password() {
            store.unlock_in_steps(PASSWORD, step)
        } else {
            store.open_in_steps(step)
        };
        opened.ok().map(|opened| opened.store)
    }

    #[test]
    fn the_first_encryption_can_be_interrupted() {
        interrupt(
            Computer::fill_readable,
            |computer, step| computer.start().open_in_steps(step).is_ok(),
            open_somehow,
            false,
        );
    }

    #[test]
    fn adding_the_key_store_to_an_old_password_can_be_interrupted() {
        interrupt(
            |computer| computer.filled_by_old_version(None),
            |computer, step| computer.start().unlock_in_steps(PASSWORD, step).is_ok(),
            open_somehow,
            true,
        );
    }

    #[test]
    fn setting_and_removing_a_password_can_be_interrupted() {
        interrupt(
            |computer| drop(computer.filled()),
            |computer, step| {
                let store = computer.start().open().unwrap().store;
                store.set_password_in_steps(PASSWORD, step).is_ok()
            },
            open_somehow,
            true,
        );
        interrupt(
            |computer| drop(computer.filled().set_password(PASSWORD).unwrap()),
            |computer, step| {
                let store = computer.start().unlock(PASSWORD).unwrap().store;
                store.remove_password_in_steps(PASSWORD, step).is_ok()
            },
            open_somehow,
            true,
        );
    }

    #[test]
    fn a_key_store_that_stops_answering_does_not_lose_anything() {
        let computer = Computer::new();
        let store = computer.filled().set_password(PASSWORD).unwrap();
        computer.keys.fail(Some(Failure::NoAnswer("locked".into())));
        let failed = store.remove_password(PASSWORD).unwrap_err();
        assert!(matches!(failed.error, Error::KeyStore(_)));
        assert!(!failed.store.is_locked());
        check_content(&failed.store);
        computer.keys.fail(None);

        // The old key could not be deleted at the end.
        let mut left = 2;
        let store = store.remove_password_in_steps(PASSWORD, &mut || {
            left -= 1;
            if left == 0 {
                computer.keys.fail(Some(Failure::NoAnswer("locked".into())));
            }
            Ok(())
        });
        check_content(&store.unwrap());
        computer.keys.fail(None);
        assert_eq!(computer.keys.ids().len(), 2);
        check_content(&computer.start().open().unwrap().store);
        assert_eq!(computer.keys.ids().len(), 1);
    }
}
