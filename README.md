# askpad

A small desktop API client. No account, no cloud, and your requests are plain JSON files that you own.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/dark.png">
  <img src="docs/light.png" alt="A list of collections, a GET request with parameters, and its JSON response">
</picture>

## Features

- HTTP, GraphQL and WebSocket requests
- All collections in a folder that you choose, as files that work well with Git
- Pull and push that folder with a click, with a check for secrets before every push
- An optional password that encrypts your secrets
- Dark and light theme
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

## Secrets and the password

Secrets, cookies, the history and open tabs are only on your computer, outside of the collections folder. To encrypt them, set a password under "⚙", "Password for secrets…". askpad then asks for it at the start. You can also continue without it: your collections work, but their secrets stay locked.

Nobody can recover a forgotten password. You can then delete the encrypted data and enter your secrets again. The [security page](SECURITY.md) says what the password does not protect.

## Share collections with Git

askpad shows every collection in one folder, which you choose under "⚙", "Collections folder…". It can pull and push that folder with the Git that is installed on your computer (2.28 or newer), so your logins and SSH keys work as usual.

1. Click "Start Git…" below the list of collections, and paste the address of an empty repository. If the folder is a repository already, askpad finds it.
2. "Push" shows the changed files and everything that looks like a secret. Nothing is sent before you confirm.
3. "Pull" gets the changes of others.

askpad looks for new changes at the start and when you come back to the window, but it never pulls or pushes by itself. The values of secrets are never part of the files. Values of other variables are, so mark a variable as secret if others must not see it.

If the same file changed on both sides, both buttons are off and your files stay as they are. Solve the conflict with a Git tool, then come back.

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
