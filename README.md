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

## Import and export

Use the "+" menu of the sidebar, or drop a file onto the window.

| From | What |
|---|---|
| askpad | Exported collections, folders and requests |
| Postman | Collections v2.0 and v2.1, environments |
| Insomnia | Exports in v5 (YAML) and v4 (JSON) |
| Bruno | A folder with `opencollection.yml` |
| curl | Paste a command into the URL field |

After an import, askpad lists what it could not take over, such as scripts. A request that sends a file from your computer asks before the first time.

Collections, folders and requests can be exported for askpad or for Postman (v2.1), which most other API clients can read too. The values of secrets are left out unless you ask for them.

## Build from source

Needs Rust 1.95 or newer.

```bash
cargo run --release
```

## License

[MIT](LICENSE)
