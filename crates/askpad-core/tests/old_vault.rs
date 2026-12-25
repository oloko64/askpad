//! Files that version 0.5 wrote, with a password that is refused today.

use std::{fs, path::Path, sync::Arc};

use askpad_core::{
    key_store::MemoryKeyStore,
    local::{LocalStore, Note, Protection},
};

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn files_of_version_0_5_still_open() {
    let dir = tempfile::tempdir().unwrap();
    let saved = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/version-0.5");
    copy(&saved, dir.path());
    let store = LocalStore::new(dir.path(), Arc::new(MemoryKeyStore::default())).unwrap();
    assert_eq!(store.protection(), Protection::Password);
    let opened = store.unlock("12345678").unwrap();
    assert_eq!(opened.note, Some(Note::KeyStoreAdded));
    let store = opened.store.unlock("12345678").unwrap().store;
    assert_eq!(store.protection(), Protection::Both);
    let text = |name| store.load::<Vec<String>>(name).unwrap();
    assert_eq!(text("session.json"), ["hush-session"]);
    assert_eq!(text("collections/a.json"), ["hush-token"]);
}
