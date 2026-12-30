# Rules that must not break

Read these before any change.

## The core pillar

**Secrets are encrypted or hidden by default, and leaking one is hard.**

A secret is every value that gives access: secret variables, tokens and passwords in the auth settings, private keys and their passphrases, cookies, and values taken from responses. If it is not clear whether something is a secret, treat it as one.

1. **On the disk:** a secret is encrypted. New kinds of secrets go through `LocalStore::save`, never into a file of a collection and never into `preferences.json`.
2. **On the screen:** a secret is hidden until the user clicks to show it. This includes previews, hover texts, lists and error messages.
3. **On the way out:** exports, copied code, Git and the history leave secrets out. Adding them takes an extra click each time, next to a warning. The choice is never remembered. A file with secrets is encrypted. The one exception is the readable export for askpad, which needs a second question and belongs to the user from then on.
4. **New things start safe:** a new variable is secret, and a new option that could show or share a secret is off.
5. **In the code:** a type with a secret does not print it with `Debug`, and a new secret gets a test that looks for its value in the files, exports and copied code.

### Where askpad does not follow it yet

Remove a line when it is fixed, and do not add new ones.

- A secret that is typed into the address, the body or a message, instead of a variable, is saved in the file of the collection. Only the check before a push finds it.
- The body of a response is shown as it is, also when it has a token.

## The rules

1. The value of a secret is never in a file of a collection. `State::store` splits variables into what goes to the file and what stays local, and `State::store_request` does it for a request. `hide_in_request` and `hide_in_collection` first turn typed secrets into variables, so everything that writes a request must call them.
2. Only `preferences.json` and `vault.json` are readable in the user data folder, also while the protection changes. Use `LocalStore::save`, not `save_plain`, for everything else.
3. While the store is locked, nothing local is loaded or saved. Check `is_locked` and use `needs_password`, or an empty state could replace the real one.
4. Nothing is pulled, committed or pushed without a click. Checking and fetching are fine.
5. Git gets an allowlist. A new kind of file is not shared until `is_shared` allows it, and then `scan` must check it.
6. A pull with a conflict leaves every file as it was.
7. A file that changed on the disk is never replaced without a question.
8. The UI thread never waits for the network, for Git, for the password or for the key store.
9. A new key is never created while encrypted data exists, because that would lose the secrets. If the key store does not answer, show an error and let the user try again.
10. The password comes on top of the key store and never replaces it. Without a key store, the password is required. Neither a readable key nor unencrypted files are a way out.

## Style

- Lints: clippy `pedantic` with warnings as errors, and no `unsafe`.
- Names of tests are sentences: `a_conflict_changes_nothing`.
- Every module starts with a short `//!` line. Other comments only explain what the code cannot say.
- Texts in the app are short, plain English.
- Commit subjects are short and imperative: "Keep all collections in one folder".
