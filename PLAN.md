# Plan: askpad, a minimal API client in Rust

> Source: pasted text, plus decisions confirmed in chat · Date: 2026-12-24

## Problem

Bruno, Insomnia and Postman do the job but carry a lot of weight: accounts, scripting engines, sync, Electron. The goal is a small native desktop app that covers the everyday loop: organize requests in collections, reuse values such as `{{bearer}}` anywhere in a request, send, read the response, and copy the request as code. Data must stay in plain files that the user owns, with import and export so nobody is locked in.

## Split

This is too large for one change. Each milestone ends with an app that works and can be used.

| Milestone | Result |
|---|---|
| M1 Send | Tests and automatic releases in place. Type a URL, send it, read the response. GraphQL included |
| M2 Collections | Multiple collections on disk, folders, variables, environments, inherited auth and headers |
| M3 Code | Copy as code in five languages, paste a curl command to create a request |
| M4 Flow | Response-to-variable, cookies, history |
| M5 WebSocket | Connect, send and receive live messages |
| M6 Interchange | JSON export and import, Postman, Insomnia and Bruno |
| M7 Finish | Shortcuts, search, themes, Windows and macOS binaries, version 1.0 |

## Context

- The project started from an empty directory. There is no existing code to reuse.
- Local toolchain: Rust 1.100.1, Go, Node 26 and curl are installed, so generated code can be tested for real. eframe 0.38.1 needs Rust 1.95 or newer.
- Repository: https://github.com/oloko64/askpad, currently private.
- Confirmed with you: the name askpad (free on crates.io), the MIT license (GPL-3.0 since the versions after 0.6.3), a release for every merge to `main`, egui, one folder per collection with one JSON file per request, environments per collection, and in v1: curl import, Postman/Insomnia import, export, response-to-variable, GraphQL and WebSocket. No scripting. The project will be open source.

## Assumptions & open questions

- Assumption: "Ego" in the request means Go.
- Assumption: "needs an export as well" means exporting whole collections, both as the app's own JSON and in a format other tools read. Postman v2.1 is the format for other tools, because Insomnia and Bruno both import it. No separate Insomnia or Bruno writer.
- Assumption: "the request wins over the collection" applies to headers and auth too, not only to variables.
- Assumption: Bruno import reads its current format (a folder of OpenCollection YAML). Older `.bru` files are not parsed; Bruno can convert them or export them as Postman.
- Assumption: "GraphQL or WebSocket" means both.
- Assumption: Linux is the main target and gets a binary from the first merge. Windows and macOS are tested in CI as soon as the repository is public, and get binaries in M7. While it is private, CI runs on Linux only to save paid minutes.
- Decision: until version 1.0, each step is one commit pushed straight to `main`, and each push creates a release. Pull requests and branch protection come later.
- Assumption: "every new merge" has no exceptions. A merge that only changes documentation also creates a release.
- Open question: when does the repository become public? Until then, release downloads need a login, CI uses the account's private minutes, and GitHub's free plan does not enforce branch protection.

## Technical decisions

### Structure

- **Workspace layout**: two crates. `askpad-core` holds the model, storage, variables, HTTP, code generation and importers, with no egui dependency. `askpad` is the window. This keeps nearly all logic testable without a UI and leaves the door open for a command-line runner. (Rejected: a single crate, because UI and logic mix quickly in immediate-mode code.)
- **Threading**: the UI thread never waits on the network. A background thread owns a Tokio runtime; the UI sends `Send` and `Cancel` commands over a channel and gets events back, each followed by `request_repaint()`. Formatting and highlighting of responses also runs there.
- **One prepared request**: variables, inherited headers and auth are resolved into a single `PreparedRequest`. The HTTP sender and every code generator consume that same value, so copied code matches what the app sends.

### Storage

```
~/askpad/my-api/               (any location, can be a git repository)
  collection.json              name, id, version, variables, headers, auth, item order
  environments/dev.json
  requests/login.json
  requests/users/folder.json   folder name, headers, auth and item order
  requests/users/list.json
```

