# askpad

A desktop API client in Rust and egui.

## Before a change

1. Open [_docs/index.md](_docs/index.md) and read only the parts that the task needs.
2. Always read [_docs/parts/rules.md](_docs/parts/rules.md).

## With every change of the code

Update `_docs` in the same commit:

- Correct the part in `_docs/parts/` that describes what you changed: files, functions, data on the disk, rules, test helpers.
- For a new area, add a part and link it in `_docs/index.md`. The index only has links and one line for each part.
- Name files and functions, not line numbers.
- If nothing in `_docs` describes what changed, leave it as it is.

Also update `README.md` when users notice the change, and `SECURITY.md` when it is about secrets, encryption or connections.

## Checks before a commit

The commands are in [_docs/parts/testing.md](_docs/parts/testing.md). Formatting, clippy and all tests must pass.

Work on a branch: every push to `main` publishes a release.
