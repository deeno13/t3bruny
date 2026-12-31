<p align="center">
  <img src="src-tauri/icons/128x128@2x.png" alt="" width="72">
</p>
<h1 align="center">t3bruny</h1>
<p align="center">
  Manage <a href="https://bruny.dev">Bruny</a> cloud sandboxes from the macOS menu bar.<br>
  Read cached <a href="https://t3.codes">T3 Code</a> threads without waking a paused Machine.
</p>
<p align="center">
  <a href="https://github.com/deeno13/t3bruny/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/deeno13/t3bruny/ci.yml?branch=main&amp;style=flat-square&amp;label=CI" alt="CI status"></a>
  <img src="https://img.shields.io/badge/platform-macOS-555?style=flat-square" alt="macOS">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-4c1?style=flat-square" alt="MIT license"></a>
</p>
<p align="center">
  <a href="#features">Features</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#trust-and-privacy">Trust and privacy</a> ·
  <a href="#compatibility">Compatibility</a> ·
  <a href="#build-from-source">Build from source</a>
</p>
<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/img/popover-dark.png">
    <img src="docs/img/popover-light.png" alt="t3bruny menu bar popover showing a Machine and its controls" width="360">
  </picture>
</p>

A Bruny account is required. T3 Code Desktop is optional and needed only to open Machines in T3 Code. The preview uses sample data.

<a name="what-t3bruny-does"></a>

<a name="features"></a>

## Features

- **Manage Machines from the menu bar** with power controls, Pause All, CPU, RAM and disk metrics, snapshots, forks, restore, Port Links and Delete Lock. Existing Machines appear alongside T3-Managed Machines and can be adopted with **Enable T3 Code**.
- **Browse cached T3 conversations** and shell assets while a Machine is paused or disconnected.
- **Choose how to connect** with launchers for T3 Code, Bruny Desktop, a terminal, VS Code or Cursor. The editor launchers ask before running `bruny ssh-config`, which edits your SSH configuration.
- **Handle idle time by plan** with Bruny's Native Idle Pause on Work and Company plans. On Trial or unknown plans, an Idle Nudge offers a manual **Pause** action and never pauses automatically.
- **See estimated costs and quota** in USD or MYR, including a Trial quota gauge.
- **Use agent tools when needed** through an optional localhost MCP server for Claude Code, Codex and Antigravity, and an opt-in Worker Pool compatible with `bruny-pool`.

| Action | Effect on a paused Machine |
| :--- | :--- |
| Browse cached conversations and shell assets | Stays paused |
| Send a message, open a file or open an uncached chat | Wakes the Machine |

<a name="install"></a>
<a name="requirements"></a>

<a name="quick-start"></a>

## Quick start

You need macOS, a Bruny account and API key, and the Bruny CLI. The app was developed against Bruny CLI 0.6.8 and offers to install it if missing. Git is needed to add a local project to a Machine.

1. Download the `.dmg` and `SHA256SUMS` from [Releases](https://github.com/deeno13/t3bruny/releases) when available, or [build from source](#build-from-source).
2. Keep the downloads in the same folder and verify the disk image. The command should report `OK` for the `.dmg`.

   ```sh
   shasum -a 256 -c SHA256SUMS --ignore-missing
   ```

3. Open the disk image and drag `t3bruny` to Applications. On first launch, macOS may block the app because it is not notarized. Open **System Settings > Privacy & Security** and choose **Open Anyway**.
4. Sign in with `bruny login` or paste an API key in the app. Open its menu bar icon and select a Machine. Choose **Enable T3 Code** on an existing Machine to use it with T3 Code.

<details>
<summary>Opening an ad-hoc signed app</summary>

Releases are ad-hoc signed and not notarized with an Apple Developer ID. macOS may block the first launch. Open **System Settings → Privacy & Security** and choose **Open Anyway**. On macOS 15 and later, right-clicking and choosing **Open** no longer bypasses the block. The checksum detects a bad download but does not prove who built it. There is no automatic update.

A Finder-launched app does not inherit variables exported in `.zshrc`. `BRUNY_API_KEY` works only when present in the app's own environment.

</details>

<a name="trust-and-privacy"></a>

## Trust and privacy

The Bruny API key stays on the host and is never written into a Machine. T3 traffic uses a private SSH tunnel and a localhost proxy rather than a public T3 endpoint. Cached conversations stay available locally when the Machine is paused. The tunnel closes after three idle minutes by default, configurable in settings, so it does not keep the Machine awake indefinitely.

File sync excludes common secret and dependency paths by default. Transfers are blocked if a Bruny key is found in a regular outgoing file. Explicitly opted-in environment files have Bruny credentials scrubbed. See [SECURITY.md](SECURITY.md) for the trust model and vulnerability reporting.

<a name="known-limitations"></a>

<a name="compatibility"></a>

## Compatibility

- macOS is the only release target. The release workflow builds a universal Apple Silicon and Intel binary, but Intel launch is untested. No minimum macOS version has been set or tested.
- Cursor, T3 Connect from a second device, using an original Machine and its Instant Fork together in T3 Code, and Native Idle Pause on Work and Company plans are untested.
- Cost figures are estimates based on loaded activity. Bruny's billing page is authoritative.

<details>
<summary>Automation, deleted Machines and MCP settings</summary>

`t3bruny` does not wake a paused Machine for scheduled T3 automations. Keep it running when an automation must fire. On Work and Company plans, **Stay Awake** can hold off Native Idle Pause for up to two hours. T3 Connect enables T3's `holdWebhooksWhileOffline` for webhooks without waking the Machine. Chats created while the tunnel is closed appear after reconnection.

Delete T3-Managed Machines from `t3bruny`. A Machine deleted through Bruny's dashboard or CLI remains in T3 Code and messages sent there are not delivered.

MCP registration writes to `~/.claude.json` and `~/.codex/config.toml` for Claude Code and Codex. If you use `CLAUDE_CONFIG_DIR` or `CODEX_HOME`, copy the `t3bruny` entry to your own configuration.

</details>

<a name="build-from-source"></a>

## Build from source

Install Xcode Command Line Tools, [Bun](https://bun.sh), Node.js 22.12 or newer and stable Rust. Then run on macOS.

```sh
git clone https://github.com/deeno13/t3bruny.git
cd t3bruny
bun install
bun run tauri build --bundles app
```

The app is at `src-tauri/target/release/bundle/macos/t3bruny.app`. See [CONTRIBUTING.md](CONTRIBUTING.md) for development and verification commands.

<a name="architecture--docs"></a>

## Project links

- [Glossary](GLOSSARY.md) and [architecture decisions](docs/adr/)
- [Security](SECURITY.md) and [contributing](CONTRIBUTING.md)
- [Engineering rules](AGENTS.md) and [release checklist](docs/release-checklist.md)

<a name="license--attribution"></a>

## Credits and license

`t3bruny` adapts the sleep-aware T3 Code proxy and Tauri tray foundations from [paukraft/t3boat](https://github.com/paukraft/t3boat) by Pau Kraft. It is licensed under the [MIT License](LICENSE), which preserves `Copyright (c) 2026 Pau Kraft`. See [NOTICE](NOTICE) for the upstream reference and redistribution details.

`t3bruny` is an unofficial project. It is not affiliated with, sponsored by or endorsed by T3 Code, Bruny, Maideasy Sdn. Bhd., Boat or t3boat. All product names, logos and trademarks are the property of their respective owners.