- **Request body in JSON**: multi-line text is stored as an array of lines. The body stays readable in a git diff instead of becoming one long escaped string.
- **Order**: kept as a list in `collection.json` and `folder.json`. Files missing from the list are appended alphabetically and stale names are ignored, so adding a file by hand works. (Rejected: a sequence number in each request, because one drag would rewrite many files.)
- **Saving**: explicit, with Ctrl+S and an unsaved marker on the tab. Drafts go to local state so a crash or restart loses nothing. (Rejected: autosave, because it creates constant git noise.)
- **External edits**: changed files are reloaded when the window regains focus, which covers `git pull` in a terminal. (Rejected: a file watcher, because it adds a dependency, event debouncing and self-triggered reloads.)
- **Collections folder**: all collections in one selected folder are listed by themselves. Collections elsewhere can still be opened, but Git does not sync them.
- **Git**: askpad runs the installed `git`, so logins, SSH keys and signing work as usual. It only looks for changes by itself; pulling and pushing need a click. A push takes an allowlist of files, adds missing ignore rules, and checks the changed files and all outgoing commits for secrets. A pull with a conflict changes nothing, and the user solves it with a Git tool. (Rejected: libgit2, because it does not use the login and SSH setup of the user. Rejected: solving conflicts in askpad, because Git tools do that well.)
- **Local state**: secrets, captured values, cookies, history and open tabs live in the OS data directory, keyed by collection id, never inside the collection folder.

### Variables

- **Priority**: request, then active environment, then collection. Folders have headers and auth, but no variables: a fourth place would make it hard to see where a value comes from.
- **Where they work**: URL, query parameters, header names and values, auth fields, every body type, multipart file paths, and inside other variables.
- **Secrets**: a variable can be marked secret. Its name is saved in the collection and its value only in local state, readable by the current user only. With an optional password, all local state is encrypted (Argon2id, XChaCha20-Poly1305) and decrypted only in memory. Without one, it is not encrypted. (Rejected for v1: the OS keyring, because Linux machines without a Secret Service would need a second path anyway.)
- **Missing variables**: Send is blocked with the list of missing names, plus a "Send anyway" button that sends the literal text. A body may legitimately contain `{{...}}`, for example a Handlebars template.
- **Visibility**: variables are colored in every field. Hovering shows the value and its source, for example "from environment dev". Typing `{{` offers completion.
- **Built-ins**: `{{$uuid}}`, `{{$timestamp}}` and `{{$isoTimestamp}}` only.

### Requests and responses

- **Collection defaults**: a collection can set headers and auth. A request header with the same name (ignoring case) replaces the collection one. Request auth defaults to "Inherit".
- **Auth types**: none, inherit, bearer, basic, API key in header or query. Each compiles to a plain header or parameter.
- **Body types**: none, JSON, text with a chosen content type, URL-encoded form, multipart with files, single file. GraphQL has a query field and a JSON variables field, and is sent as a JSON POST.
- **Query parameters**: the table is the only source of truth. Pasting a URL with `?a=b` moves the pairs into the table, and a preview line shows the final URL. (Rejected: two-way sync between URL text and table, a steady source of bugs.)
- **Decompression**: done by the app, with reqwest's gzip and brotli features left off. reqwest documents that automatic decompression removes `Content-Encoding` and `Content-Length`, which would make the headers panel wrong.
- **Response-to-variable**: a request holds rules such as `bearer = body $.data.token` or `header X-Token`. The value is written to the scope that currently defines that variable, or to the active environment if none does (the collection if no environment is active). There is no target setting to configure. Captured values stay in local state.

### WebSocket

- **Same request, different kind**: a WebSocket request is stored like any other, with URL, parameters, headers, auth and variables. In place of a body it has a list of saved messages, and Send becomes Connect. It reuses the resolver, inheritance and storage without special cases.
- **Library**: `reqwest-websocket`, because it runs on the reqwest client and so shares cookies, proxy and certificate settings with normal requests. (Rejected: `tokio-tungstenite` directly, because those settings would need a second implementation.)
- **Limits in v1**: reconnecting is manual, history records the connection but not the messages, and there is no code export or response-to-variable for WebSocket.

