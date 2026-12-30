# Storage

| Task | Start here |
|---|---|
| How files are read and written | [storage.rs](../../crates/askpad-core/src/storage.rs) (`Store`) |
| Replacing a file safely | [files.rs](../../crates/askpad-core/src/files.rs) |
| Which collections are open | [workspace.rs](../../crates/askpad/src/workspace.rs) (`Workspace`, `Entry`) |
| Which data stays on this computer | [local.rs](../../crates/askpad-core/src/local.rs) (`LocalStore`), [state.rs](../../crates/askpad-core/src/state.rs) (`State`) |
| Headers and auth of folders | `Store::settings_for`, `Store::update_folder`, [folder_settings.rs](../../crates/askpad/src/folder_settings.rs), [app/folders.rs](../../crates/askpad/src/app/folders.rs) |
| The collections folder | [library.rs](../../crates/askpad-core/src/library.rs), [folder_window.rs](../../crates/askpad/src/folder_window.rs), [app/folder.rs](../../crates/askpad/src/app/folder.rs) (`scan_folder`) |

**Saving.** `App::save` reloads the collection and compares the file with what the tab was opened with. If another program changed it, the user is asked. `App::write` saves `Tab::without_captured`, which leaves captured values out.

**Saving all.** `App::save_all` in [app/saving.rs](../../crates/askpad/src/app/saving.rs) saves every changed tab that has a file, in all collections. It opens no dialog and never replaces a file that another program changed: one message names these requests, the ones that were never saved, and the ones that need the secrets. It uses `App::write_file` and `App::move_typed_secrets`, which return their errors instead of showing them.

**Secrets of requests.** An open tab holds their values in `Tab::request` and `Tab::saved`. Read a request for a tab with `Workspace::request`, which puts the values in, and write it with `App::save_with_secrets` or `App::create_with_secrets`, which take them out (both in [app/secrets.rs](../../crates/askpad/src/app/secrets.rs)). The values are in `State::values` under the path of the request (`request_scope`), so everything that renames, moves, copies or deletes a request must take them along. While the store is locked that is impossible, and `App::has_locked_secrets` refuses it.

**Typed secrets.** Before a request is saved, `App::hide_typed_secrets` moves tokens and passwords that were typed into the auth, a header, a parameter or a form field into secret variables ([typed.rs](../../crates/askpad-core/src/typed.rs)). `Settings::hide_typed_secrets` does it for a collection, `App::save_folder_settings` for a folder, and `Bundle` for imports and exports. A folder has no variables, so its secrets go to those of the collection. The new name must not mean something else in another scope. While locked, such a request cannot be saved.

**Settings of folders.** `Store::settings_for` returns the collection with the headers and auth of all folders around an item already merged (`Inherited`), so nothing else needs to know folders. It fails if one of them cannot be read, and then nothing is sent: the request would otherwise get the auth of something else.

**Versions of files.** In memory, `version` is always `FORMAT_VERSION`. When a file is written, `Versioned::needed_version` in [model.rs](../../crates/askpad-core/src/model.rs) chooses the lowest one that is safe. A setting that older versions would remove or not understand needs `EXTENDED_VERSION`, so that they refuse to change the file. The tests are `folders_keep_their_settings` and `only_files_with_new_settings_get_a_higher_version`.

**The trash.** `Store::delete` first saves the item in the [Trash](../../crates/askpad-core/src/trash.rs) and then removes its files. Without the key this fails and nothing is deleted. [app/deleted.rs](../../crates/askpad/src/app/deleted.rs) and [deleted_window.rs](../../crates/askpad/src/deleted_window.rs) restore items.

**Deleting a collection.** [deletion.rs](../../crates/askpad-core/src/deletion.rs) works on a whole collection, called by `App::delete_collection`.
- `deletion::delete` writes the trash first (`PackedCollection`), and then removes only the files that askpad shows. Everything else in the folder belongs to somebody else and stays, and then the folder does too. `collection.json` goes first and comes back last, so that a part is never taken for a whole.
- The local data (secrets, cookies, tokens, certificates, history) stays as long as "Undo" is on the screen. Until then, `deleted.json` lists the collection (`Waiting`). `App::forget_deleted` deletes the data once "Undo" is gone, at the end of the app, or at the next start after a crash.
- `deletion::forget` keeps the data if the collection is there again, or if a known collection has the same ID, such as a copy of the folder. A collection that is only missing is never in the list, because its disk may be disconnected.
- A new kind of local data with the ID of a collection must be added to `deletion::forget`.

**Changing a collection.** Go through `App::change`. It shows errors, tells the sync bar to check again, and sorts the collections. Code that changes `Workspace::entries` or reads a collection again without it must call `Workspace::sort`.

**Broken files.** A file that cannot be read, for example with a conflict marker, is shown with the reason and never replaced. `Node` keeps the error for requests and for the `folder.json` of folders. The requests in such a folder can be opened and saved, but nothing can be added, moved or renamed there, because that writes the order. `Store::check_folders` refuses it before the first step, so every new function that writes an order must call it. A missing `folder.json` is fine, since folders can be made by hand.

**Changes of other programs.** When the window gets the focus, `App::reload_collections` reads the files again and looks for new collections.

**The size of the window.** `main` reads it with `WindowSize::read` before the window exists, and before `App::new` reads the rest of `Basics`. `App::save_session` saves it, also before the secrets are open, because then the collections in `Basics` are still those from the disk. A damaged size is corrected on its own and never makes the rest of the file unreadable. See [interface.md](interface.md#the-size-of-the-window).

**The collections folder.** `App::scan_folder` lists every collection in the folder, except the ones in `Basics::closed`, and removes those whose files are gone. `move_collection` also works between disks and keeps hidden files such as `.git`. `check_folder` refuses the folder in which askpad keeps its own data.

## Where data is

In the collections folder, shared through Git:

```text
.gitignore
my-api/collection.json            name, id, variables, headers, auth, order
my-api/environments/dev.json
my-api/requests/login.json
my-api/requests/users/folder.json name, headers, auth and order of a folder
```

In the user data folder (`LocalStore::for_user`), never shared:

| File | What | On the disk |
|---|---|---|
| `preferences.json` | Theme, size, size of the window (`WindowSize`), whether built-in variables are suggested, list of collections, collections folder, proxy without its login (`Basics`) | Readable, because it is needed before the key. It never holds a secret |
| `vault.json` | The encrypted key, and what opens it | Readable, but worth nothing alone |
| `session.json` | Open tabs and drafts (`Session`) | Encrypted |
| `collections/<id>.json` | Secrets, captured values, selected environment | Encrypted |
| `cookies/<id>.json` | Cookies | Encrypted |
| `tokens/<id>.json` | Access tokens and refresh tokens of OAuth 2, and the servers that may get a login (`Tokens`) | Encrypted |
| `certificates/<id>.json` | Client certificates with their keys | Encrypted |
| `proxy.json` | User name and password of the proxy (`Login`) | Encrypted |
| `history/<id>/` | Sent requests and their responses. `index.json` is the list, with the path of each request. Requests outside of a collection are in the folder with the ID `00000000-0000-0000-0000-000000000000` | Encrypted |
| `trash/` | Deleted requests, folders and environments (`Packed`), and collections (`PackedCollection`) | Encrypted |
| `deleted.json` | Deleted collections whose local data is still there (`Waiting`) | Encrypted |

The code uses the names above. On the disk, encrypted files end in `.enc` instead of `.json`. Readable files of older versions are encrypted at the next start.

The key store, the password and the encryption are in [password.md](password.md).
