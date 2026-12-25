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

**Changing a collection.** Go through `App::change`. It shows errors and tells the sync bar to check again.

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

| File | What | With a password |
|---|---|---|
| `preferences.json` | Theme, size, whether built-in variables are suggested, list of collections, collections folder (`Basics`) | Stays readable, it is needed before the password |
| `vault.json` | Salt, settings and the encrypted key | Exists only then |
| `session.json` | Open tabs and drafts (`Session`) | Encrypted |
| `collections/<id>.json` | Secrets, captured values, selected environment | Encrypted |
| `cookies/<id>.json` | Cookies | Encrypted |
| `history/<id>/` | Sent requests and their responses | Encrypted |
| `trash/` | Deleted requests | Stays readable |

Encrypted files end in `.enc` instead of `.json`.

The password and the encryption are in [password.md](password.md).
