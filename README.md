# t3bruny

An **unofficial** macOS menu bar app for [Bruny](https://bruny.dev) cloud sandboxes and [T3 Code](https://t3.codes), built with Tauri v2, Rust, and React.

> **Disclaimer:** Unofficial community project. Not affiliated with, sponsored by, or endorsed by T3 Code, Bruny, Maideasy Sdn. Bhd., Boat, or t3boat.

## Install

Until the first release is available, [build from source](#build-from-source). For a published release, follow these steps.

1. From the [Releases page](https://github.com/deeno13/t3bruny/releases), download the `.dmg` and `SHA256SUMS` into the same folder.
2. In that folder, check the download. It should print `OK` for the `.dmg`.

   ```sh
   shasum -a 256 -c SHA256SUMS --ignore-missing
   ```

3. Open the `.dmg` and drag `t3bruny` to Applications.
4. Open `t3bruny`. macOS blocks it because it isn't notarized. Go to **System Settings > Privacy & Security** and click **Open Anyway**. On macOS 15 and later, right-click > **Open** no longer gets past this.

`t3bruny` then runs from the menu bar, with no Dock icon.

Releases are ad-hoc signed, without an Apple Developer ID. The checksum catches a bad download but doesn't prove who built it. There is no auto-update; download new versions from the same page.

## Requirements

- macOS on Apple Silicon or Intel. No minimum macOS version has been set or tested.
- A [Bruny](https://bruny.dev) account and API key.
- The `bruny` CLI (developed against 0.6.8). If it's missing, the app offers to run Bruny's installer. Sign in with `bruny login`, or paste an API key in the app. `BRUNY_API_KEY` works only if it is in the app's own environment; an app opened from Finder doesn't see variables exported in `.zshrc`.
- T3 Code Desktop, to open Machines in T3 Code. The Machine controls work without it.
- Git, for adding a local project to a Machine.

## Build from source

You need the Xcode Command Line Tools, [Bun](https://bun.sh), Node.js 22.12 or newer, and stable Rust.

```sh
git clone https://github.com/deeno13/t3bruny.git
cd t3bruny
bun install
bun run tauri build --bundles app
```

The app is at `src-tauri/target/release/bundle/macos/t3bruny.app`. For development commands, see [CONTRIBUTING.md](CONTRIBUTING.md).

## What `t3bruny` Does

- **One Machine list in the menu bar:** T3-Managed Machines and Plain VMs in one popover, with **Enable T3 Code** to adopt an existing Plain VM.
- **Sleep-Aware Proxy:** A localhost proxy (`127.0.0.1`) serves cached T3 threads and shell assets while a Machine is Paused, so browsing cached conversations doesn't wake it. Sending a message, or opening a file or an uncached chat, does.
- **Private SSH transport:** T3 traffic goes over `ssh -L` through `bruny ssh --stdio --no-wake --path auto`, with an app-owned SSH key and `known_hosts` and no public T3 endpoint. The tunnel closes after 3 idle minutes (configurable) so it shouldn't hold off Bruny's Native Idle Pause.
- **Idle handling by plan:** Your Bruny `abx_` API key is never written into a Machine. On Work and Company plans you can set Native Idle Pause (`idle_pause_minutes`), and **Stay Awake** turns it off for a while. On Trial and unknown plans, `t3bruny` sends **Idle Nudge** notifications and never pauses a Machine on its own.
- **Bruny controls:** CPU, RAM, and disk sparklines over the last 15 minutes, Snapshot, Instant Fork, Time-Travel Restore, Port Links (`bruny host`), Activity Feed, Delete Lock, **Pause All**, estimated USD/MYR cost, and a Trial quota gauge.
- **Launchers:** Open in T3 Code, Bruny Desktop (in your browser), Attach Terminal (Ghostty, iTerm2, or Terminal.app), and VS Code or Cursor over Remote-SSH. The editor launchers ask once, then run `bruny ssh-config`, which edits `~/.ssh/config`.
- **For agents:** A localhost MCP server (streamable HTTP) that you register with Claude Code, Codex, or Antigravity in Settings, and an opt-in **Worker Pool** that shares its lock format with `bruny-pool`.

## Known limitations

- macOS only for now.
- The app isn't notarized (see [Install](#install)).
- The Cursor launcher is untested.
- Using an original Machine and its Instant Fork side by side in T3 Code is untested.
- T3 Connect from a second device is untested.
- Native Idle Pause on Bruny Work and Company plans is untested.
- Delete T3-Managed Machines from `t3bruny`. One deleted in Bruny's dashboard or CLI stays in T3 Code, and messages sent to it there aren't delivered.
- Registering the MCP server writes to the default `~/.claude.json` and `~/.codex/config.toml`. If you set `CLAUDE_CONFIG_DIR` or `CODEX_HOME`, copy the `t3bruny` entry to your own config.
- `t3bruny` doesn't wake a Paused Machine for scheduled T3 automations. Keep the Machine running if one has to fire; on Work and Company plans, **Stay Awake** holds off Native Idle Pause for up to 2 hours. Turning on T3 Connect also sets T3's `holdWebhooksWhileOffline`, which covers webhooks and doesn't wake the Machine. If an automation runs while the tunnel is closed, T3 Code shows the new chat only after it reconnects, for example when you send a message.
- Cost figures are estimates. The month covers only the activity `t3bruny` has loaded, and reads **since** a date when that starts after the 1st. Bruny's billing page is the authority.

## Architecture & Docs

- [GLOSSARY.md](GLOSSARY.md) — Canonical domain vocabulary
- [docs/adr/](docs/adr/) — Architecture Decision Records
- [SECURITY.md](SECURITY.md) — Trust model and how to report a vulnerability
- [CONTRIBUTING.md](CONTRIBUTING.md) — Development setup and checks
- [AGENTS.md](AGENTS.md) — Repository engineering rules and invariants
- [docs/release-checklist.md](docs/release-checklist.md) — Pre-public release sign-off checklist (`ready-for-human` gates)

## License & Attribution

Licensed under the [MIT License](LICENSE). Adapts the T3 sleep-aware proxy and Tauri tray foundations from [paukraft/t3boat](https://github.com/paukraft/t3boat) by Pau Kraft; see [NOTICE](NOTICE).
