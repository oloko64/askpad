<div align="center">

<img src="assets/icon.svg" width="112" alt="">

# askpad

**A small desktop API client. No account, no cloud, and your requests are plain JSON files that you own.**

[Install](#install) · [Features](#features) · [Share with Git](#share-collections-with-git) · [Security](SECURITY.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/dark.png">
  <img src="docs/light.png" width="900" alt="A list of collections, a GET request with parameters, and its JSON response">
</picture>

</div>

## Why askpad

- **Your files.** One folder per collection and one readable JSON file per request. Copy them, compare them, or keep them in Git.
- **Your secrets stay with you.** Their values are never written to those files, and they are always encrypted on your computer.
- **Nothing happens behind your back.** No telemetry, and it looks for updates only when you click. It sends, pulls and pushes only when you ask for it. By itself, it only asks your Git remote for news, if you set one up.
- **Native and small.** It is written in Rust, without a browser inside.

## Features

| | |
|---|---|
| **Requests** | HTTP, GraphQL and WebSocket. Large responses stay smooth, images are shown, and server-sent events appear while they arrive |
| **Folding** | Fold objects and lists of JSON and YAML with the arrows next to the line numbers, or all at once, in responses and while you write the body of a request. Copying, saving and sending always use the whole text |
| **Sent request** | See the address, headers and body that were really sent, also when a request fails, and what each redirect changed. Secrets stay hidden until you click |
| **Safe redirects** | Another server does not get your tokens, keys and passwords, unless you allow it in the options of the request |
| **Variables** | `{{name}}` in the address, parameters, headers, auth and body, with environments |
| **Folders** | Headers and auth for all requests of a folder or a collection |
| **OAuth 2** | Client credentials, and a login in your browser (authorization code with PKCE). Tokens are renewed when you send |
| **Certificates** | Client certificates (mutual TLS) per host, from PEM, PFX and P12 files |
| **Proxy** | The one of your system, none, or an own HTTP or SOCKS5 proxy, only for askpad |
| **Flow** | Filter a JSON response with a JSONPath. Right-click a value to put it into a variable, for example a token after a login |
| **Code** | Copy a request as curl, JavaScript, Python, Rust or Go, with the names of its variables or their values |
| **Import and export** | OpenAPI, Swagger, Postman, Insomnia, Bruno and curl in, Postman out. The secrets of a collection can be moved on their own |
| **Sharing** | Pull and push all collections with a click, with a check for secrets before every push |
| **Privacy** | Secrets, cookies, the history and open tabs are encrypted from the first start. A password on top is optional |
| **Comfort** | Dark and light theme, line numbers and a search in every text body, tabs that survive a restart, cookies per collection, and a history for each collection, each request, and requests outside of a collection |

## Install

Download the file for your system and its `.sha256` file from the [releases page](https://github.com/oloko64/askpad/releases). Later, "⚙", "About…", "Check for updates" says whether there is a newer version. askpad does not install it by itself.

### Linux

There are two files with the same program. Both need a 64-bit x86 system with glibc 2.35 or newer, such as Ubuntu 22.04.

**AppImage:** one file that you start directly. A download is not executable, so allow it first:

```bash
sha256sum --check askpad-*.AppImage.sha256
```

```bash
chmod +x askpad-*.AppImage
```

```bash
./askpad-*.AppImage
```

If it does not start because your system has no FUSE, add `--appimage-extract-and-run` to the last command.

**Archive:** it also has an icon and a `.desktop` file for your application menu.

```bash
sha256sum --check askpad-*.tar.gz.sha256
```

```bash
tar --extract --gzip --file askpad-*.tar.gz
```

```bash
./askpad-*-linux-x86_64/askpad
```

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

Folders have no variables, but they have headers and auth of their own: right-click a folder and choose "Settings…". For its requests, they win over the ones of the collection, and the innermost folder wins. The "Auth" of a request shows where it comes from.

If a variable is not defined or has no value, askpad says so and does not send the request. Otherwise, an empty `{{id}}` would turn `DELETE /users/{{id}}` into `DELETE /users/`. It does the same if a JSON body has a mistake, and names the line. "Send anyway" sends the request as it is.

The value of a secret variable stays on your computer, and the files of the collection only have its name. New variables are secret. A token or password that you type into the auth or a header becomes a secret variable when you save. Click the lock to share the value of one, or to make it secret again.

These variables always exist and give a new value each time. Type `{{` and a part of the name, such as `email`, to find one:

| Kind | Names |
|---|---|
| Time | `$timestamp`, `$timestampMs`, `$isoTimestamp`, `$date` (all in UTC) |
| Values | `$uuid`, `$randomInt` (0 to 1000), `$randomBoolean`, `$randomString`, `$randomPassword` |
| People | `$randomFirstName`, `$randomLastName`, `$randomFullName`, `$randomUserName`, `$randomEmail`, `$randomPhoneNumber` |
| Places | `$randomCity`, `$randomCountry`, `$randomUrl`, `$randomIP` |
| Words | `$randomWord`, `$randomLoremSentence`, `$randomColor` |

Email addresses, phone numbers, URLs and IP addresses are reserved for examples, so they never reach anybody. Your own variable with the same name wins. To keep them out of the list, turn off "Suggest built-in variables" under "⚙". They still work then.

## Secrets and the password

Secrets, client certificates, access tokens, the login of a proxy, cookies, the history, deleted items and open tabs are only on your computer, outside of the collections folder. They are always encrypted, and there is nothing to set up: askpad keeps the key in the key store of your system.

For more protection, set a password under "⚙", "Protection of secrets…". Your secrets then need both the key store and the password, and askpad asks for it at the start. You can also continue without it: your collections work, but their secrets stay locked. You can remove the password at any time, and your secrets stay encrypted.

Some Linux systems have no key store. There, askpad needs a password.

**Your secrets open only on this computer.** Another computer cannot open them, and neither can this one after its system was installed again, not even with the password. To move them, export your collections with their secrets, or [only the secrets](#only-the-secrets). Nobody can recover a forgotten password or a lost key. You can then delete the encrypted data and enter your secrets again. The [security page](SECURITY.md) has the details.

Deleted requests, folders and environments can be restored under "⚙", "Deleted items…", but without the values of their secrets.

## OAuth 2

Choose "OAuth 2" under "Auth" of a request, a folder or a collection, and enter what your provider gave you. Variables work in all fields.

- **Client credentials** is for programs. askpad gets a token when you send the first request.
- **Login in the browser** is for people. Click "Get token" and log in. The provider must know the redirect address, `http://127.0.0.1:9876/callback` if you do not change it.

"Auth" of a request shows whether there is a token and how long it is valid. If it has expired, the next request renews it. askpad never renews it in the background. Each environment has its own tokens, and you can delete them with "Forget token".

Before askpad sends your login to a server for the first time, it asks you. It also asks when somebody who shares the collection changes the address.

## Client certificates

Some servers only accept clients that show a certificate (mutual TLS). Add yours in the settings of the collection, under "Certificates":

1. Enter the host, such as `api.example.com`, `api.example.com:8443` or `*.example.com`. Variables work too, but a fixed host is safer in a collection that you share, because others can change a variable.
2. Choose the certificate: PEM or DER with its key, or one PFX or P12 file. Enter the passphrase if the file has one. Old certificates (X.509 version 1) work too.
3. If two environments use the same host, limit each certificate to its environment.

askpad keeps its own encrypted copy, so you can delete the files after saving. Certificates are never part of the collection or an export: everybody adds their own. After a renewal, click "Replace…".

If the server uses a private authority, install that authority in your system, or turn off "Check certificates" for the request.

## Proxy

askpad uses the proxy of your system. On Linux, that means variables such as `HTTPS_PROXY`, not the settings of GNOME or KDE. To change it, open "⚙", "Proxy…":

- **No proxy** connects to every server directly.
- **Own proxy** takes an address such as `http://proxy.example.com:8080` or `socks5h://127.0.0.1:1080`, and a user name and a password if the proxy needs them. With `socks5h`, the proxy also looks up the names of the servers.

"Reached directly" lists the hosts that do not use your own proxy. At first, this is your own computer. Remove `localhost` and the addresses next to it if a debugging proxy, such as mitmproxy, must see your local servers.

The setting counts for all collections on this computer and is never shared. Pull and push use the proxy settings of Git.

## Share collections with Git

askpad shows every collection in one folder, which you choose under "⚙", "Collections folder…". It can pull and push that folder with the Git that is installed on your computer (2.28 or newer), so your logins and SSH keys work as usual.

1. Click "Start Git…" below the list of collections, and paste the address of an empty repository. If the folder is a repository already, askpad finds it.
2. "Push" shows the changed files and everything that looks like a secret. Nothing is sent before you confirm.
3. "Pull" gets the changes of others.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/push-dark.png">
  <img src="docs/push-light.png" width="520" alt="The window before a push warns about a token in a request">
</picture>

askpad looks for new changes at the start and when you come back to the window, but it never pulls or pushes by itself. The values of secrets are never part of the files. Values of other variables are, so mark a variable as secret if others must not see it.

If the same file changed on both sides, both buttons are off and your files stay as they are. Solve the conflict with a Git tool, then come back.

## Import and export

Use the "+" menu of the sidebar, or drop a file onto the window.

| From | What |
|---|---|
| askpad | Exported collections, folders and requests |
| OpenAPI | Version 3 (JSON or YAML) |
| Swagger | Version 2.0 (JSON or YAML) |
| Postman | Collections v2.0 and v2.1, environments |
| Insomnia | Exports in v5 (YAML) and v4 (JSON) |
| Bruno | A folder with `opencollection.yml` |
| curl | Paste a command into the URL field |

After an import, askpad lists what it could not take over, such as scripts. The settings of OAuth 2 are taken over, but you get your own token. A request that sends a file from your computer asks before the first time.

From an OpenAPI or Swagger file, askpad makes a folder for each tag and a request for each operation, with the examples of the file or made-up values. Optional parameters and form fields are there, but off. The first server becomes `{{baseUrl}}`, and each other server becomes an environment. An id in the address without an example, such as `{{id}}`, stays empty, so you fill it in before you send. askpad does not load other files or addresses that the file refers to.

Collections, folders and requests can be exported for askpad or for Postman (v2.1), which most other API clients can read too. The values of secrets are left out. For askpad, you can include them: the file is then encrypted with a password that you choose, and askpad asks for it during the import. This is also the way to move your secrets to another computer.

### Only the secrets

If the other side has the collection already, for example from Git, use "Export secrets…" and "Import secrets…" in the menu of the collection. Each value goes to the secret variable with the same name in the same place: the collection, an environment or a request. Before anything changes, askpad shows how many values are new or replace another one. Values without a secret variable are left out and listed by name.

The file is encrypted with a password. For a password manager or a script, you can choose "Not encrypted". askpad then warns you and asks again, each time. **Everybody who can read such a file can read your secrets, and you are responsible for it:** askpad does not protect it, track it or delete it. It cannot be saved with your collections.

## Shortcuts

| Keys | Action |
|---|---|
| Ctrl+Enter | Send |
| Ctrl+S | Save |
| Ctrl+Shift+S | Save all open requests that were saved before |
| Ctrl+N, Ctrl+W | New tab, close tab |
| Ctrl+Shift+W | Close all other tabs |
| Ctrl+Tab | Next tab |
| Ctrl+K | Open a request by name, like the magnifying glass next to ⚙ |
| Ctrl+F | Find in the body of the request while the cursor is in it, otherwise in the response |
| Ctrl++, Ctrl+- | Larger, smaller |

On macOS, use Cmd instead of Ctrl, except for Ctrl+Tab.

## More

[How to contribute](CONTRIBUTING.md) · [Security](SECURITY.md) · [Plan for version 1](PLAN.md) · [MIT license](LICENSE)
