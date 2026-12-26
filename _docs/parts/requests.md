# Requests and responses

| Task | Start here |
|---|---|
| The fields of a request, environment or collection | [model.rs](../../crates/askpad-core/src/model.rs), then "Add a field to a request" below |
| `{{variables}}` | [variables.rs](../../crates/askpad-core/src/variables.rs) (`Scopes`, `Resolver`) |
| Built-in variables such as `{{$uuid}}` | [built_ins.rs](../../crates/askpad-core/src/built_ins.rs) (`BUILT_INS`, `value`) |
| Filling a request with its collection and variables | [resolve.rs](../../crates/askpad-core/src/resolve.rs) |
| Splitting a typed address and building the final one | [url.rs](../../crates/askpad-core/src/url.rs) |
| Sending, downloads, canceling | [http.rs](../../crates/askpad-core/src/http.rs) (`Engine`), [prepare.rs](../../crates/askpad-core/src/prepare.rs) |
| Showing the request that was sent | [sent.rs](../../crates/askpad-core/src/sent.rs) (`Sent`), `trace` in [resolve.rs](../../crates/askpad-core/src/resolve.rs), [sent_panel.rs](../../crates/askpad/src/sent_panel.rs) |
| Values taken from responses | [capture.rs](../../crates/askpad-core/src/capture.rs), [app/captures.rs](../../crates/askpad/src/app/captures.rs) |
| Filtering JSON, and the path of a value | [filter.rs](../../crates/askpad-core/src/filter.rs), [locate.rs](../../crates/askpad-core/src/locate.rs), [json_filter.rs](../../crates/askpad/src/json_filter.rs) |
| Tokens of OAuth 2 | [oauth/](../../crates/askpad-core/src/oauth/mod.rs) (`Tokens`, `TokenSource`), [token_panel.rs](../../crates/askpad/src/token_panel.rs), [app/tokens.rs](../../crates/askpad/src/app/tokens.rs) |
| WebSocket | [socket.rs](../../crates/askpad-core/src/socket.rs), [socket_panel.rs](../../crates/askpad/src/socket_panel.rs) |
| Server-sent events | [stream.rs](../../crates/askpad-core/src/stream.rs), the parser in [sse.rs](../../crates/askpad-core/src/sse.rs), [stream_panel.rs](../../crates/askpad/src/stream_panel.rs) |
| The log of a connection, and its limits | [log.rs](../../crates/askpad-core/src/log.rs), [message_list.rs](../../crates/askpad/src/message_list.rs) |
| Decompressing and decoding a response | [decode.rs](../../crates/askpad-core/src/decode.rs), [json.rs](../../crates/askpad-core/src/json.rs), [document.rs](../../crates/askpad-core/src/document.rs), [folding.rs](../../crates/askpad-core/src/folding.rs) |
| Images in a response | [picture.rs](../../crates/askpad-core/src/picture.rs) |
| Cookies, history | [cookies.rs](../../crates/askpad-core/src/cookies.rs), [history.rs](../../crates/askpad-core/src/history.rs), [cookie_window.rs](../../crates/askpad/src/cookie_window.rs), [history_window.rs](../../crates/askpad/src/history_window.rs), [app/history.rs](../../crates/askpad/src/app/history.rs) |

**Sending.** `Tab::send` → `resolve` (settings of the collection and its folders from `App::context`, variables) → `prepare` (the exact request) → `Engine::send` on a background thread. The answer comes back through `Engine::poll` in `App::receive_responses`. Code generation uses the same prepared request, so copied code does what the app does.

**The sent request.** `Tab::send` keeps a `Sent` in `Tab::sent_view`, for the tab "Request".

- It has every text twice: as it was sent, and with dots. `trace` fills in the request two times. The second time, `Resolver::repeat_hidden` puts `HIDDEN` in the place of secrets and uses the same values for built-in variables as the first time, so both must go through the texts in the same order. Typed secrets become variables in a copy first.
- Do not look for secrets in the finished request instead. They change their form in an address, in Base64 and in JSON.
- If the hidden version cannot be prepared, for example because a port is secret, everything is hidden.
- `Event::Sending` has the request as it is really sent, with cookies and the token. `Trip::final_request` adds what the HTTP library would add later. It comes again for every redirect, and `Event::Answered` has the status of each answer. Downloads and WebSocket do not report them. Without `Event::Sending`, nothing was sent.
- Each `Event::Sending` after the first adds a `Step`. `Sent::header_changes` compares a step with the one before. The addresses of redirects come from the server, so their query is always hidden, and so is every part of the path that is a secret of the request.
- It is only in memory. The history and `SavedTab` must not get it. A new send replaces it, which also hides the secrets again.