### Tests, CI and releases

- **One workflow, `.github/workflows/ci.yml`**: it runs on every pull request to `main` and on every push to `main`. Checks are `cargo test`, `clippy`, `fmt` and `cargo-deny`. On `main`, the release jobs start only after all checks pass.
- **Version**: the workflow takes the highest existing tag and raises the last number, so `v0.1.4` becomes `v0.1.5`. To start a new minor or major version, set it in `Cargo.toml`; if that is higher than the last tag, it is used as is. (Rejected: committing a version bump back to `main`, because it needs a bypass of branch protection and would trigger the workflow again.)
- **Version inside the app**: the tag is passed in at build time and shown in the window and in `askpad --version`, so a bug report names the exact release.
- **Release content**: `askpad-v0.1.5-linux-x86_64.tar.gz` with the binary, `LICENSE` and `README.md`, plus `askpad-v0.1.5-linux-x86_64.tar.gz.sha256`. Users check it with `sha256sum -c`. The archive keeps the executable permission, which a bare binary loses when downloaded. Release notes are generated from the merged pull requests.
- **Build environment**: an `ubuntu:22.04` container, so the binary needs glibc 2.35 or newer. (Rejected: the `ubuntu-latest` runner, because its newer glibc gives a binary that does not start on Ubuntu 22.04. Rejected: the `ubuntu-22.04` runner, because GitHub is reported to retire it in April 2027.)
- **Permissions**: the workflow is read-only by default, and only the tag and publish jobs may write. Third-party actions are pinned to a commit.

### Crates

| Need | Choice |
|---|---|
| Window | `eframe` 0.38 with `glow`, `egui_extras`, `egui_ltreeview` 0.11 |
| HTTP | `reqwest` 0.13 (rustls, http2, multipart, stream, socks, system-proxy), `tokio` |
| WebSocket | `reqwest-websocket` 0.6 |
| Cookies | `cookie_store` 0.22 |
| Data | `serde`, `serde_json`, `indexmap`, `uuid`, `tempfile`, `directories` |
| JSONPath | `serde_json_path` |
| YAML import | `serde_norway` |
| Highlighting | `syntect` with `fancy-regex` (no C dependency) |
| File dialogs | `rfd` |
| Tests | `wiremock`, `insta`, `egui_kittest` |
| Project checks | `cargo-deny` for dependency licenses and advisories |

`egui_ltreeview` tracks egui 0.38 today. If it lags behind a later egui release, the tree is replaced with our own widget rather than holding egui back.

## Risks & likely bugs

