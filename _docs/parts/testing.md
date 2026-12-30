# Tests and checks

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
| [askpad-core/tests/](../../crates/askpad-core/tests/http.rs) | HTTP, WebSocket, OAuth 2, client certificates, proxies and generated code against real local servers |
| [askpad/tests/app.rs](../../crates/askpad/tests/app.rs) | Clicks through the whole app without a screen |
| [askpad/tests/viewer.rs](../../crates/askpad/tests/viewer.rs) | The view for large texts |

Ten tests are ignored by default: seven measure time and need `--release`, one builds a Rust project, and `a_request_of_another_process` and `a_checked_request_of_another_process` are started by other tests, which give them their own variables.

Helpers in `tests/app.rs`: `harness` (app in a temporary folder), `harness_with_keys` (with a certain key store), `delete_collection` (with its question), `wait_until_undo_is_gone`, `local_files_of` (counts what is kept for the ID of a collection), `click_and_choose` (a button with a file dialog, and the path that is chosen: `App::answer_dialog_with`), `restart`, `open_protection`, `set_password`, `unlock`, `click`, `fill`, `choose` (menu of a row), `wait_for`, `click_when_shown`, `server`, `harness_with_secrets`, `harness_with_own_secret` (a secret in a request), `connected_harness` (with a Git remote), `other_person`, `server_for_certificates`, `token_server` (gives tokens of OAuth 2), `redirecting_server` (leads to another server, or to none), `press_secondary` (the right mouse button), `point_in_body` (a row of the response), `copied` (the clipboard), `copy_with` (clicks and returns what was copied), `save_settings`, `files_with` (files that contain a text), `local_state` (what is kept outside of the files), `send_to` (sends to an address and waits for the answer), `open_shared_history`, `open_about` (with a server in the place of GitHub), `open_proxy`, `use_own_proxy`, `value_of` (the text of a field), `clear` (an empty text cannot be pasted with `fill`), `harness_with_history` (a request that was sent and changed since), `open_from_history`, `harness_with_tabs` (open requests), `tabs` (their names), `edit` (changes the request of a tab), `shift_shortcut`, `url_on_disk`, `in_order` (names of rows from top to bottom), `is_listed` (whether the sidebar shows a row), `height_of_window` (a modal, by its ID), `quit` (saves like the end of the app), `preferences` (the file), `next_size` (of the window at the next start), `show_body` (sets the body and opens its section), `editor` (the place of a text body), `line_numbers` (what is drawn next to its lines), `search_body`, `assert_marks` (the places that a search marks), `json_text` (a body with parts, an emoji and a variable), `shown_in` (what an editor shows, with the summaries of folded parts), `fold_all` (with the menu of an editor), `press`, `type_text`.

Things that cost time before:

- After something appears late, use `click_when_shown`. A plain `click` can hit the place where the button was one frame earlier.
- With a response on the screen, there are two buttons "Save". Use `save_settings` for the one in the settings.
- A window whose content grows is centered again only in the next frame. Ask for a repaint, as `ReviewWindow::show` does.
- `Harness::run` fails if the app never stops drawing, so do not use a spinner where tests wait.
- If a label and its field have the same name, `fill` picks the field, but `get_by_label` finds both.
- A test server that refuses a client must wait until the client closes the connection. Windows otherwise throws the reason away. See `accept` in `tests/certificates.rs`.
- Tests that use Git must not depend on the settings of the person who runs them, such as signing. See `set_up_repository`.
- Tests and trials never use `SystemKeyStore`, because that is the key store of the person who runs them. Use `MemoryKeyStore`. `fail` makes it missing or locked. `restart` keeps it, like a computer does.
- Tests never ask GitHub for updates. `harness_with_keys` sets an address where nothing answers, and `State::releases` changes it.
- An `App` with a `LocalStore` in a temporary folder still opens the real collections of the person who runs it, unless `collections_dir` is in its preferences. `harness_with_keys` sets it.
- The app opens its data on a thread. `harness_with_keys` waits until it is there. On a slow computer, a window with "Quit" and "Please wait" is shown until then, so "Quit" alone does not mean that the app is ready.
- The password function is slow without optimization. `Cargo.toml` therefore optimizes `argon2` and `blake2` in development.
