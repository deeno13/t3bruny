# Security

## Reporting a vulnerability

Report it privately through GitHub: on the repository's **Security** tab, choose [**Report a vulnerability**](https://github.com/deeno13/t3bruny/security/advisories/new). Don't open a public issue. Leave out real `abx_` keys and Port Link `_token` URLs.

`t3bruny` is an unofficial project. Report problems in Bruny or T3 Code themselves to those projects.

## Supported versions

Security fixes go into the latest release only, currently the 0.1.x line.

## Trust model

`t3bruny` runs on your computer and acts with your Bruny account. The reasoning is in the [ADRs](docs/adr/).

### Bruny API key

- Read from `BRUNY_API_KEY`, or from the config `bruny login` saves (`~/Library/Application Support/bruny/config.json`).
- A key you enter in the app is handed to `bruny login` on standard input. `t3bruny` doesn't save its own copy.
- Sent to the Bruny API: `https://app.bruny.dev`, or the URL set by `BRUNY_URL` or that config.
- Never written into a Machine. The key gives access to your whole account, and agents in a Machine may run without approvals.

### Listeners

Everything `t3bruny` listens on is bound to `127.0.0.1`.

- **Sleep-Aware Proxy**, one per T3-Managed Machine. T3 Code pairs with a one-time code, then uses tokens the proxy issues. The exceptions are the environment descriptor (which includes the Machine's name), requests whose URL carries its own token, and the routes another T3 server uses to link to the Machine, which the Machine's T3 server authorizes. A non-loopback `Host` header is rejected.
- **MCP server**, port 42699 by default, started with the app. It answers only requests that carry its token, which `t3bruny` keeps in its own state file, replaces when you change the port, and writes to the config of each agent you register in Settings. Those files are readable only by you, so other users on this computer can't use the server, but a program running as you can read the token. If you sync an agent's config as dotfiles, the token goes with it. The server also rejects requests with an `Origin` header or a non-loopback `Host` header, which keeps web pages out. Through it, a caller can list and measure Machines; wake, pause, create, snapshot, and fork them (which can cost money); list, create, rename, and delete token-protected Port Links, including their `_token` URLs; and, with the Worker Pool on, take and release Leases. Releasing a Burst Fork that this computer created deletes it.
- **SSH tunnels** to a Machine use `t3bruny`'s own key and `known_hosts`, check host keys strictly, and ignore `~/.ssh/config`.

### Destructive and public actions

The app asks for confirmation before deleting a Machine, unlocking a Delete Lock, making a Port Link public, Time-Travel Restore, Force Unlock, and **Pause All**. None of these is available over MCP.

### Uploads

- Folder Sync pushes from a staged copy that leaves out `.git`, `node_modules`, `.env`, `.env.*`, `.envrc`, `*.key`, `*.pem`, `credentials.yml.enc`, `bruny/config.json`, and `.DS_Store`. If any staged file contains `abx_`, the whole transfer is blocked.
- Adding a project clones it from `origin` inside the Machine, without copying your SSH keys or GitHub token. `.env` files are sent only if you choose to include them, with `BRUNY_API_KEY` and `abx_` lines removed.
- The `abx_` check is a plain text match. It can't see inside archives or encoded data, and it covers only these two flows: not files you attach in T3 Code, not what the repository already contains, and not your own `bruny push`.

### Data on disk

The SSH private key, proxy tokens, and queued messages are under `~/Library/Application Support/dev.t3bruny.app`. Cached T3 chats are under `~/Library/Caches/dev.t3bruny.app`. None of it is encrypted; it relies on file permissions that limit it to your user.

### Installers and releases

- The app can run Bruny's install script (`https://bruny.dev/install`) on your computer, and **Enable T3 Code** runs T3's (`https://t3.codes/install.sh`) inside the Machine.
- Releases are ad-hoc signed and not notarized. `SHA256SUMS` detects a corrupted download, not a replaced release.