| Risk | Why it happens | Mitigation |
|------|----------------|------------|
| Large responses freeze the window | egui's `TextEdit` lays out the whole text; a 20 MB JSON body would stall frames | Prototype the viewer first (step 2). Read-only view that draws only visible lines, prepared off the UI thread. Wrap very long lines. Stop loading at 50 MB and offer "Download to file" |
| Old response replaces a new one | The user sends twice, or closes the tab during a request | Every send has an id; events with a stale id are dropped; sending again cancels the previous one |
| Token captured into the wrong environment | The user switches from dev to prod while the login request is running | The capture uses the environment that was active at send time |
| Failed login erases a good token | A 401 body has no `$.data.token` | Rules run only on 2xx. If the path is missing, the old value stays and a warning appears |
| Endless variable resolution | `a = {{b}}` and `b = {{a}}` | Track the names being resolved and report the cycle by name |
| Token with a trailing line break | Common when pasting; an HTTP header cannot contain it | Trim the ends of header values; if a break remains, name the header and variable in the error |
| Double-encoded query values | A pasted `%20` stored as is becomes `%2520` when sent | Decode when splitting the URL into the table, encode once when building it. Round-trip tests |
| `localhost:3000/x` fails | The URL parser reads `localhost:` as a scheme | If there is no `://`, add `http://` for localhost and IP addresses, `https://` otherwise |
| Variable breaks a JSON body | A value containing a quote is inserted as raw text | Keep raw insertion, since `"id": {{id}}` must work, but check the result and warn before sending |
| Edits lost to another program | The file changed on disk while the tab has unsaved changes | Compare content before saving; on a mismatch ask "Keep mine" or "Reload" |
| Half-written file after a crash | Direct overwrite | Write to a temporary file in the same folder, then rename |
| Broken file hides a collection | A merge conflict leaves invalid JSON in one request | Load each file on its own; show the broken one in the tree with its error and never overwrite it |
| File name collisions | "Get user" and "get-user" give the same name; Windows also reserves names such as `con` | Slug, compare ignoring case, add `-2`, and avoid reserved names |
| Import writes outside the folder | A request named `../../.bashrc` in a shared file | Every imported name goes through the slug function. Test with hostile names |
| Import uploads a private file | A shared collection has a file body pointing to `~/.ssh/id_rsa` | The import summary lists absolute paths, and those requests ask before their first send |
| Secrets leak through export | The user shares the exported JSON | Secret values are left empty by default. Including them needs a checkbox with a warning |
| Newer file format is damaged | An older app opens a newer collection and drops fields it does not know | Files carry a `version`; a newer one opens read-only |
| curl import misreads commands | Browsers copy `$'...'` quoting, which common shell parsers do not support; an unknown flag's value can be taken as the URL | Own tokenizer with `$'...'` and line continuations; a table of flags that take values; unknown flags listed as ignored |
| Wrong escaping in generated code | Quotes, backslashes, newlines or `${` in a body | One escape function per language, snapshot tests, and running the output against a local server |
| Busy WebSocket floods the app | A server sends thousands of messages per second; each one triggers a repaint and stays in memory | Group messages per frame, draw only visible rows, keep the last 10,000 messages or 50 MB, and show how many were dropped |
| WebSocket handshake fails on `wss://` | The client may negotiate HTTP/2, while the usual upgrade works over HTTP/1.1 | Use a separate HTTP/1.1-only client for WebSocket. Test against a TLS server that offers both |
| Connection outlives its tab | The user closes the tab or the app while connected | Closing a tab sends a close frame and ends the task. Test that no task remains |
| GraphQL errors look like success | Servers answer 200 with an `errors` array | Show a "GraphQL errors" marker next to the status |
| Two merges get the same version | Two workflow runs read the same last tag at the same time | A small job claims the version by pushing the tag. If the tag exists, it takes the next number and tries again |
| Release tag without files | The build fails after the tag was created | Running the failed job again finds the tag on that commit and reuses it. The release stays a draft until all files are uploaded |
| Tag does not start a build | Tags pushed with the workflow's own token do not trigger other workflows | Tag, build and publish are jobs of the same workflow |
| CI never runs | Git on this machine creates `master` as the first branch, and the workflow listens to `main` | Create the repository with `git init -b main` |

## Solution steps

### M1 Send

1. **Project setup**: `git init -b main`, connect it to `oloko64/askpad`, workspace with the two crates, `clippy` and `rustfmt` settings, `.gitignore`, the MIT `LICENSE`, a short README, this plan, a first test, and an empty eframe window.
   - **CI**: the checks above, for pull requests to `main` and for `main` itself.
   - **Release**: tag, Linux build, checksum and publish on every push to `main`. Before publishing, the workflow runs `sha256sum -c` and `askpad --version` on the finished archive. The first push creates `v0.1.0`.
   - **Protection**: `main` accepts changes only through pull requests with passing checks. This is a repository setting, applied after version 1.0 with your approval.
2. **Response viewer prototype**: a read-only viewer that draws only visible lines, tested with a 20 MB formatted JSON, a 5 MB single-line file and non-Latin text. Do this before anything else: if it cannot be made smooth, the choice of egui must be reconsidered while it is still cheap. **Done**: a frame takes about 0.3 ms for 21 MB of formatted JSON and about 5 ms for a 5 MB single line, so egui stays.
3. **Core model**: `Request`, `Body`, `Auth`, `KeyValue` (with an enabled flag), `Collection`, `Environment`, with serde round-trip tests.
4. **HTTP engine**: background runtime, send and cancel, timeout, redirect and certificate options, decompression, size and time measurements. Tests with `wiremock` cover each body type, gzip, a redirect, a timeout and a cancel.
5. **Main screen**: method and URL bar with Send, tabs for Params, Headers, Auth and Body (including the GraphQL query and variables fields), and a response panel with Body (Pretty and Raw), Headers, status, time and size. Copy and Save for the response.

