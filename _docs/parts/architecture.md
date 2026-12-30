# Architecture

| Crate | Rule |
|---|---|
| [askpad-core](../../crates/askpad-core/src/lib.rs) | Everything without a window. No egui here. New logic goes here first, with a test in the same file |
| [askpad](../../crates/askpad/src/lib.rs) | The window, built with egui (immediate mode: every frame draws everything again) |

The app starts in [main.rs](../../crates/askpad/src/main.rs), which creates `App` in [app.rs](../../crates/askpad/src/app.rs). `App::ui` runs every frame and is the best place to start reading.

## A frame

`App::ui` receives results of background work, draws the sidebar, the request and the response, and then the open windows. Panels do not change collections themselves. They return an `Action` or `Outcome`, and `App` carries it out.

`App` is split over these files:

| File | What |
|---|---|
| [app.rs](../../crates/askpad/src/app.rs) | The fields, one frame, tabs, saving, and what an action does |
| [app/about.rs](../../crates/askpad/src/app/about.rs) | The window about askpad, and its check for updates |
| [app/folder.rs](../../crates/askpad/src/app/folder.rs) | The collections folder |
| [app/locking.rs](../../crates/askpad/src/app/locking.rs) | The start, opening the secrets, and working without them |
| [app/saving.rs](../../crates/askpad/src/app/saving.rs) | Saving all open requests at once |
| [app/secrets.rs](../../crates/askpad/src/app/secrets.rs) | The secrets of requests, while files are saved, moved and deleted |
| [app/secrets_file.rs](../../crates/askpad/src/app/secrets_file.rs) | Export and import of only the secrets |
| [app/deleted.rs](../../crates/askpad/src/app/deleted.rs) | Deleting, undoing it, and restoring from the trash |
| [app/proxy.rs](../../crates/askpad/src/app/proxy.rs) | The proxy setting |
| [app/syncing.rs](../../crates/askpad/src/app/syncing.rs) | Git |
| [app/transfer.rs](../../crates/askpad/src/app/transfer.rs) | Import and export |

## Background work

Requests run in `Engine` with its own threads. Git, the key store and everything with a password run on a thread that sends its result over a channel. Each one asks for a new frame when it is done.

`Engine::check_for_updates` asks GitHub for the newest release, in [updates.rs](../../crates/askpad-core/src/updates.rs). Only the click in "About…" may call it, because the README and `SECURITY.md` promise that. It has a client of its own, so nothing of a collection gets into the request. It uses the same [proxy](proxy.md), and it does not tell the installed version.
