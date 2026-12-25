# Proxy

| Task | Start here |
|---|---|
| The setting, the login, and what an error means | [proxy.rs](../../crates/askpad-core/src/proxy.rs) (`Setting`, `Login`, `Address`, `Proxy`) |
| Using it for every client | `Clients::get` in [http.rs](../../crates/askpad-core/src/http.rs), `fetch` in [updates.rs](../../crates/askpad-core/src/updates.rs) |
| The window "Proxy…" | [proxy_window.rs](../../crates/askpad/src/proxy_window.rs), handled in [app/proxy.rs](../../crates/askpad/src/app/proxy.rs) |
| Tests against real proxies | [tests/proxy.rs](../../crates/askpad-core/tests/proxy.rs) |

**Where it belongs.** To the computer, for all collections. In a file of a collection, it could send the traffic of others somewhere else.

**What is stored.** `Setting` is in `preferences.json`, which is readable, so it has only `has_login`. The user name and the password are in `proxy.json`, through `LocalStore::save`. `Address::parse` takes a login out of a typed address, and `Proxy::new` refuses a setting that still has one.

**What uses it.** Requests, downloads, WebSocket, the token server and the check for updates. A new HTTP client must call `Proxy::check` before it sends and `Proxy::apply` while it is built. Git has its own setting.

**When it is not complete.** `Proxy::check` stops everything that would go through the proxy if the login is locked or missing, and everything if the address is not valid. askpad never goes around the proxy instead. Hosts in `Setting::direct` still work without the login. `App::use_proxy` must run again when the secrets are opened.

**Changes.** `Engine::set_proxy` starts with new clients, so the next request does not use an old connection. Running requests keep the old setting. `Engine::forget_clients` keeps the proxy.

**Same as the system.** `reqwest` reads the settings of Windows and macOS. On Linux, it only reads variables such as `HTTPS_PROXY`, and the window says so.

**Errors.** `reqwest` does not tell whether it used a proxy. `Proxy::intercept` asks the same `Matcher` of `hyper-util`. The types of its errors are private, so `Proxy::explain` looks for their texts. After an update of `reqwest` or `hyper-util`, `tests/proxy.rs` fails if a text changed.

- For `http`, a proxy with a wrong login answers with the status 407 itself. `Proxy::refusal` makes an error of it.
- For `https`, the library keeps only the status 407 of a refused `CONNECT`. For every other one, the error can only say that the proxy did not connect.
- Errors name the proxy without its login.

**Not possible.** A proxy for one collection or request, automatic configuration (PAC), NTLM and Kerberos.
