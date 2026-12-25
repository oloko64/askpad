# Storage

| Task | Start here |
|---|---|
| How files are read and written | [storage.rs](../../crates/askpad-core/src/storage.rs) (`Store`) |
| Replacing a file safely | [files.rs](../../crates/askpad-core/src/files.rs) |
| Which collections are open | [workspace.rs](../../crates/askpad/src/workspace.rs) (`Workspace`, `Entry`) |
| Which data stays on this computer | [local.rs](../../crates/askpad-core/src/local.rs) (`LocalStore`), [state.rs](../../crates/askpad-core/src/state.rs) (`State`) |
| The collections folder | [library.rs](../../crates/askpad-core/src/library.rs), [folder_window.rs](../../crates/askpad/src/folder_window.rs), [app/folder.rs](../../crates/askpad/src/app/folder.rs) (`scan_folder`) |

**Saving.** `App::save` reloads the collection and compares the file with what the tab was opened with. If another program changed it, the user is asked. `App::write` saves `Tab::without_captured`, which leaves captured values out.

**Secrets of requests.** An open tab holds their values in `Tab::request` and `Tab::saved`. Read a request for a tab with `Workspace::request`, which puts the values in, and write it with `App::save_with_secrets` or `App::create_with_secrets`, which take them out (both in [app/secrets.rs](../../crates/askpad/src/app/secrets.rs)). The values are in `State::values` under the path of the request (`request_scope`), so everything that renames, moves, copies or deletes a request must take them along. While the store is locked that is impossible, and `App::has_locked_secrets` refuses it.

**Typed secrets.** Before a request is saved, `App::hide_typed_secrets` moves tokens and passwords that were typed into the auth, a header, a parameter or a form field into secret variables ([typed.rs](../../crates/askpad-core/src/typed.rs)). `Settings::hide_typed_secrets` does it for a collection, and `Bundle` for imports and exports. The new name must not mean something else in another scope. While locked, such a request cannot be saved.

**The trash.** `Store::delete` first saves the item in the [Trash](../../crates/askpad-core/src/trash.rs) and then removes its files. Without the key this fails and nothing is deleted. [app/deleted.rs](../../crates/askpad/src/app/deleted.rs) and [deleted_window.rs](../../crates/askpad/src/deleted_window.rs) restore items.

**Changing a collection.** Go through `App::change`. It shows errors and tells the sync bar to check again.

**Broken files.** A file that cannot be read, for example with a conflict marker, is shown with the reason and never replaced. `Node` keeps the error for requests and for the `folder.json` of folders. The requests in such a folder can be opened and saved, but nothing can be added, moved or renamed there, because that writes the order. `Store::check_folders` refuses it before the first step, so every new function that writes an order must call it. A missing `folder.json` is fine, since folders can be made by hand.

**Changes of other programs.** When the window gets the focus, `App::reload_collections` reads the files again and looks for new collections.

**The collections folder.** `App::scan_folder` lists every collection in the folder, except the ones in `Basics::closed`, and removes those whose files are gone. `move_collection` also works between disks and keeps hidden files such as `.git`. `check_folder` refuses the folder in which askpad keeps its own data.

## Where data is

In the collections folder, shared through Git:

```text
.gitignore
my-api/collection.json            name, id, variables, headers, auth, order
my-api/environments/dev.json
my-api/requests/login.json
my-api/requests/users/folder.json name and order of a folder
```

In the user data folder (`LocalStore::for_user`), never shared:

| File | What | On the disk |
|---|---|---|
| `preferences.json` | Theme, size, whether built-in variables are suggested, list of collections, collections folder (`Basics`) | Readable, because it is needed before the key. It never holds a secret |
| `vault.json` | The encrypted key, and what opens it | Readable, but worth nothing alone |
| `session.json` | Open tabs and drafts (`Session`) | Encrypted |
| `collections/<id>.json` | Secrets, captured values, selected environment | Encrypted |
| `cookies/<id>.json` | Cookies | Encrypted |
| `certificates/<id>.json` | Client certificates with their keys | Encrypted |
| `history/<id>/` | Sent requests and their responses | Encrypted |
| `trash/` | Deleted requests, folders and environments (`Packed`) | Encrypted |

The code uses the names above. On the disk, encrypted files end in `.enc` instead of `.json`. Readable files of older versions are encrypted at the next start.

The key store, the password and the encryption are in [password.md](password.md).
