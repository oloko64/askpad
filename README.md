# askpad

A small desktop API client. No account, no cloud, and your requests are plain JSON files that you own.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/dark.png">
  <img src="docs/light.png" alt="A list of collections, a GET request with parameters, and its JSON response">
</picture>

## Features

- HTTP, GraphQL and WebSocket requests
- Several collections open at once, each in its own folder that works well with Git
- `{{variables}}` in the address, parameters, headers, auth and body
- Values from a response can go into a variable, for example a token after a login
- Copy a request as curl, JavaScript, Python, Rust or Go
- Import from Postman, Insomnia, Bruno and curl, and export for Postman
- Cookies and a history per collection
- Large responses stay smooth

## Install

Download the file for your system and its `.sha256` file from the [releases page](https://github.com/oloko64/askpad/releases).

### Linux

```bash
sha256sum --check askpad-*.tar.gz.sha256
```

```bash
tar --extract --gzip --file askpad-*.tar.gz
```

```bash
./askpad-*-linux-x86_64/askpad
```

It needs a 64-bit x86 system with glibc 2.35 or newer, such as Ubuntu 22.04. The archive also has an icon and a `.desktop` file for your application menu.

### Windows and macOS

These files are not signed, so the system shows a warning at the first start. On macOS, allow the app in the system settings under "Privacy & Security". It needs a Mac with an Apple chip.

### From source

This needs Rust 1.95 or newer, a C compiler and CMake.

```bash
cargo install --locked --git https://github.com/oloko64/askpad askpad
```

## Variables

Write `{{name}}` anywhere in a request. If a name is defined more than once, the first of these wins:

1. the request
2. the selected environment
3. the collection

Mark a variable as secret with the lock. Its value then stays on your computer, and the files of the collection only have its name. `{{$uuid}}`, `{{$timestamp}}` and `{{$isoTimestamp}}` give a new value each time.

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

## Shortcuts

| Keys | Action |
|---|---|
| Ctrl+Enter | Send |
| Ctrl+S | Save |
| Ctrl+N, Ctrl+W | New tab, close tab |
| Ctrl+Tab | Next tab |
| Ctrl+K | Open a request by name |
| Ctrl+F | Find in the response |
| Ctrl++, Ctrl+- | Larger, smaller |

On macOS, use Cmd instead of Ctrl, except for Ctrl+Tab.

## More

[How to contribute](CONTRIBUTING.md) · [Security](SECURITY.md) · [Plan for version 1](PLAN.md) · [MIT license](LICENSE)
