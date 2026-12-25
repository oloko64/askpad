# Requests and responses

| Task | Start here |
|---|---|
| The fields of a request, environment or collection | [model.rs](../../crates/askpad-core/src/model.rs), then "Add a field to a request" below |
| `{{variables}}` | [variables.rs](../../crates/askpad-core/src/variables.rs) (`Scopes`, `Resolver`) |
| Filling a request with its collection and variables | [resolve.rs](../../crates/askpad-core/src/resolve.rs) |
| Splitting a typed address and building the final one | [url.rs](../../crates/askpad-core/src/url.rs) |
| Sending, downloads, canceling | [http.rs](../../crates/askpad-core/src/http.rs) (`Engine`), [prepare.rs](../../crates/askpad-core/src/prepare.rs) |
| Values taken from responses | [capture.rs](../../crates/askpad-core/src/capture.rs), `App::capture` in [app.rs](../../crates/askpad/src/app.rs) |
| WebSocket | [socket.rs](../../crates/askpad-core/src/socket.rs), [socket_panel.rs](../../crates/askpad/src/socket_panel.rs) |
| Decompressing and decoding a response | [decode.rs](../../crates/askpad-core/src/decode.rs), [json.rs](../../crates/askpad-core/src/json.rs), [document.rs](../../crates/askpad-core/src/document.rs) |
| Cookies, history | [cookies.rs](../../crates/askpad-core/src/cookies.rs), [history.rs](../../crates/askpad-core/src/history.rs), [cookie_window.rs](../../crates/askpad/src/cookie_window.rs), [history_window.rs](../../crates/askpad/src/history_window.rs) |

**Sending.** `Tab::send` → `resolve` (settings of the collection, variables) → `prepare` (the exact request) → `Engine::send` on a background thread. The answer comes back through `Engine::poll` in `App::receive_responses`. Code generation uses the same prepared request, so copied code does what the app does.

**Variables.** The request wins over the environment, and the environment over the collection. `Resolver` replaces names and collects problems. New variables start as secret, unless the secrets are locked (`Secrets::Editable` in [fields.rs](../../crates/askpad/src/fields.rs)). Rows with the same name keep separate secrets (`secret_keys` in [state.rs](../../crates/askpad-core/src/state.rs)).

**Captured values.** They go to the scope that has the name. If that is the request, `Tab::without_captured` keeps them out of the file.

**History.** It keeps requests without the values of their secrets.

## Add a field to a request

1. Add it in `model.rs` with `#[serde(default, skip_serializing_if = …)]`, so old files still load.
2. Fill in its variables in `resolve.rs` and use it in `prepare.rs`.
3. Add its editor in `request_panel.rs`.
4. Check it for secrets in `sync/leaks.rs` (`Scan::request`).
5. Look at the importers, `export.rs`, and the snapshots of `codegen/`.