**Redirects.** `Trip::follow` follows them, never the HTTP library, for every way to send. Its rules are those of browsers: what becomes a `GET`, and which headers another server does not get. The test `redirects_change_the_request_like_browsers_do` has all cases.

- Another server gets no secrets: no `Authorization`, no typed `Cookie`, no login in the address, no header in `PreparedRequest::secret_headers`, and no WebSocket protocol if that header has a secret. If the body has a secret and would be sent again, the send ends with an error. `Options::redirect_secrets` allows all of it for one request and is off by default.
- `PreparedRequest::find_secrets` finds these parts by comparing the request with the hidden version from `trace`. `Tab::prepare_resolved` calls it for every way to send. Without it, only the headers that `is_secret_header` recognizes and the API key are known, and `has_secret_body` looks for known keys and names. If there is no hidden version, everything counts as secret.
- A file is sent again, because askpad does not look into it. Cookies of the collection come from the `Jar`, which only gives them to their own server.
- Copied code follows redirects by the rules of its own library, so it does not have this protection.
- The import never turns the option on.

**Auth and headers from outside.** The innermost folder wins, then the collection. `tab::Context::collection` has them merged, `inherited_auth` says where the auth comes from, and `problem` blocks sending and copying code if a folder cannot be read. `App::move_item` tells the user when a move changes them.

**OAuth 2.** `Auth::OAuth2` only says how to get a token.

- `prepare` puts `oauth::PLACEHOLDER` into the `Authorization` header and a `TokenSource` into `PreparedRequest::token`. `Tab::prepare` connects it with the tokens of the collection. A header that was typed by hand wins, and then there is no `TokenSource`.
- `Trip::authorize` replaces the placeholder in the task of the engine, before the request is sent. `TokenSource::access` uses the known token, or gets a new one first. The call to the token server runs in a task of its own, so canceling the send does not lose a new refresh token. One lock per `Key` lets requests at the same time share one refresh.
- A `Key` is a hash of the filled-in settings and the environment, so another environment or setting never gets the token.
- A send never opens the browser. If a login is needed, the error has `NEEDS_LOGIN`, and the response shows "Get token". `Engine::get_token` does the login: `Event::LoginStarted` has the address for the browser, `Event::TokenReceived` is the end. `Event::TokensChanged` says that a send got a token that must be saved.
- `Login` listens only on this computer, and only until the answer with the right `state`.
- A login goes only to servers that the user confirmed (`TokenSource::unconfirmed`, `Tokens::allow`). The core checks it again, so a new way to send cannot forget it. The first click on "Get token" is enough for servers with https.
- `Connection::post_form` uses the certificates of the request, but no cookies, and follows no redirect. Only `error` and `error_description` of an answer are shown, without the secrets that were sent.
- After a 401, askpad only offers a new token. It never sends the request again by itself.

**Proxy.** One setting for all requests. See [proxy.md](proxy.md).

**Client certificates.** `Tab::prepare` adds the ones that the request can use. See [certificates.md](certificates.md).

**Variables.** The request wins over the environment, the environment over the collection, and the collection over the built-in variables. `Resolver` replaces names and collects problems. A variable without a value is a problem too, whether it is secret (`Problem::NoValue`) or not (`Problem::Empty`). Otherwise `DELETE /users/{{id}}` would go to `/users/`. Every problem stops the request until "Send anyway". New variables start as secret, unless the secrets are locked (`Secrets::Editable` in [fields.rs](../../crates/askpad/src/fields.rs)). Rows with the same name keep separate secrets (`secret_keys` in [state.rs](../../crates/askpad-core/src/state.rs)).

**Mistakes in JSON.** `resolve::check_json` adds a problem if the body must be JSON (`Body::json`: a JSON body, or a text with a JSON content type) and is not. The text with the values decides, because it is what is sent. The reason and the line come from the text with the names of the variables, so a message never shows a value: `Problem::InvalidJson` if it was typed wrong, and `Problem::BrokenJson` if only the values break it. An empty body is no mistake. `Tab::check_json` finds the note above the editor in the same way, also for the variables of GraphQL. `prepare` always refuses wrong ones, because the body cannot be made from them. YAML and messages are not checked.

**Hidden values.** `Resolver::preview` puts `HIDDEN` in the place of secrets, and `with_dots` makes that readable. Use it for everything that is only shown. Lists use `reveal_button` and `DOTS` from [fields.rs](../../crates/askpad/src/fields.rs), and `is_secret_header` decides which headers of a response are hidden.

