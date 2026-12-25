# Rules that must not break

Read these before any change.

1. The value of a secret is never in a file of a collection. `State::store` splits variables into what goes to the file and what stays local, and `State::store_request` does it for a request.
2. With a password, only `preferences.json`, `vault.json` and the trash are readable on the disk. Use `LocalStore::save`, not `save_plain`, for everything else.
3. While the store is locked, nothing local is loaded or saved. Check `is_locked` and use `needs_password`, or an empty state could replace the real one.
4. Nothing is pulled, committed or pushed without a click. Checking and fetching are fine.
5. Git gets an allowlist. A new kind of file is not shared until `is_shared` allows it, and then `scan` must check it.
6. A pull with a conflict leaves every file as it was.
7. A file that changed on the disk is never replaced without a question.
8. The UI thread never waits for the network, for Git or for the password.

## Style

- Lints: clippy `pedantic` with warnings as errors, and no `unsafe`.
- Names of tests are sentences: `a_conflict_changes_nothing`.
- Every module starts with a short `//!` line. Other comments only explain what the code cannot say.
- Texts in the app are short, plain English.
- Commit subjects are short and imperative: "Keep all collections in one folder".
