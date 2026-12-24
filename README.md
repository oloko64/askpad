# askpad

A minimal desktop API client, written in Rust. Collections are plain JSON files that you own.

**Early development.** Every change on `main` publishes a release, and most features are still missing. [PLAN.md](PLAN.md) lists what is coming.

## Install on Linux

Download the archive and its `.sha256` file from the [releases page](https://github.com/oloko64/askpad/releases), then:

```bash
sha256sum --check askpad-*.tar.gz.sha256
tar --extract --gzip --file askpad-*.tar.gz
./askpad-*-linux-x86_64/askpad
```

The binary needs a 64-bit x86 system with glibc 2.35 or newer, such as Ubuntu 22.04.

## Build from source

Needs Rust 1.95 or newer.

```bash
cargo run --release
```

## License

[MIT](LICENSE)