**Captured values.** They count as secret in every scope (`State::apply`). They go to the scope that has the name. If that is the request, `Tab::without_captured` keeps them out of the file. `capture::find` copies numbers, lists and objects from the text of the response, because `serde_json::Value` rounds large and exact numbers. "Use as variable…" adds a rule and runs only that one (`App::use_as_variable`). If the request changed since it was sent, or the response is from the history, it only adds the rule.

**Formatting JSON.** `json::reindent` limits how deep and how much it indents (`MAX_INDENTED_DEPTH`, `MAX_INDENTS`). Otherwise a small body with many levels would fill the memory. Deeper lines keep their line breaks, and no value changes.

**YAML.** `http::body_text` first tries JSON. Otherwise `Syntax::of_content_type` recognizes YAML by the `content-type`. It is only used for folding: YAML is not formatted, checked or colored.

**Places in JSON.** `location_at` finds the path of a byte offset, and `ranges_of` finds the places of many paths in one pass. Both work on the text, so nothing is rounded, and both take the last of two equal names, as `serde_json` does. `location_at` must not call itself for each level, because a response can be nested deeper than the stack allows.

**The filter.** `Filter` has a thread that reads the body once and answers only the newest path. It cuts the matches out of the text, at most 10,000. `Matches::location` turns a path in the matches into the path in the body. The filter works on the formatted body and is not saved.

**Server-sent events.** If the response has the type `text/event-stream`, `Engine` reports `Event::Streaming` instead of `Event::Finished`, as soon as the headers are there. From then on, the `Stream` in it owns the connection: `stop` or dropping it ends the task, and `Engine::cancel` no longer does. The timeout (`Limit`) counts until then, and for other responses until the end of the body. `StreamDecoder` decompresses each part as it arrives. askpad never connects again by itself.

**Images.** `picture::read` finds the format from the first bytes, because servers often send the wrong type. If it finds an image, the body has no text. The bytes can come from a hostile server, so the limits are set before anything is decoded. Pictures are kept with at most 4,096 pixels on a side, and `ResponseBody::bytes` stays as it was received.

**History.** It keeps requests without the values of their secrets, and only text bodies of responses. Each collection has one, and requests outside of a collection share one. The limit (`MAX_ENTRIES`) counts for all requests of a collection together.

- `Scope` in `history_window.rs` says what the window shows: a collection ("History…" in its menu), one request ("History…" in its menu, or "History" next to the response), or requests outside of a collection ("History of unsaved requests…" in the ⚙ menu). While the secrets are locked, all of them are disabled.
- `Summary::path` is the file that a request was sent from. The history of one request is the list of its collection, limited to this path. Entries of older versions have none. Do not guess it by name.
- A click on an entry opens a copy, not the request itself. `Tab::history` (`HistoryCopy`) marks it until it is saved as a new request, and `SavedTab` keeps it. `Tab::saved` is what was sent, so the copy counts as unchanged until it is edited. The same entry is opened again only if its copy was edited or sent.
- `HistoryCopy::original` is the request that the entry was sent from, for "Open original". It follows the file, as `Summary::path` does: `App::moved` and `App::forget_history` change both.
- `Tab::origin` is set when a request is sent, because the tab can be saved, renamed or detached before the answer arrives. `App::record` uses only this.
- Everything that renames or moves a request must call `App::move_history`, as `App::moved` does. Everything that deletes or creates one must call `App::forget_history`, or a new request gets the entries of an older one with the same path.
- These functions change nothing while the store is locked or if the index cannot be read. An item that is renamed while locked therefore loses its entries. They are still in the history of the collection.

## Add a built-in variable

1. Add its name and description to `BUILT_INS` and its value to `value` in `built_ins.rs`. Use the name of Postman if it has one, so that import and export need nothing else.
2. If Postman does not have it, add it to `ONLY_ASKPAD` in `export.rs`.
3. Data about people and addresses must be reserved for examples, such as `example.com`.
4. Add its pattern to the test, and its name to the table in the README.

## Add a field to a request

1. Add it in `model.rs` with `#[serde(default, skip_serializing_if = …)]`, so old files still load.
2. Fill in its variables in `resolve.rs` and use it in `prepare.rs`.
3. Add its editor in `request_panel.rs`.
4. Check it for secrets in `sync/leaks.rs` (`Scan::request`).
5. Look at the importers, `export.rs`, and the snapshots of `codegen/`.
