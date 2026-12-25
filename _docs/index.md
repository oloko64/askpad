# askpad: where to find things

A map of the code for starting a task quickly. It names files and functions, not line numbers, so search for the name. Update it when a module is added, removed or gets another purpose.

- What the app does: [README](../README.md)
- Why it is built this way: [PLAN](../PLAN.md) (section "Technical decisions")
- What is protected and what is not: [SECURITY](../SECURITY.md)
- The icon is `assets/icon.svg`. After a change, run `rsvg-convert -w 256 -h 256 assets/icon.svg -o assets/icon.png`, since the app and the packages use the PNG. `assets/icon.ico` has the same picture in 16, 24, 32, 48, 64 and 256 pixels, and `crates/askpad/build.rs` puts it into the program for Windows.
- Screenshots for the README are in `docs/`. This folder, `_docs/`, is for people who work on the code.

## The two crates

| Crate | Rule |
|---|---|
| [askpad-core](../crates/askpad-core/src/lib.rs) | Everything without a window. No egui here. New logic goes here first, with a test in the same file |
| [askpad](../crates/askpad/src/lib.rs) | The window, built with egui (immediate mode: every frame draws everything again) |

The app starts in [main.rs](../crates/askpad/src/main.rs), which creates `App` in [app.rs](../crates/askpad/src/app.rs). `App::ui` runs every frame and is the best place to start reading.

## I want to change…

| Task | Start here |
|---|---|
| The fields of a request, environment or collection | [model.rs](../crates/askpad-core/src/model.rs), then "Add a field to a request" below |
| How files are read and written | [storage.rs](../crates/askpad-core/src/storage.rs) (`Store`) |
| Replacing a file safely | [files.rs](../crates/askpad-core/src/files.rs) |
| Which collections are open | [workspace.rs](../crates/askpad/src/workspace.rs) (`Workspace`, `Entry`) |
| Which data stays on this computer | [local.rs](../crates/askpad-core/src/local.rs) (`LocalStore`), [state.rs](../crates/askpad-core/src/state.rs) (`State`) |
| Encryption and the password | [vault.rs](../crates/askpad-core/src/vault.rs), [local.rs](../crates/askpad-core/src/local.rs), [password.rs](../crates/askpad/src/password.rs), [app/locking.rs](../crates/askpad/src/app/locking.rs) |
| The collections folder | [library.rs](../crates/askpad-core/src/library.rs), [folder_window.rs](../crates/askpad/src/folder_window.rs), [app/folder.rs](../crates/askpad/src/app/folder.rs) (`scan_folder`) |
| What Git may push | [sync/files.rs](../crates/askpad-core/src/sync/files.rs) (`is_shared`, `RULES`) |
| What counts as a secret before a push | [sync/leaks.rs](../crates/askpad-core/src/sync/leaks.rs) (`PATTERNS`, `is_secret_name`, `is_literal`) |
| Pull, push, conflicts, status | [sync/repository.rs](../crates/askpad-core/src/sync/repository.rs) |
| How Git is started, timeouts, error texts | [sync/git.rs](../crates/askpad-core/src/sync/git.rs) |
| The bar with Pull and Push, and its windows | [sync_panel.rs](../crates/askpad/src/sync_panel.rs), [sync_window.rs](../crates/askpad/src/sync_window.rs), [app/syncing.rs](../crates/askpad/src/app/syncing.rs) |
| `{{variables}}` | [variables.rs](../crates/askpad-core/src/variables.rs) (`Scopes`, `Resolver`) |
| Filling a request with its collection and variables | [resolve.rs](../crates/askpad-core/src/resolve.rs) |
| Splitting a typed address and building the final one | [url.rs](../crates/askpad-core/src/url.rs) |
| Values taken from responses | [capture.rs](../crates/askpad-core/src/capture.rs), `App::capture` in [app.rs](../crates/askpad/src/app.rs) |
| Sending, downloads, canceling | [http.rs](../crates/askpad-core/src/http.rs) (`Engine`), [prepare.rs](../crates/askpad-core/src/prepare.rs) |
| WebSocket | [socket.rs](../crates/askpad-core/src/socket.rs), [socket_panel.rs](../crates/askpad/src/socket_panel.rs) |
| Decompressing and decoding a response | [decode.rs](../crates/askpad-core/src/decode.rs), [json.rs](../crates/askpad-core/src/json.rs), [document.rs](../crates/askpad-core/src/document.rs) |
| Cookies, history | [cookies.rs](../crates/askpad-core/src/cookies.rs), [history.rs](../crates/askpad-core/src/history.rs), [cookie_window.rs](../crates/askpad/src/cookie_window.rs), [history_window.rs](../crates/askpad/src/history_window.rs) |
| Copy as code | [codegen/](../crates/askpad-core/src/codegen/mod.rs), one file per language, [code_window.rs](../crates/askpad/src/code_window.rs) |
| Import | [import/](../crates/askpad-core/src/import/mod.rs), one file per program, and [app/transfer.rs](../crates/askpad/src/app/transfer.rs) |
| Export | [bundle.rs](../crates/askpad-core/src/bundle.rs), [export.rs](../crates/askpad-core/src/export.rs) (Postman), [app/transfer.rs](../crates/askpad/src/app/transfer.rs) |
| The editor of a request | [request_panel.rs](../crates/askpad/src/request_panel.rs), [fields.rs](../crates/askpad/src/fields.rs) (text fields and tables that know variables) |
| The response | [response_panel.rs](../crates/askpad/src/response_panel.rs), [viewer.rs](../crates/askpad/src/viewer.rs) |
| Tabs, drafts, unsaved changes | [tab.rs](../crates/askpad/src/tab.rs), [tab_bar.rs](../crates/askpad/src/tab_bar.rs) |
| The list of collections and its menus | [sidebar.rs](../crates/askpad/src/sidebar.rs) (`Action`), handled by `App::sidebar_action` |
| Small questions, such as names and "Save changes?" | [modals.rs](../crates/askpad/src/modals.rs) (`Modal`), handled by `App::confirmed` and `App::answered` |
| Variables, headers and auth of a collection | [settings.rs](../crates/askpad/src/settings.rs) |
| The ⚙ menu, theme, size | [preferences.rs](../crates/askpad/src/preferences.rs), colors in [theme.rs](../crates/askpad/src/theme.rs) |
| Keyboard shortcuts | `App::shortcuts` in [app.rs](../crates/askpad/src/app.rs), the list in [preferences.rs](../crates/askpad/src/preferences.rs), and the table in the README |
| Open a request by name | [quick_open.rs](../crates/askpad/src/quick_open.rs) |
| Messages in the corner | [toasts.rs](../crates/askpad/src/toasts.rs) |
| The dialogs of the system for choosing files | [dialogs.rs](../crates/askpad/src/dialogs.rs), with `Purpose` in [app.rs](../crates/askpad/src/app.rs) |

