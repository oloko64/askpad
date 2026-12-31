# Security

Please report a vulnerability in private, through "Report a vulnerability" in the Security tab of the repository. Do not open an issue for it. Only the latest release gets fixes.

## What askpad does with your data

- It has no accounts and no telemetry. It only connects to the addresses in your requests, to the token server of a request that uses OAuth 2, to GitHub when you click "Check for updates", to a proxy if your system or you set one, and, if you connect your collections folder to a Git remote, to that remote.
- "Check for updates" asks GitHub for the newest release. askpad never does this by itself, and it does not download or install anything. GitHub sees your IP address, but no data of yours and not your version.
- Values that are marked as secret, client certificates with their keys, access tokens, the login of a proxy, cookies, the history, deleted items and your open tabs are stored in your user data folder, outside of the collection. They are always encrypted (XChaCha20-Poly1305). See "How secrets are encrypted" below.
- The decrypted data is only in memory while askpad runs.
- Not encrypted are the files of your collections, exports with secrets for which you chose that, and backups from the time when askpad did not encrypt everything yet. Memory that your system writes to the disk, such as swap or hibernation, can also hold secrets.
- Files of a collection hold the names of secrets, never their values. A token or password that you type into the auth, a header, a parameter or a form field becomes a secret variable when you save. This includes the settings of folders and collections. askpad cannot recognize every secret in an address or a body, so use a variable there.
- Secrets are hidden on the screen until you click "Show". This includes cookies, headers of responses and values taken from responses. The body of a response is shown as it is.
- The tab "Request" shows what was sent. "Show secrets" reveals all secrets in it at once, and the next send hides them again. In a body, askpad hides secret variables and values that look like secrets, but it cannot recognize every secret that you typed there. The sent values are only in memory, never in the history.
- After a redirect to another server, askpad does not send your secrets again: the `Authorization` header, a typed `Cookie` header, a login from the address, and every header with a secret variable, an API key or a value that looks like a secret. If the body has a secret and would be sent there, askpad stops with an error. It does not look into files, and it cannot recognize every secret that you typed into a body.
- "Send secrets to other servers" in the options of a request turns this off for that request. It is off by default, and askpad shows a warning next to it. It is saved in the file of the request, so others who share the collection get it too.
- Copied code follows redirects by the rules of its own tool. Many tools, such as curl, send your own headers to the other server.
- An export never has the values of secrets, unless you ask for them each time. The file is then encrypted with a password that you choose (Argon2id and XChaCha20-Poly1305).
- The one exception is "Not encrypted", which needs a second click after a warning each time. Everyone who can read that file can read every secret in it. You are responsible for it: askpad does not encrypt it, track it or delete it. askpad refuses to save it with your collections, and the check before a push finds a copy of it there.
- After you delete a collection, its secrets, cookies, access tokens, client certificates and history are deleted from your computer as soon as "Undo" is gone, or when you quit. They stay if you have a copy of the collection with the same ID. The deleted files stay encrypted under "Deleted items…" until you delete them there. Open requests with changes stay as drafts, with their values.
- Git runs only for your collections folder. In the background, askpad looks for changes and asks the remote for news, at most every five minutes. It pulls and pushes only when you click.
- A push contains only the files of collections and `.gitignore`. Before it, askpad looks for values that look like secrets in the changed files and in all commits that are not pushed yet. This finds many mistakes, but not every secret, so read the list before you push.
- A request can get its auth from the folder or collection around it. askpad shows from which one, says so when a move changes it, and sends nothing if a folder on the way cannot be read.
- With OAuth 2, askpad contacts the token server only when you send a request or click "Get token". Tokens are encrypted, hidden, and never part of a collection, an export or the history. Copied code only has the token if you turn on "Fill in variables".
- askpad asks before your login goes to a new token server, because others who share the collection can change the address. It warns if the connection is not encrypted. It never follows a redirect with your login.
- A login in the browser always uses PKCE. askpad waits for its end only on your own computer, for at most five minutes.
- Imported requests that send a file from your computer ask before the first time.
- Certificates of servers are checked, unless a request turns that off in its options.
- A client certificate is sent only over an encrypted connection, only to the hosts that you enter, and only if the server asks for it. After a redirect, askpad chooses again for the new host. The key never leaves your computer: the server gets the certificate and a signature. askpad cannot show, copy or export the key, and it does not save the passphrase of the file.
- A proxy sees the address and the content of requests without encryption, and the host of all others. askpad never turns off the check of certificates because of a proxy.
- The login of your own proxy is encrypted on your computer and never part of a collection, an export, copied code or an error. On its way to the proxy, it is only encrypted if the address of the proxy starts with `https`. The window says so.
- If your own proxy cannot be used, for example because its login is locked, askpad stops with an error. It does not connect without the proxy instead, except to the hosts that you listed as reached directly.
- askpad does not delete the file that you add a certificate from. Delete it yourself, or keep it in a safe place.

## How secrets are encrypted

- askpad creates a random key and keeps it in the key store of your system: the keychain of macOS, the Credential Manager of Windows, or the Secret Service of Linux, such as GNOME Keyring or KWallet.
- You can add a password. The files then need **both** the key and the password (Argon2id), so a weak password never makes them less safe. askpad refuses passwords that are easy to guess, and it never saves the password.
- Without a key store, askpad asks for a password and does not save any secret before it has one. If the key store is locked, askpad shows an error and lets you try again.
- When you set, change or remove the password, every file gets a new key and stays encrypted all the time. The old password then opens nothing any more.

**What this protects.** Somebody who gets only your files, for example from a backup, a stolen disk or another account on the computer, cannot read your secrets.

**What this does not protect.** A program that runs as your user can usually ask the key store for the key. With a password, it cannot open the files without that password. No setting protects you from a program that watches your keyboard or reads the memory of askpad.

**What can be lost.** Another computer cannot open your secrets, and neither can yours after the system was installed again, not even with the password. The same is true if you delete the key from the key store or forget the password. Nobody can recover them. To move your secrets, export your collections with them.

The programs for macOS are not signed. After an update, macOS can therefore ask again whether askpad may use the keychain.
