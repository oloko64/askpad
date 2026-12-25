# CI, releases and pictures

## CI

[ci.yml](../../.github/workflows/ci.yml) runs for pull requests and for `main`: formatting, clippy, licenses ([deny.toml](../../deny.toml)) and tests. While the repository is private, pull requests are tested on Linux only.

Every push to `main` publishes a release. Work on a branch.

- [claim-tag.sh](../../.github/scripts/claim-tag.sh) picks the version: the one in `Cargo.toml` if it is newer than the last tag, otherwise the last tag with the next patch number.
- [package.sh](../../.github/scripts/package.sh) packs the files for each system.
- While the repository is private, Windows and macOS are built only for versions that end in `.0`.
- To raise the version, change it twice in [Cargo.toml](../../Cargo.toml), for the workspace and for `askpad-core`, and let Cargo update `Cargo.lock`.

## Icon

`assets/icon.svg` is the source. After a change, write the other two again:

- `assets/icon.png` for the app and the packages: `rsvg-convert -w 256 -h 256 assets/icon.svg -o assets/icon.png`
- `assets/icon.ico` for Windows, with 16, 24, 32, 48, 64 and 256 pixels. [build.rs](../../crates/askpad/build.rs) puts it into the program, together with the version.

## Screenshots

The README uses the pictures in `docs/`, each one for dark and light.