## How things work together

**Sending.** `Tab::send` → `resolve` (settings of the collection, variables) → `prepare` (the exact request) → `Engine::send` on a background thread. The answer comes back through `Engine::poll` in `App::receive_responses`. Code generation uses the same prepared request, so copied code does what the app does.

**Saving.** `App::save` reloads the collection and compares the file with what the tab was opened with. If another program changed it, the user is asked. `App::write` writes `Tab::for_file`, which leaves captured values out.

**Changing a collection.** Go through `App::change`. It shows errors and tells the sync bar to check again.

**Changes of other programs.** When the window gets the focus, `App::reload_collections` reads the files again and looks for new collections.

**Git.** `SyncPanel` runs one `Job` at a time on a thread, and every job ends with a new status. `App::poll_sync` takes the result. Only `Job::Check` starts by itself.

**Pushing.** `review` shows files and findings → the user confirms → `push` adds missing ignore rules, commits only allowed files, checks all outgoing commits again, and sends exactly the commit that was checked.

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
| `preferences.json` | Theme, size, list of collections, collections folder (`Basics`) | Stays readable, it is needed before the password |
| `vault.json` | Salt, settings and the encrypted key | Exists only then |
| `session.json` | Open tabs and drafts (`Session`) | Encrypted |
| `collections/<id>.json` | Secrets, captured values, selected environment | Encrypted |
| `cookies/<id>.json` | Cookies | Encrypted |
| `history/<id>/` | Sent requests and their responses | Encrypted |
| `trash/` | Deleted requests | Stays readable |

