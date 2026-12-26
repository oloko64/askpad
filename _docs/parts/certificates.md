# Client certificates

| Task | Start here |
|---|---|
| The list of a collection, and which row an address gets | [certificates/mod.rs](../../crates/askpad-core/src/certificates/mod.rs) (`Certificate`, `Host`, `Candidates`) |
| Reading PEM, DER, PFX and P12 files | [certificates/read.rs](../../crates/askpad-core/src/certificates/read.rs) (`read`) |
| The TLS options of every client | [certificates/tls.rs](../../crates/askpad-core/src/certificates/tls.rs) (`Tls`) |
| Sending them, also after a redirect | [http.rs](../../crates/askpad-core/src/http.rs) (`Trip`, `Clients`) |
| The section "Certificates" in the settings | [certificate_panel.rs](../../crates/askpad/src/certificate_panel.rs) (`CertificatePanel`) |
| Tests against real servers | [tests/certificates.rs](../../crates/askpad-core/tests/certificates.rs) |

**Where they belong.** To a collection, with one host per row. A row can be limited to one environment. They are in `certificates/<id>.json` in the user data folder, never in a file of the collection.

**What is stored.** The content of the certificate and its key, not the path. The passphrase of the file is used once and forgotten. `Identity` has no function that shows the key, its `Debug` leaves it out, and only the private type `Saved` can be written, through `LocalStore::save`.

**Choosing.** `App::context` fills in the variables of the hosts and builds `Candidates`. The variables of the request are left out on purpose: a request from somebody else must not decide who gets a certificate. A row for the selected environment wins, then an exact host over `*.`, then a host with a port, then the first row. Only `https` and `wss` addresses get one.

**Redirects.** A certificate is a setting of the HTTP client, and `reqwest` would show it to every host on the way. `Trip::follow` therefore follows redirects itself, and `Trip::request` chooses again for each address. See "Redirects" in [requests.md](requests.md).

**Kept connections.** `Clients` keeps one client for each certificate. The id of an `Identity` changes with its content. `Engine::forget_clients` drops them after a change in the settings.

**Two setups.** `rustls` only parses certificates of version 3, and `reqwest` lets it compare the certificate with the key. `Tls::apply` therefore looks at the version of the first certificate, for `Clients::get` and for `check` in `read.rs`:

- Version 3, or no certificate: the setup of `reqwest`.
- Older: `Tls::config` builds a `rustls::ClientConfig`, which does not parse the certificate. `reqwest` then **ignores its own TLS options without a message**, so `Tls::config` sets them: the check of the server (`rustls-platform-verifier`, or `AcceptEverything` only if "Check certificates" is off) and the HTTP versions (ALPN). `certified_key` compares the key.

A new TLS option must be set in both. `rustls` must have the version that `reqwest` uses, or no client with an old certificate can be built. Servers always need a certificate of version 3, unless the check is off.

**Errors.** Servers answer with TLS alerts. `describe` turns those about certificates into `NEEDS_CERTIFICATE` or `REFUSES_CERTIFICATE`, and `response_panel::failure` says what to do. If the server closes the connection at once, Windows can lose the alert. `describe` then only says that the server may require one (`MAY_NEED_CERTIFICATE`). With TLS 1.2, a missing certificate is often only a `HandshakeFailure`.

**Tests.** `Authority::old_client` makes certificates of version 1 and 2, because `rcgen` only writes version 3, and `AnyVersion` accepts them on the server. The helper `with` turns the check of the server off, `checked` leaves it on.

**Not possible yet.** An own certificate authority, keys on a smart card or in the key store of the system, and importing certificates from other programs.
