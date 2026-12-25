//! The folder that holds all collections.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::storage::{COLLECTION_FILE, Error, free_file_name, io_error, list};

type Result<T> = std::result::Result<T, Error>;

/// The collections directly inside a folder.
pub fn collections_in(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for (name, is_dir) in list(folder)? {
        let root = folder.join(name);
        if is_dir && root.join(COLLECTION_FILE).is_file() {
            found.push(root);
        }
    }
    Ok(found)
}

/// Whether a folder can hold the collections. `data` is where askpad keeps secrets.
pub fn check_folder(folder: &Path, data: &Path) -> Result<()> {
    let refuse = |reason: &str| Err(Error::Other(reason.to_owned()));
    if !folder.is_absolute() {
        return refuse("Enter the full path of a folder");
    }
    if folder.exists() && !folder.is_dir() {
        return refuse("This is a file, not a folder");
    }
    if folder.join(COLLECTION_FILE).exists() {
        return refuse("This folder is a collection. Choose the folder around it");
    }
    let (folder, data) = (resolved(folder), resolved(data));
    if folder.starts_with(&data) || data.starts_with(&folder) {
        return refuse("askpad keeps your secrets in this folder. Choose another one");
    }
    Ok(())
}

/// Follows links also if the end of the path does not exist yet.
pub fn resolved(path: &Path) -> PathBuf {
    if let Ok(path) = fs::canonicalize(path) {
        return path;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => resolved(parent).join(name),
        _ => path.to_owned(),
    }
}

/// Moves a collection into a folder with everything in it. Returns its new place.
pub fn move_collection(root: &Path, folder: &Path) -> Result<PathBuf> {
    if resolved(folder).starts_with(resolved(root)) {
        return Err(Error::Other(
            "A collection cannot be moved into itself".into(),
        ));
    }
    let name = root
        .file_name()
        .ok_or_else(|| Error::Other(format!("{} has no name", root.display())))?;
    fs::create_dir_all(folder).map_err(io_error("create", folder))?;
    let target = folder.join(free_file_name(folder, &name.to_string_lossy()));
    match fs::rename(root, &target) {
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            move_by_copying(root, &target)?;
        }
        result => result.map_err(io_error("move", root))?,
    }
    Ok(target)
}

fn move_by_copying(from: &Path, to: &Path) -> Result<()> {
    // Fails if there is something already, which must not be cleaned up below.
    fs::create_dir(to).map_err(io_error("create", to))?;
    let copied = copy_content(from, to).and_then(|()| {
        if is_same(from, to)? {
            Ok(())
        } else {
            Err(io::Error::other("the files changed during the copy"))
        }
    });
    if let Err(error) = copied {
        let _ = fs::remove_dir_all(to);
        return Err(io_error("move", from)(error));
    }
    fs::remove_dir_all(from).map_err(io_error("remove", from))
}

fn copy_content(from: &Path, to: &Path) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            copy_link(&entry.path(), &target)?;
        } else if kind.is_dir() {
            fs::create_dir(&target)?;
            copy_content(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
            // Windows cannot do this for files that are read-only, as in `.git`.
            if !cfg!(windows) {
                fs::File::open(&target)?.sync_all()?;
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(from)?, to)
}

#[cfg(windows)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    let target = fs::read_link(from)?;
    if from.is_dir() {
        std::os::windows::fs::symlink_dir(target, to)
    } else {
        std::os::windows::fs::symlink_file(target, to)
    }
}

fn is_same(a: &Path, b: &Path) -> io::Result<bool> {
    let names = |dir: &Path| -> io::Result<Vec<_>> {
        let entries = fs::read_dir(dir)?.map(|entry| Ok(entry?.file_name()));
        let mut names = entries.collect::<io::Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    };
    let all = names(a)?;
    if all != names(b)? {
        return Ok(false);
    }
    for name in all {
        let (a, b) = (a.join(&name), b.join(&name));
        let kind = fs::symlink_metadata(&a)?.file_type();
        let is_same = if kind != fs::symlink_metadata(&b)?.file_type() {
            false
        } else if kind.is_symlink() {
            fs::read_link(&a)? == fs::read_link(&b)?
        } else if kind.is_dir() {
            is_same(&a, &b)?
        } else {
            fs::read(&a)? == fs::read(&b)?
        };
        if !is_same {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Collection, storage::Store};

    fn collection(folder: &Path, name: &str) -> PathBuf {
        let store = Store::create(folder, &Collection::new(name)).unwrap();
        fs::create_dir_all(store.root().join(".git/objects")).unwrap();
        fs::write(store.root().join(".git/config"), "x").unwrap();
        store.root().to_owned()
    }

    #[test]
    fn collections_are_found() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            collections_in(&dir.path().join("none")).unwrap(),
            [] as [PathBuf; 0]
        );
        let (b, a) = (collection(dir.path(), "b"), collection(dir.path(), "a"));
        fs::create_dir(dir.path().join("other")).unwrap();
        let hidden = collection(dir.path(), "hidden");
        fs::rename(hidden, dir.path().join(".hidden")).unwrap();
        assert_eq!(collections_in(dir.path()).unwrap(), [a, b]);
    }

    #[test]
    fn the_folder_of_the_secrets_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("share/askpad");
        fs::create_dir_all(&data).unwrap();
        for folder in ["", "share", "share/askpad", "share/askpad/new/x"] {
            let folder = dir.path().join(folder);
            assert!(check_folder(&folder, &data).is_err(), "{folder:?}");
        }
        for folder in ["other", "other/new", "share/askpad-2"] {
            check_folder(&dir.path().join(folder), &data).unwrap();
        }
        assert!(check_folder(Path::new("relative"), &data).is_err());
        let inside = collection(&dir.path().join("other"), "api");
        assert!(check_folder(&inside, &data).is_err());
        fs::write(dir.path().join("file"), "").unwrap();
        assert!(check_folder(&dir.path().join("file"), &data).is_err());
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(dir.path().join("share"), &link).unwrap();
            assert!(check_folder(&link, &data).is_err());
        }
    }

    #[test]
    fn a_move_keeps_everything() {
        let dir = tempfile::tempdir().unwrap();
        let root = collection(&dir.path().join("old"), "api");
        #[cfg(unix)]
        std::os::unix::fs::symlink("collection.json", root.join("link")).unwrap();
        let copy = dir.path().join("copy");
        fs::create_dir(&copy).unwrap();
        copy_content(&root, &copy).unwrap();
        assert!(is_same(&root, &copy).unwrap());
        fs::write(copy.join(".git/config"), "y").unwrap();
        assert!(!is_same(&root, &copy).unwrap());

        let folder = dir.path().join("new");
        collection(&folder, "api");
        let moved = move_collection(&root, &folder).unwrap();
        assert_eq!(moved, folder.join("api-2"));
        assert!(!root.exists() && moved.join(".git/objects").is_dir());
        assert!(move_collection(&moved, &moved.join("inside")).is_err());

        let target = dir.path().join("copied");
        move_by_copying(&moved, &target).unwrap();
        assert!(!moved.exists() && target.join(".git/objects").is_dir());
        assert!(move_by_copying(&target, &folder.join("api")).is_err());
        assert!(target.join(COLLECTION_FILE).is_file());
        assert!(folder.join("api").join(COLLECTION_FILE).is_file());
    }
}
