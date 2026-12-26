# askpad: index

> **Core pillar: secrets are encrypted or hidden by default, and leaking one is hard.**
> This applies to everything that stores, shows, copies, exports or shares a secret, and it wins over convenience. Every change must follow [the pillar in the rules](parts/rules.md#the-core-pillar).

Open only the part that you need.

| Part | Read it for |
|---|---|
| [Rules](parts/rules.md) | What must never break, and the style. Read it before any change |
| [Architecture](parts/architecture.md) | The two crates, how a frame works, background work |
| [Storage](parts/storage.md) | Files of collections, data on this computer, the collections folder, saving |
| [Encryption](parts/password.md) | The key store, the password, unlocking, working without the secrets |
| [Git](parts/git.md) | Pull, push, conflicts, ignore rules, the check for secrets |
| [Requests](parts/requests.md) | Fields, variables, sending, WebSocket, responses, cookies, history |
| [Certificates](parts/certificates.md) | Client certificates (mutual TLS): files, hosts, redirects |
| [Proxy](parts/proxy.md) | The proxy setting, its login, and its errors |
| [Transfer](parts/transfer.md) | Import, export, copy as code |
| [Interface](parts/interface.md) | Panels, windows, tabs, menus, shortcuts, theme |
| [Tests](parts/testing.md) | Commands, test helpers, common mistakes |
| [Release](parts/release.md) | CI, version, packages, icon, screenshots |

For users: [README](../README.md), [SECURITY](../SECURITY.md). Decisions behind version 1: [PLAN](../PLAN.md).