Encrypted files end in `.enc` instead of `.json`.

## Rules that must not break

1. The value of a secret is never in a file of a collection. `State::store` splits variables into what goes to the file and what stays local.
2. With a password, only `preferences.json`, `vault.json` and the trash are readable on the disk. Use `LocalStore::save`, not `save_plain`, for everything else.
3. While the store is locked, nothing local is loaded or saved. Check `is_locked` and use `needs_password`, or an empty state could replace the real one.
4. Nothing is pulled, committed or pushed without a click. Checking and fetching are fine.
5. Git gets an allowlist. A new kind of file is not shared until `is_shared` allows it, and then `scan` must check it.
6. A pull with a conflict leaves every file as it was.
7. A file that changed on the disk is never replaced without a question.
8. The UI thread never waits for the network, for Git or for the password.

## Recipes

**Add a field to a request**

1. Add it in `model.rs` with `#[serde(default, skip_serializing_if = …)]`, so old files still load.
2. Fill in its variables in `resolve.rs` and use it in `prepare.rs`.
3. Add its editor in `request_panel.rs`.
4. Check it for secrets in `sync/leaks.rs` (`Scan::request`).
5. Look at the importers, `export.rs`, and the snapshots of `codegen/`.

**Add a window**

1. Create a file with a struct and a `show` function that returns an `Outcome`. [folder_window.rs](../crates/askpad/src/folder_window.rs) is a small example.
2. Add a field to `App`, draw it in `App::ui`, and add it to `App::has_window`, or shortcuts work behind it.
3. Handle the outcome in a file in `app/`.

**Add a kind of secret**

1. Add the pattern to `PATTERNS` in `sync/leaks.rs`. The first match wins, so put the more specific one first.
2. Add one real and one harmless example to `known_keys_are_found_and_similar_text_is_not`.

## Tests and checks

```bash
cargo fmt --all --check
```

```bash
cargo clippy --workspace --all-targets --locked -- -D warnings
```

```bash
cargo test --workspace --locked
```

| Where | What |
|---|---|
| At the end of each core file | Unit tests |
| [askpad-core/tests/](../crates/askpad-core/tests/http.rs) | HTTP, WebSocket and generated code against real local servers |
| [askpad/tests/app.rs](../crates/askpad/tests/app.rs) | Clicks through the whole app without a screen |
| [askpad/tests/viewer.rs](../crates/askpad/tests/viewer.rs) | The view for large texts |

Three tests are ignored by default: two measure time and need `--release`, and one builds a Rust project.

Helpers in `tests/app.rs`: `harness` (app in a temporary folder), `restart`, `click`, `fill`, `choose` (menu of a row), `wait_for`, `click_when_shown`, `server`, `harness_with_secrets`, `connected_harness` (with a Git remote), `other_person`.

Things that cost time before:

- After something appears late, use `click_when_shown`. A plain `click` can hit the place where the button was one frame earlier.
- A window whose content grows is centered again only in the next frame. Ask for a repaint, as `ReviewWindow::show` does.
- `Harness::run` fails if the app never stops drawing, so do not use a spinner where tests wait.
- If a label and its field have the same name, `fill` picks the field, but `get_by_label` finds both.
- Tests that use Git must not depend on the settings of the person who runs them, such as signing. See `set_up_repository`.
- The password function is slow without optimization. `Cargo.toml` therefore optimizes `argon2` and `blake2` in development.

## CI and releases

[ci.yml](../.github/workflows/ci.yml) runs for pull requests and for `main`: formatting, clippy, licenses ([deny.toml](../deny.toml)) and tests. While the repository is private, pull requests are tested on Linux only.

Every push to `main` publishes a release. Work on a branch.

## Style

- Lints: clippy `pedantic` with warnings as errors, and no `unsafe`.
- Names of tests are sentences: `a_conflict_changes_nothing`.
- Every module starts with a short `//!` line. Other comments only explain what the code cannot say.
- Texts in the app are short, plain English.
- Commit subjects are short and imperative: "Keep all collections in one folder".
