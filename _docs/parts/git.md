# Git

| Task | Start here |
|---|---|
| What Git may push | [sync/files.rs](../../crates/askpad-core/src/sync/files.rs) (`is_shared`, `RULES`) |
| What counts as a secret before a push | [sync/leaks.rs](../../crates/askpad-core/src/sync/leaks.rs) (`PATTERNS`, `is_secret_name`, `is_literal`) |
| Pull, push, conflicts, status | [sync/repository.rs](../../crates/askpad-core/src/sync/repository.rs) |
| How Git is started, timeouts, error texts | [sync/git.rs](../../crates/askpad-core/src/sync/git.rs) |
| The bar with Pull and Push, and its windows | [sync_panel.rs](../../crates/askpad/src/sync_panel.rs), [sync_window.rs](../../crates/askpad/src/sync_window.rs), [app/syncing.rs](../../crates/askpad/src/app/syncing.rs) |

**Jobs.** `SyncPanel` runs one `Job` at a time on a thread, and every job ends with a new status. `App::poll_sync` takes the result. Only `Job::Check` starts by itself.

**Pushing.** `review` shows files and findings → the user confirms → `push` adds missing ignore rules, commits only allowed files, checks all outgoing commits again, and sends exactly the commit that was checked.

**Pulling.** `pull` fetches, then moves forward or merges. If files conflict, or a merge breaks the JSON of a file, it is undone and `Error::Conflict` names the files. Changes that are not committed also count: they are in `Repository::overlap`.

**Conflicts.** The bar turns off both buttons until the conflict is solved with a Git tool. `SyncPanel` remembers the two commits, and the conflict is over when one of them changes.

**Fetching.** At the start and when the window gets the focus, at most every five minutes (`FETCH_INTERVAL`). These checks are quiet: they never open a window that asks for a login.

**Findings.** `Scan` reads each kind of file with its own function (`collection`, `folder`, `environment`, `request`), and `Place` says where the user can correct the value. A readable export of secrets (`SecretsFile`) is found first, whatever its name is, because it would otherwise pass for a request without content.

## Add a kind of secret

1. Add the pattern to `PATTERNS` in `sync/leaks.rs`. The first match wins, so put the more specific one first.
2. Add one real and one harmless example to `known_keys_are_found_and_similar_text_is_not`.
