# Import, export and code

| Task | Start here |
|---|---|
| Import | [import/](../../crates/askpad-core/src/import/mod.rs), one file per program, and [app/transfer.rs](../../crates/askpad/src/app/transfer.rs) |
| Export | [bundle.rs](../../crates/askpad-core/src/bundle.rs), [export.rs](../../crates/askpad-core/src/export.rs) (Postman), [app/transfer.rs](../../crates/askpad/src/app/transfer.rs) |
| Copy as code | [codegen/](../../crates/askpad-core/src/codegen/mod.rs), one file per language, [code_window.rs](../../crates/askpad/src/code_window.rs) |

- Every import and export goes through `Bundle`. An importer returns `Converted`, with notes about what it could not take over.
- `read_path` finds out which program a file comes from.
- A request that names a file of this computer is not trusted after an import. The file is in `State::unconfirmed_files` until the user confirms it.
- Every file for others goes through `export::write`, which removes secrets with `Bundle::without_secrets`. There is no way to write a readable file with secrets.
- An export with secrets is an `Encrypted` bundle with a password of its own (`export::write_encrypted`), only in the format of askpad. It does not use the key store, so it opens on every computer. Its version is 2, so older versions refuse it instead of importing an empty collection.
- `import::read_path` returns `Import::Encrypted` for such a file. The password function runs on a thread (`Transfer` in [app/transfer.rs](../../crates/askpad/src/app/transfer.rs)).
- Code generation starts from `PreparedRequest`, so the code sends what the app sends. The window shows the names of variables until "Fill in variables" is on, since the values can be secret. Until then, typed secrets are shown as the variables that they become when they are saved. Client certificates are only mentioned (`with_certificate`). The snapshots in `codegen/snapshots` show the expected text.
