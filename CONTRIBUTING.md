# Contributing

Bug reports and pull requests are welcome. For a new feature, please open an issue first: askpad stays small on purpose.

## Setup

You need Rust 1.95 or newer, a C compiler and CMake.

```bash
cargo run
```

```bash
cargo test --workspace
```

Pull requests must also pass these two:

```bash
cargo fmt --all --check
```

```bash
cargo clippy --workspace --all-targets -- -D warnings
```

## Where things are

| Path | What |
|---|---|
| `crates/askpad-core` | Everything without a window: files, variables, sending, import, export, code generation |
| `crates/askpad` | The window, built with [egui](https://github.com/emilk/egui) |
| `crates/askpad/tests` | Tests that click through the app without a screen |
| `PLAN.md` | The decisions behind version 1 |

Logic that can live in `askpad-core` belongs there, with a test next to it.

Every merge to `main` publishes a release. The last number of the version counts up by itself. For a larger step, change `version` in `Cargo.toml`.
