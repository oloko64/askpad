//! Data that stays on this computer: open tabs, secrets, history and the trash.
//! Files are readable only by the current user. With a password, they are also
//! encrypted, and then they end in `.enc` instead of `.json`, so that older versions
//! of askpad do not take them for empty files and replace them.

use std::{
    fmt, fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::vault::{Conversion, Error, Header, Key};

/// Readable without the password.
pub const PREFERENCES_FILE: &str = "preferences.json";
const VAULT_FILE: &str = "vault.json";
const TRASH: &str = "trash";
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
    NoPassword,
    Locked,
    Unlocked(Arc<Key>),
}

#[derive(Debug, Clone)]
pub struct LocalStore {
    root: PathBuf,
    lock: Lock,
}

/// Setting or removing a password did not work.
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
        Self::new(dirs.data_local_dir())
    }

    /// Locked if there is a password.
    pub fn new(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        }
        let lock = if root.join(VAULT_FILE).try_exists()? {
            Lock::Locked
        } else {
            Lock::NoPassword
        };
        Ok(Self {
            root: root.to_owned(),
            lock,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn trash(&self) -> PathBuf {
        self.root.join(TRASH)
    }

    pub fn is_locked(&self) -> bool {
        matches!(self.lock, Lock::Locked)
    }

    pub fn has_password(&self) -> bool {
        !matches!(self.lock, Lock::NoPassword)
    }

    /// Reads a file. `None` if it does not exist, is locked or cannot be understood.
    /// In the last case it is kept under another name, so nothing is lost.
    pub fn load<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let key = match &self.lock {
            Lock::NoPassword => return self.load_plain(name),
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
        if value.is_none() {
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
        let name = match &self.lock {
            Lock::NoPassword => name.to_owned(),
            Lock::Locked => return,
            Lock::Unlocked(_) => encrypted_name(name),
        };
        let _ = fs::remove_file(self.path(&name));
    }

    pub fn save<T: Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        self.check_lock()?;
        let plain = Zeroizing::new(serde_json::to_vec_pretty(value)?);
        match &self.lock {
            Lock::Unlocked(key) => {
                let name = encrypted_name(name);
                let data = key.encrypt(&name, &plain).map_err(io::Error::other)?;
                self.write(&name, &data, false)
            }
            Lock::NoPassword | Lock::Locked => self.write(name, &plain, false),
        }
    }

    /// Writes a file that is never encrypted.
    pub fn save_plain<T: Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        self.write(name, &serde_json::to_vec_pretty(value)?, false)
    }

    /// Another window can set, change or remove the password at any time. Writing
    /// anyway would leave readable data behind, or data that nobody can read.
    fn check_lock(&self) -> io::Result<()> {
        let vault = fs::read(self.path(VAULT_FILE));
        let is_current = match (&self.lock, vault) {
            (Lock::Locked, _) => return Err(io::Error::other("The secrets are locked")),
            (Lock::NoPassword, Err(error)) => error.kind() == ErrorKind::NotFound,
            (Lock::Unlocked(key), Ok(text)) => {
                serde_json::from_slice::<Header>(&text).is_ok_and(|header| header.id == key.id)
            }
            _ => false,
        };
        if is_current {
            Ok(())
        } else {
            Err(io::Error::other(
                "The password was changed in another window. Restart askpad",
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

    fn with(&self, lock: Lock) -> Self {
        Self {
            root: self.root.clone(),
            lock,
        }
    }

    fn failed(&self, error: Error) -> Failed {
        Failed {
            error,
            store: self.clone(),
        }
    }

    fn after_failure(&self, undone: &io::Result<()>) -> Self {
        if undone.is_ok() {
            return self.clone();
        }
        Self::new(&self.root).unwrap_or_else(|_| self.with(Lock::Locked))
    }

    /// Encrypts everything. Like all functions that take a password, this is slow.
    pub fn set_password(&self, password: &str) -> Result<Self, Failed> {
        self.set_password_in_steps(password, &mut || Ok(()))
    }

    fn set_password_in_steps(&self, password: &str, step: Step) -> Result<Self, Failed> {
        if self.has_password() {
            return Err(self.failed(other("There is a password already")));
        }
        self.check_lock()
            .map_err(|error| self.failed(other(error)))?;
        let (mut header, key) = Header::create(password).map_err(|error| self.failed(error))?;
        header.conversion = Some(Conversion::Encrypting);
        let converted = step()
            .and_then(|()| self.write_header(&header))
            .and_then(|()| self.encrypt_files(&key, step))
            .and_then(|()| {
                header.conversion = None;
                step()?;
                self.write_header(&header)
            });
        match converted {
            Ok(()) => Ok(self.with(Lock::Unlocked(Arc::new(key)))),
            Err(error) => {
                let undone = step()
                    .and_then(|()| self.decrypt_files(&key, step))
                    .and_then(|()| remove_if_there(&self.path(VAULT_FILE)));
                Err(Failed {
                    error: other(error),
                    store: self.after_failure(&undone),
                })
            }
        }
    }

    /// Finishes what was interrupted, and encrypts files that an older version wrote.
    pub fn unlock(&self, password: &str) -> Result<Self, Error> {
        self.unlock_in_steps(password, &mut || Ok(()))
    }

    fn unlock_in_steps(&self, password: &str, step: Step) -> Result<Self, Error> {
        let mut header = self.header()?;
        let key = header.unlock(password)?;
        if header.conversion == Some(Conversion::Decrypting) {
            self.decrypt_files(&key, step).map_err(other)?;
            step().map_err(other)?;
            remove_if_there(&self.path(VAULT_FILE)).map_err(other)?;
            return Ok(self.with(Lock::NoPassword));
        }
        self.encrypt_files(&key, step).map_err(other)?;
        if header.conversion.take().is_some() {
            step().map_err(other)?;
            self.write_header(&header).map_err(other)?;
        }
        Ok(self.with(Lock::Unlocked(Arc::new(key))))
    }

    pub fn change_password(&self, old: &str, new: &str) -> Result<(), Error> {
        self.check_lock().map_err(other)?;
        let key = self.header()?.unlock(old)?;
        let header = Header::protect(&key, new)?;
        self.write_header(&header).map_err(other)
    }

    /// Decrypts everything.
    pub fn remove_password(&self, password: &str) -> Result<Self, Failed> {
        self.remove_password_in_steps(password, &mut || Ok(()))
    }

    fn remove_password_in_steps(&self, password: &str, step: Step) -> Result<Self, Failed> {
        self.check_lock()
            .map_err(|error| self.failed(other(error)))?;
        let mut header = self.header().map_err(|error| self.failed(error))?;
        let key = header
            .unlock(password)
            .map_err(|error| self.failed(error))?;
        header.conversion = Some(Conversion::Decrypting);
        let converted = step()
            .and_then(|()| self.write_header(&header))
            .and_then(|()| self.decrypt_files(&key, step))
            .and_then(|()| step())
            .and_then(|()| remove_if_there(&self.path(VAULT_FILE)));
        match converted {
            Ok(()) => Ok(self.with(Lock::NoPassword)),
            Err(error) => {
                header.conversion = None;
                let undone = step()
                    .and_then(|()| self.encrypt_files(&key, step))
                    .and_then(|()| self.write_header(&header));
                Err(Failed {
                    error: other(error),
                    store: self.after_failure(&undone),
                })
            }
        }
    }

    /// The way out if the password is lost. Deletes everything that is encrypted.
    pub fn forget_encrypted(&self) -> io::Result<Self> {
        for name in self.files(ENCRYPTED)? {
            remove_if_there(&self.path(&name))?;
        }
        remove_if_there(&self.path(VAULT_FILE))?;
        Ok(self.with(Lock::NoPassword))
    }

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
                    // From a password that is gone.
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

    fn decrypt_files(&self, key: &Key, step: Step) -> io::Result<()> {
        for name in self.files(ENCRYPTED)? {
            let data = fs::read(self.path(&name))?;
            let Ok(plain) = key.decrypt(&name, &data) else {
                continue;
            };
            let target = name.trim_end_matches(ENCRYPTED).to_owned() + PLAIN;
            step()?;
            self.write(&target, &plain, true)?;
            step()?;
            remove_if_there(&self.path(&name))?;
        }
        Ok(())
    }

    /// Names of the files that belong to the password. A crash can leave temporary
    /// files with readable data behind, which are deleted.
    fn files(&self, ending: &str) -> io::Result<Vec<String>> {
        let mut found = Vec::new();
        let mut folders = vec![String::new()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(self.path(&folder))? {
                let entry = entry?;
                let Ok(file) = entry.file_name().into_string() else {
                    continue;
                };
                let kind = entry.file_type()?;
                let name = format!("{folder}{file}");
                if kind.is_dir() && name != TRASH {
                    folders.push(format!("{name}/"));
                } else if kind.is_file() && file.starts_with(TEMPORARY) {
                    remove_if_there(&entry.path())?;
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

    const PASSWORD: &str = "correct horse";
    const SECRET: &str = "hush-hush";

    /// A folder like the one of a user, with a secret in every file.
    fn filled(root: &Path) -> LocalStore {
        let store = LocalStore::new(root).unwrap();
        for name in ["session.json", "collections/a.json", "history/b/index.json"] {
            store.save(name, &[SECRET, name]).unwrap();
        }
        store.save_plain(PREFERENCES_FILE, &["dark"]).unwrap();
        fs::write(store.path("cookies.damaged.json"), SECRET).unwrap();
        store
    }

    fn check_content(store: &LocalStore) {
        for name in ["session.json", "collections/a.json", "history/b/index.json"] {
            let content = store.load::<Vec<String>>(name).expect(name);
            assert_eq!(content, [SECRET, name]);
        }
        let preferences = store.load_plain::<Vec<String>>(PREFERENCES_FILE);
        assert_eq!(preferences.unwrap(), ["dark"]);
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

    #[test]
    fn a_password_encrypts_everything() {
        let dir = tempfile::tempdir().unwrap();
        let store = filled(dir.path());
        fs::write(store.path("collections/.askpad-x"), SECRET).unwrap();
        assert_eq!(readable_files(dir.path()).len(), 5);
        let store = store.set_password(PASSWORD).unwrap();
        assert_eq!(readable_files(dir.path()), [] as [PathBuf; 0]);
        check_content(&store);
        store.save("new.json", &[SECRET]).unwrap();
        assert_eq!(readable_files(dir.path()), [] as [PathBuf; 0]);

        let locked = LocalStore::new(dir.path()).unwrap();
        assert!(locked.is_locked());
        assert_eq!(locked.unlock("wrong").unwrap_err(), Error::WrongPassword);
        check_content(&locked.unlock(PASSWORD).unwrap());

        store.change_password(PASSWORD, "battery staple").unwrap();
        assert_eq!(locked.unlock(PASSWORD).unwrap_err(), Error::WrongPassword);
        check_content(&store);
        let failed = store.remove_password(PASSWORD).unwrap_err();
        assert_eq!(failed.error, Error::WrongPassword);
        check_content(&failed.store);
        let store = store.remove_password("battery staple").unwrap();
        assert!(!store.has_password());
        check_content(&store);
        check_content(&LocalStore::new(dir.path()).unwrap());
    }

    #[test]
    fn a_locked_store_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        filled(dir.path()).set_password(PASSWORD).unwrap();
        let locked = LocalStore::new(dir.path()).unwrap();
        assert_eq!(locked.load::<Vec<String>>("session.json"), None);
        assert!(locked.save("session.json", &[1]).is_err());
        locked.remove("session.json");
        locked.save_plain(PREFERENCES_FILE, &["dark"]).unwrap();
        check_content(&locked.unlock(PASSWORD).unwrap());
    }

    #[test]
    fn another_window_cannot_write_with_an_old_password() {
        let dir = tempfile::tempdir().unwrap();
        let old = filled(dir.path());
        let first = old.set_password(PASSWORD).unwrap();
        assert!(old.save("session.json", &[SECRET]).is_err());
        assert_eq!(readable_files(dir.path()), [] as [PathBuf; 0]);
        let plain = first.remove_password(PASSWORD).unwrap();
        assert!(first.save("session.json", &[1]).is_err());
        plain.set_password(PASSWORD).unwrap();
        assert!(first.save("session.json", &[1]).is_err());
    }

    #[test]
    fn files_of_an_older_version_do_not_replace_encrypted_ones() {
        let dir = tempfile::tempdir().unwrap();
        filled(dir.path()).set_password(PASSWORD).unwrap();
        let old_version = [SECRET, "from the old version"];
        fs::write(
            dir.path().join("session.json"),
            serde_json::to_string(&old_version).unwrap(),
        )
        .unwrap();
        let store = LocalStore::new(dir.path()).unwrap();
        let store = store.unlock(PASSWORD).unwrap();
        check_content(&store);
        assert_eq!(readable_files(dir.path()), [] as [PathBuf; 0]);
        let files = store.files(ENCRYPTED).unwrap();
        let backup = files.iter().find(|name| name.contains("backup")).unwrap();
        let backup: Vec<String> = store.load(&backup.replace(ENCRYPTED, PLAIN)).unwrap();
        assert_eq!(backup, old_version);
    }

    #[test]
    fn a_lost_password_deletes_only_encrypted_data() {
        let dir = tempfile::tempdir().unwrap();
        filled(dir.path()).set_password(PASSWORD).unwrap();
        let store = LocalStore::new(dir.path()).unwrap();
        let store = store.forget_encrypted().unwrap();
        assert!(!store.has_password());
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

    #[test]
    fn an_interrupted_conversion_is_finished_later() {
        for steps in 0.. {
            let dir = tempfile::tempdir().unwrap();
            let store = filled(dir.path());
            let result = store.set_password_in_steps(PASSWORD, &mut stop_after(steps));
            let is_done = result.is_ok();
            let store = result.unwrap_or_else(|failed| failed.store);
            if store.is_locked() {
                let again = store.unlock_in_steps(PASSWORD, &mut stop_after(2));
                assert!(again.is_ok() || LocalStore::new(dir.path()).unwrap().is_locked());
                check_content(&store.unlock(PASSWORD).unwrap());
                assert_eq!(readable_files(dir.path()), [] as [PathBuf; 0]);
            } else {
                check_content(&store);
            }
            if is_done {
                assert!(steps > 5);
                break;
            }
        }
        for steps in 0.. {
            let dir = tempfile::tempdir().unwrap();
            let store = filled(dir.path()).set_password(PASSWORD).unwrap();
            let result = store.remove_password_in_steps(PASSWORD, &mut stop_after(steps));
            let is_done = result.is_ok();
            let store = result.unwrap_or_else(|failed| failed.store);
            if store.is_locked() {
                let store = LocalStore::new(dir.path()).unwrap();
                check_content(&store.unlock(PASSWORD).unwrap());
            } else {
                check_content(&store);
            }
            if is_done {
                assert!(steps > 5);
                break;
            }
        }
    }

    #[test]
    fn a_failed_conversion_is_undone() {
        let fail_once = |steps: usize| {
            let mut count = 0;
            move || {
                count += 1;
                if count == steps + 1 {
                    return Err(io::Error::other("disk full"));
                }
                Ok(())
            }
        };
        for steps in 0.. {
            let dir = tempfile::tempdir().unwrap();
            let store = filled(dir.path());
            let Err(failed) = store.set_password_in_steps(PASSWORD, &mut fail_once(steps)) else {
                break;
            };
            assert_eq!(failed.error, Error::Other("disk full".into()));
            assert!(!failed.store.has_password());
            check_content(&failed.store);
            assert_eq!(failed.store.files(ENCRYPTED).unwrap(), [] as [String; 0]);
            assert!(!LocalStore::new(dir.path()).unwrap().has_password());
        }
        for steps in 0.. {
            let dir = tempfile::tempdir().unwrap();
            let store = filled(dir.path()).set_password(PASSWORD).unwrap();
            let result = store.remove_password_in_steps(PASSWORD, &mut fail_once(steps));
            let Err(failed) = result else { break };
            assert!(failed.store.has_password() && !failed.store.is_locked());
            check_content(&failed.store);
            assert_eq!(readable_files(dir.path()), [] as [PathBuf; 0]);
        }
    }
}
