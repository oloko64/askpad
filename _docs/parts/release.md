# CI, releases and pictures

## CI

[ci.yml](../../.github/workflows/ci.yml) runs for pull requests and for `main`: formatting, clippy, licenses ([deny.toml](../../deny.toml)) and tests. While the repository is private, pull requests are tested on Linux only.

Every push to `main` publishes a release. Work on a branch.

- [claim-tag.sh](../../.github/scripts/claim-tag.sh) picks the version: the one in `Cargo.toml` if it is newer than the last tag, otherwise the last tag with the next patch number. The app reads the tag of the newest release, so it must stay `v1.2.3`, or "Check for updates" shows an error in every installed version.
- [package.sh](../../.github/scripts/package.sh) packs the files for each system and writes a `.sha256` file for everything in `dist/`. For Linux that is a `.tar.gz` and an AppImage.
- [appimage-tools.sh](../../.github/scripts/appimage-tools.sh) downloads `appimagetool` and the runtime of the AppImage. Their versions and checksums are fixed there. The runtime becomes a part of the released file, so never use a `continuous` version.
- The AppImage has no libraries and no wrapper script: `AppRun` is a link to the program. Libraries for the graphics must fit the driver of the user, and a changed library path would also reach Git and the browser.
- While the repository is private, Windows and macOS are built only for versions that end in `.0`.
- To raise the version, change it twice in [Cargo.toml](../../Cargo.toml), for the workspace and for `askpad-core`, and let Cargo update `Cargo.lock`.

### Try the packaging

Pull requests do not run the packaging, so a mistake in it only shows in a release. After a change, try it on Linux, with the version from `Cargo.toml`:

```bash
cargo build --release --locked --package askpad
```

```bash
.github/scripts/appimage-tools.sh target/appimage-tools
```

```bash
APPIMAGE_TOOLS=target/appimage-tools .github/scripts/package.sh v0.6.0 linux
```

## Icon

`assets/icon.svg` is the source. After a change, write the other two again:

- `assets/icon.png` for the app and the packages: `rsvg-convert -w 256 -h 256 assets/icon.svg -o assets/icon.png`
- `assets/icon.ico` for Windows, with 16, 24, 32, 48, 64 and 256 pixels. [build.rs](../../crates/askpad/build.rs) puts it into the program, together with the version.

## Screenshots

The README uses the pictures in `docs/`, each one for dark and light.
