# Security

Please report a vulnerability in private, through "Report a vulnerability" in the Security tab of the repository. Do not open an issue for it. Only the latest release gets fixes.

## What askpad does with your data

- It has no accounts, no telemetry and no update check. It only connects to the addresses in your requests.
- Values that are marked as secret, cookies and the history are stored in your user data folder, outside of the collection. They are **not encrypted**, so every program that runs as your user can read them.
- Files of a collection hold the names of secrets, never their values.
- Imported requests that send a file from your computer ask before the first time.
- Certificates are checked, unless a request turns that off in its options.
