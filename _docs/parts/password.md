# Encryption, key store and password

| Task | Start here |
|---|---|
| What opens the files | [vault.rs](../../crates/askpad-core/src/vault.rs) (`Header`, `Key`) |
| The key store of the system | [key_store.rs](../../crates/askpad-core/src/key_store.rs) (`KeyStore`, `SystemKeyStore`, `MemoryKeyStore`) |
| Opening, and changing the protection | [local.rs](../../crates/askpad-core/src/local.rs) (`LocalStore`, `Protection`, `Note`) |
| The window | [password.rs](../../crates/askpad/src/password.rs), [app/locking.rs](../../crates/askpad/src/app/locking.rs) |

## The design

- Everything in the user data folder is encrypted from the first start, with nothing to type. There is no way to turn this off.
- A random `Key` encrypts the files (XChaCha20-Poly1305). The name of a file is part of its encryption, so files cannot be swapped.
- `vault.json` holds a `Header` with that key, encrypted by what protects it:

| `Protection` | What opens the files |
|---|---|
| `KeyStore` | A second random key in the key store of the system. The default |
| `Both` | That second key **and** the password (Argon2id). Neither one is enough alone |
| `Password` | Only the password. Exists only on a computer without a key store, and for files of older versions that could not be converted yet |
| `New` | Nothing was encrypted yet |

- A password is added to the key store and never replaces it, so a weak password cannot make the files less safe.
- `password_problem` refuses short and common passwords. It is checked in `LocalStore`, not only in the window. Passwords that exist already stay valid.

## The key store

- `Failure::Missing` means that the computer has none. Only then is a password alone enough, and only for a new start. Never save a readable key, and never save without encryption.
- `Failure::NoAnswer` means that it is locked or does not answer. The user can try again.
- **Never create a new key while encrypted data exists.** A locked key store on Linux can say that a key does not exist. So a key that is not there is `Error::KeyMissing`, and `.enc` files without a `vault.json` are `Error::Foreign`. Only `forget_encrypted` gives them up, after a question.
- It can wait for the user, so it never runs on the thread of the window.

## Changing the protection

Setting, changing and removing the password, and adding the key store, all go through `LocalStore::change`:

1. A new second key goes into the key store and is read back.
2. A new header is written. It also holds the old key, encrypted with the new one.
3. Every file is encrypted again with the new key. No file is readable in between.
4. The old second key is deleted from the key store.
5. The header is written without the old key.

`LocalStore::finish` does steps 3 to 5. After an interruption, the next opening calls it again. Because every key is new, an old `vault.json` and an old password open nothing, not even with a copy of the old second key.

A password from an older version (`Header::is_old`) stays, and `unlock` adds the key store. If that does not work, the files still open, and the next unlock tries it again.

Another window can change the protection at any time, so `save`, `load` and `remove` compare the key with `vault.json` first.

## In the window

- `PasswordWindow` works on a thread. The start always goes through it: the page "Opening" shows itself only if the key store needs longer than a moment.
- Until there is an answer, `App::is_waiting_for_password` stops everything else.
- Without the secrets, collections work. `Scopes::is_locked` turns a missing secret into `Problem::Locked`.
- `App::guard_drafts` asks before drafts are lost, since they cannot be saved while locked.
- The window must say that another computer, or a new installation of the system, cannot open the secrets, not even with the password. An export with its own password is the way to move them.