### M2 Collections

6. **Storage**: load and save the folder layout, atomic writes, slugs, ordering, per-file errors, format version. Tests run in temporary folders.
7. **Sidebar**: several collections open at once; create, open, rename, duplicate, delete, drag to reorder, folders. Delete moves items to a trash folder in local state, with an undo message.
8. **Variable resolver**: the three scopes, nesting, cycles, missing names, built-ins, and the source of each value. Pure functions with table-driven tests.
9. **Prepared request**: merges collection headers and auth, resolves variables and builds the final URL. The engine switches to it.
10. **Variables in the UI**: editors for collection, environment and request variables, the environment dropdown, secret flag, coloring, hover and completion.
11. **Tabs and drafts**: open several requests, unsaved marker, Ctrl+S, session restore, reload on focus, and the conflict prompt.

### M3 Code

12. **Code generation**: curl, JavaScript (`fetch`), Python (`requests`), Rust (`reqwest`) and Go (`net/http`), each a function from `PreparedRequest` to text. A "Copy as code" panel with a switch between real values and `{{variables}}`. Snapshot tests, plus tests that run the output against a local server.
13. **curl import**: tokenizer and flag table, reachable from a menu and by pasting a curl command into the URL bar. Tests use commands copied from Chrome and Firefox, and a round trip through our own curl output.

### M4 Flow

14. **Response-to-variable**: rule editor on the request, JSONPath and header sources, result shown next to the response. Local values show a "local" badge with a reset button.
15. **Cookies**: one jar per collection, saved in local state, with a small list to view and delete cookies, and a switch to turn them off per request.
16. **History**: the last 200 sends per collection, stored in local state with unresolved variables and response bodies up to 256 KB. Open an entry as a new tab, clear history, or turn it off.

### M5 WebSocket

17. **WebSocket engine**: connect, send text and binary, receive, ping and pong, and close with code and reason, all through the background thread. Tests run against a local echo server, including a server that disconnects and one that floods.
18. **WebSocket screen**: Connect and Disconnect, a message editor with saved messages and variables, and a live log with direction, time and size, a text filter, a clear button and formatted JSON.

### M6 Interchange

19. **JSON export and import**: a whole collection, folder or single request as one JSON file with its own extension. Import always creates a new collection id.
20. **Postman**: import v2.0 and v2.1 collections and environment files, export v2.1. A path parameter `:id` becomes `{{id}}` with a request variable. Folder auth stays in the folder. Postman has no headers for folders, so the export copies them into the requests. GraphQL bodies map both ways. WebSocket requests are left out of the export and listed in its summary.
21. **Insomnia**: import v5 YAML (the current default) and v4 JSON, including GraphQL and WebSocket requests. `{{ _.name }}` becomes `{{name}}`.
22. **Bruno**: import a folder of OpenCollection YAML, including GraphQL and WebSocket requests.
23. **Import summary**: every importer reports what it could not convert (scripts, OAuth 2, template tags, gRPC) instead of dropping it silently.

### M7 Finish

24. **Polish**: Ctrl+Enter send, Ctrl+N new, Ctrl+W close, Ctrl+K quick open, Ctrl+F search in the response, light and dark theme, interface scale.
25. **UI tests**: `egui_kittest` runs for the main flow: create a collection, add a variable, send, read the response.
26. **Version 1.0**: icon, README with screenshots, short contributing and security notes, a size and speed check of the release build. Add Windows and macOS binaries with checksums to the same release workflow. They are unsigned at first, so both systems show a warning; signing needs paid certificates and can follow later. Setting `1.0.0` in `Cargo.toml` makes the merge publish `v1.0.0`.

