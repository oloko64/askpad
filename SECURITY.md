# Security

Please report a vulnerability in private, through "Report a vulnerability" in the Security tab of the repository. Do not open an issue for it. Only the latest release gets fixes.

## What askpad does with your data

- It has no accounts, no telemetry and no update check. It only connects to the addresses in your requests and, if you connect your collections folder to a Git remote, to that remote.
- Values that are marked as secret, cookies and the history are stored in your user data folder, outside of the collection. Without a password they are **not encrypted**, so every program that runs as your user can read them.
- With a password for secrets, these files and your open tabs are encrypted (Argon2id and XChaCha20-Poly1305). The password is never saved, so nobody can recover it. The decrypted data is only in memory while askpad runs.
- The password does not protect everything: the files of your collections, deleted requests in the trash of askpad, older backups, and memory that your system writes to disk, such as swap or hibernation, stay readable.
- Files of a collection hold the names of secrets, never their values.
- Git runs only for your collections folder. In the background, askpad looks for changes and asks the remote for news, at most every five minutes. It pulls and pushes only when you click.
- A push contains only the files of collections and `.gitignore`. Before it, askpad looks for values that look like secrets in the changed files and in all commits that are not pushed yet. This finds many mistakes, but not every secret, so read the list before you push.
- Imported requests that send a file from your computer ask before the first time.
- Certificates are checked, unless a request turns that off in its options.
