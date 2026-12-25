# Import, export and code

| Task | Start here |
|---|---|
| Import | [import/](../../crates/askpad-core/src/import/mod.rs), one file per program, and [app/transfer.rs](../../crates/askpad/src/app/transfer.rs) |
| Export | [bundle.rs](../../crates/askpad-core/src/bundle.rs), [export.rs](../../crates/askpad-core/src/export.rs) (Postman), [app/transfer.rs](../../crates/askpad/src/app/transfer.rs) |
| Copy as code | [codegen/](../../crates/askpad-core/src/codegen/mod.rs), one file per language, [code_window.rs](../../crates/askpad/src/code_window.rs) |

- Every import and export goes through `Bundle`. An importer returns `Converted`, with notes about what it could not take over.
- `read_path` finds out which program a file comes from.
- A request that names a file of this computer is not trusted after an import. The file is in `State::unconfirmed_files` until the user confirms it.
- Secrets are left out of an export unless the user asks for them.
- Code generation starts from `PreparedRequest`, so the code sends what the app sends. The window shows the names of variables until "Fill in variables" is on, since the values can be secret. The snapshots in `codegen/snapshots` show the expected text.
