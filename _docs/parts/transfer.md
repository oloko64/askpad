# Import, export and code

| Task | Start here |
|---|---|
| Import | [import/](../../crates/askpad-core/src/import/mod.rs), one file per program, and [app/transfer.rs](../../crates/askpad/src/app/transfer.rs) |
| Export | [bundle.rs](../../crates/askpad-core/src/bundle.rs), [export.rs](../../crates/askpad-core/src/export.rs) (Postman), [app/transfer.rs](../../crates/askpad/src/app/transfer.rs) |
| Only the secrets of a collection | [secrets.rs](../../crates/askpad-core/src/secrets.rs) (`Secrets`, `SecretsFile`), [app/secrets_file.rs](../../crates/askpad/src/app/secrets_file.rs) |
| Copy as code | [codegen/](../../crates/askpad-core/src/codegen/mod.rs), one file per language, [code_window.rs](../../crates/askpad/src/code_window.rs) |

- Every import and export goes through `Bundle`. An importer returns `Converted`, with notes about what it could not take over.
- `read_path` finds out which program a file comes from.
- OpenAPI 3 and Swagger 2.0 are in [openapi/](../../crates/askpad-core/src/import/openapi/mod.rs). `swagger::convert` brings version 2 into the form of version 3, so `Reader` only knows that one.
  - `Reader::operations` goes through the paths, `address` makes the URL and its variables, `parameters` and `rows` the rows, `body` and `form` the body, `servers` the variables and environments, and `choose` the auth.
  - Optional parameters and form fields are off, unless an example of the whole form has them. An id without a value is an empty variable, which stops the request. A field with a secret name and no value becomes an empty secret.
  - `example.rs` uses the values of the file first (`written`), then makes some up from the schema (`build`). Schemas can contain themselves or grow very fast, so `Budget` limits the depth, each example and all examples together. Keep every new walk through a schema inside it.
  - `target_of` only follows references inside the file. An import never opens another file or address.
- A request that names a file of this computer is not trusted after an import. The file is in `State::unconfirmed_files` until the user confirms it.
- Every file for others goes through `export::write`, which removes secrets with `Bundle::without_secrets`. The one exception is the readable export of secrets, see below.
- An export with secrets is an `Encrypted` bundle with a password of its own (`export::write_encrypted`), only in the format of askpad. It does not use the key store, so it opens on every computer. Its version is 2, so older versions refuse it instead of importing an empty collection.
- A readable file with settings that older versions would leave out has the version `EXTENDED_BUNDLE_VERSION` (`Bundle::needed_version`). All others keep version 1.
- Folders keep their headers and auth (`Item::Folder`). Variables of folders in other programs are copied into the requests that need them (`Parent::add_variables`). Postman has no headers for folders and collections, so its export copies them into the requests.
- The settings of OAuth 2 are taken over and exported, but never a token. `finish_oauth2` tells the user when the redirect address must be changed.
- `import::read_path` returns `Import::Encrypted` for such a file. The password function runs on a thread (`Transfer` in [app/transfer.rs](../../crates/askpad/src/app/transfer.rs)).
- "Export secrets…" and "Import secrets…" of a collection move only the secrets, as `Secrets`: the values by scope and name, like `State::values`. Typed secrets that are still in a field get the name that they would get when they are saved. Values from responses are left out.
  - The version is `SECRETS_VERSION` (4), encrypted or not, so older versions refuse the file. `import::read_path` returns `Import::Secrets`, and "Import" in the main menu then points to "Import secrets…".
  - `Secrets::write_readable` is the only function that writes readable secrets. Only the confirmed path of the window may call it: it needs a warning and a second click each time (`Modal::ExportReadable`), and the choice is never remembered. It refuses the collections folder and every collection. The user owns this file and is responsible for it: askpad does not encrypt it, track it or delete it.
  - `Secrets::add_to` gives a value only to a secret variable with the same scope and name, through `State::store`. It lists all others by name and never changes a file of the collection. `Secrets::compare` counts first what would change.
  - `App::refresh_secrets` shows the new values in open requests, but keeps a value that was typed and not saved.
- Code generation starts from `PreparedRequest`, so the code sends what the app sends. The window shows the names of variables until "Fill in variables" is on, since the values can be secret. Until then, typed secrets are shown as the variables that they become when they are saved. A token of OAuth 2 is `<access token>` until then. Client certificates are only mentioned (`with_certificate`). The snapshots in `codegen/snapshots` show the expected text.
