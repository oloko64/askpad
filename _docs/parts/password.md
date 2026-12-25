# Password and encryption

| Task | Start here |
|---|---|
| Encryption and the password | [vault.rs](../../crates/askpad-core/src/vault.rs), [local.rs](../../crates/askpad-core/src/local.rs), [password.rs](../../crates/askpad/src/password.rs), [app/locking.rs](../../crates/askpad/src/app/locking.rs) |

## How it works

- `vault.json` holds a `Header`. The password (Argon2id) only encrypts a random `Key`, and that key encrypts the files (XChaCha20-Poly1305). Changing the password therefore does not touch the files.
- The name of a file is part of its encryption, so files cannot be swapped.
- `LocalStore` is in one of three states: no password, locked or unlocked. `load` and `save` encrypt by themselves. `load_plain` and `save_plain` are only for `PREFERENCES_FILE`.
- Setting or removing the password converts all files. `Conversion` in the header says that this is not finished, so an interrupted conversion continues at the next unlock.
- `save` also looks at `vault.json`, so a second window with an old state cannot write unencrypted files.

## In the window

- `PasswordWindow` has the pages unlock, forgotten, set, change and remove. It works on a thread, because the password function is slow on purpose.
- Until there is an answer at the start, `App::is_waiting_for_password` stops everything else.
- Without the password, collections work. `Scopes::is_locked` turns a missing secret into `Problem::Locked`.
- `App::guard_drafts` asks before drafts are lost, since they cannot be saved while locked.