## Out of scope

- Scripts, assertions and a collection runner. Response-to-variable covers the common login case.
- AWS signatures and a custom proxy setting. The system proxy works. Client certificates and OAuth 2 came after version 1, but without the password and implicit grants, which are not safe enough.
- gRPC, GraphQL schema browsing and completion, and GraphQL subscriptions.
- Accounts, cloud sync and team features. Git covers sharing, only with a click.
- OpenAPI import. It is the best candidate for after v1.
- Package formats such as `.deb` and Flatpak, publishing to crates.io, and Linux on ARM.

## Definition of Done

- [x] Two collections can be open at once, and closing and reopening the app restores them with their tabs and unsaved drafts
- [x] `{{bearer}}` defined in the collection, the environment and the request resolves to the request value; removing it falls back to the environment, then to the collection
- [x] A variable works in the URL, a query parameter, a header name, a header value, an auth field and each body type, each covered by a test
- [x] A missing variable and a circular variable both give an error that names them
- [x] A 20 MB JSON response scrolls without visible stutter, and the window stays responsive while it loads
- [x] Cancelling or resending never shows the response of the earlier request
- [x] A login request fills `{{bearer}}`, and the next request uses it without manual steps; a 401 leaves the old value in place
- [x] After setting a secret and capturing a token, `git status` in the collection folder shows no secret value
- [x] Generated curl, JavaScript, Python, Rust and Go code reaches a local test server with the same method, URL, headers and body as the app, including a body with quotes, newlines and `${`
- [x] A curl command copied from Chrome with `$'...'` quoting imports correctly
- [x] The app's JSON export imports back into an identical collection, apart from ids and secret values
- [x] A GraphQL request with variables runs against a test server, and a 200 answer with `errors` is marked as such
- [x] A WebSocket request with `{{bearer}}` in a header connects over `ws://` and `wss://`, exchanges messages, and closes cleanly when its tab is closed
- [x] The window stays responsive while a server sends 5,000 messages per second
- [ ] A collection exported as Postman v2.1 opens in Postman, Insomnia and Bruno *(the libraries of Postman and Bruno read it correctly; not yet opened in the three apps)*
- [x] Sample Postman, Insomnia (v4 and v5) and Bruno collections import with a summary of what was skipped
- [x] A hostile import with `../` in names writes nothing outside the collection folder
- [x] A request file with invalid JSON shows an error in the tree while the rest of the collection loads
- [x] `cargo test`, `cargo clippy -- -D warnings` and `cargo fmt --check` pass in CI on Linux, Windows and macOS
- [ ] A pull request to `main` with a failing test shows a failed check and cannot be merged *(needs branch protection, which GitHub offers for this repository once it is public)*
- [x] Every merge to `main` creates exactly one new tag and one release with the Linux archive and its `.sha256` file, including two merges within a minute
- [x] The downloaded archive passes `sha256sum -c`, starts on Ubuntu 22.04, and `askpad --version` prints the tag
- [x] A failing test on `main` creates no tag and no release
- [x] The repository has the MIT license and a README, and `cargo-deny` reports no incompatible dependency license
- [x] `v1.0.0` also has Windows and macOS binaries, and each one was started once on that system

## References

- [Insomnia import and export formats](https://developer.konghq.com/insomnia/import-export/)
- [Bruno import](https://docs.usebruno.com/get-started/import-export-data/import-collections) and [OpenCollection YAML](https://docs.usebruno.com/opencollection-yaml/overview)
- [Postman collection schemas](https://learning.postman.com/docs/collections/collections-schemas)
- [reqwest-websocket](https://github.com/jgraef/reqwest-websocket)
- [reqwest ClientBuilder, automatic decompression](https://docs.rs/reqwest/0.12.3/reqwest/struct.ClientBuilder.html)
- [Ubuntu 22.04 runner retirement](https://agentdeals.dev/shutdowns/github-actions-2027-03-23-github-actions-ubuntu-22-04-runner-images-ubuntu-22-04-ubuntu-22-04-arm) (secondary source)
