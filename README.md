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

`t3bruny` is an unofficial project. It is not affiliated with, sponsored by or endorsed by T3 Code, Bruny, Maideasy Sdn. Bhd., Boat or t3boat. All product names, logos and trademarks are the property of their respective owners.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/img/popover-dark.png">
    <img src="docs/img/popover-light.png" alt="A running Machine with sample CPU, RAM and disk charts, a Pause button and a link to the last T3 Code thread" width="360">
  </picture>
</p>

T3 Code Desktop is optional. You can manage your existing Bruny Machines without it.

<a name="what-t3bruny-does"></a>

## Features

On a paired Machine, choose **Last thread** to return to your most recent cached conversation in T3 Code.

| What you do | What happens to a paused Machine |
| :--- | :--- |
| Browse the thread list or read a cached conversation | It stays paused. Your Mac serves the saved copy. |
| Send a message | It wakes. `t3bruny` queues the message while it reconnects. |
| Open an uncached thread or a project file, or choose **Wake & Refresh** | It wakes to fetch the latest data. |

- **Manage your Machines.** Wake or pause a Machine, confirm **Pause All** or turn on Delete Lock to prevent accidental deletion.
- **Track usage.** Check 15-minute CPU, RAM and disk charts, estimated costs in USD or MYR and your Trial quota for Machines and RAM.
- **Connect to a workspace.** Open a terminal, launch VS Code or Cursor over Remote-SSH, or open Bruny Desktop in your browser. Each launcher wakes a paused Machine.
- **Try changes on a copy.** Fork a Machine or a Snapshot and share an app preview with a Port Link. If you restore a Snapshot on a paused Machine, Bruny skips the undo snapshot.
- **Choose when to pause.** Work and Company plans support Bruny's Native Idle Pause. On Trial or when the plan is unknown, `t3bruny` never auto-pauses. An Idle Nudge lets you choose **Pause** or **Snooze 30m**.

<a name="install"></a>
<a name="requirements"></a>

## Quick start

You'll need a Mac and a Bruny account. If you're [building from source](#build-from-source), open the app you built and go straight to [Connect to Bruny](#connect-to-bruny).

### Install a release

1. When a build is available, download the `.dmg` and `SHA256SUMS` from the same [GitHub release](https://github.com/deeno13/t3bruny/releases). Save both in the same folder.
2. In Terminal, run this command from that folder. Continue only if it prints `OK` for your disk image.

   ```sh
   shasum -a 256 -c SHA256SUMS
   ```

3. Open the disk image, drag `t3bruny` to Applications and open it from there.
4. If macOS blocks the first launch, go to **System Settings → Privacy & Security** and choose **Open Anyway**. Confirm when prompted.

Release builds are signed ad hoc without an Apple Developer ID. Apple hasn't notarized them. The checksum detects a corrupted download but can't verify who built it. Updates are manual.

### Connect to Bruny

1. Click the `t3bruny` icon in the menu bar. If the Bruny CLI is missing, choose **Install**.
2. If prompted, paste your Bruny API key and choose **Sign in**, or run `bruny login` in Terminal and choose **Check again**.
3. Select an existing Machine to see its controls, or use **+** to create one.
4. To add T3 Code, choose **Enable T3 Code** or **Wake and Enable T3 Code**. Once setup finishes, choose **Pair with T3 Code** and follow the prompt in the desktop app.

<details>
<summary>CLI, Git and editor setup</summary>

`t3bruny` was developed against Bruny CLI 0.6.8. It can read `BRUNY_API_KEY` from its own environment. Apps opened from Finder don't inherit variables exported in `.zshrc`.

Adding a local project requires Git. The first time you launch an editor over Remote-SSH, the app asks before running `bruny ssh-config`, which updates `~/.ssh/config`.

</details>

## Trust and privacy

`t3bruny` passes the API key you enter to `bruny login` on your Mac. It never copies the key into a Machine.

T3 Code connects through a localhost proxy and a private SSH tunnel. The tunnel closes after three idle minutes by default. Cached chats and queued messages rely on your Mac's file permissions. The app doesn't encrypt them.

<details>
<summary>File transfers and agent access</summary>

**Folder Sync** excludes common secret files and dependencies and blocks the whole transfer if a staged file contains `abx_`. **Add Project** clones the Git remote inside the Machine. If you include environment files, the app removes lines containing Bruny API keys before sending them.

The local MCP server starts with the app. In **Settings**, you can register Claude Code, Codex or Antigravity to manage Machines. Registration adds a token to the client's configuration. The optional **Worker Pool** shares leases with `bruny-pool`.

Registration uses `~/.claude.json` for Claude Code and `~/.codex/config.toml` for Codex. If you use `CLAUDE_CONFIG_DIR` or `CODEX_HOME`, copy the `t3bruny` entry to your custom configuration.

See [SECURITY.md](SECURITY.md) for the limits of these checks, agent permissions and private vulnerability reporting.

</details>

<a name="known-limitations"></a>

## Compatibility

- Releases target macOS only. The universal app includes Apple silicon and Intel code. Launching on an Intel Mac is untested, and the minimum macOS version hasn't been verified.
- Cursor, T3 Connect from a second device, using an original Machine and its Instant Fork together in T3 Code, and Native Idle Pause on Work and Company plans are untested.
- The monthly estimate covers only the activity the app has loaded. Check Bruny's billing page for actual charges.

<details>
<summary>Scheduled automations and deleted Machines</summary>

`t3bruny` does not wake a paused Machine for scheduled T3 automations. Keep it running when an automation must fire. On Work and Company plans, **Stay Awake** can hold off Native Idle Pause for up to two hours. T3 Connect enables T3's `holdWebhooksWhileOffline` for webhooks without waking the Machine. Chats created while the tunnel is closed appear after reconnection.

When you delete a T3-Managed Machine, remove its entry in T3 Code under **Settings → Environments**. Deleting through `t3bruny` gives you a reminder. Messages sent to a deleted Machine won't arrive.

</details>

## Build from source

On your Mac, install the Xcode Command Line Tools, [Bun](https://bun.sh), Node.js 22.12 or newer and stable Rust.

```sh
git clone https://github.com/deeno13/t3bruny.git
cd t3bruny
bun install --frozen-lockfile
bun run tauri build --bundles app
open src-tauri/target/release/bundle/macos/t3bruny.app
```

Once the menu bar icon appears, [connect to Bruny](#connect-to-bruny). See [CONTRIBUTING.md](CONTRIBUTING.md) for development and verification commands.

<a name="architecture--docs"></a>

## Project links

- [Glossary](GLOSSARY.md) and [architecture decisions](docs/adr/)
- [Security](SECURITY.md) and [issue tracker](https://github.com/deeno13/t3bruny/issues)
- [Engineering rules](AGENTS.md) and [release checklist](docs/release-checklist.md)

<a name="license--attribution"></a>

## Credits and license

`t3bruny` adapts the sleep-aware T3 Code proxy and Tauri tray foundations from [paukraft/t3boat](https://github.com/paukraft/t3boat) by Pau Kraft. It is licensed under the [MIT License](LICENSE), which preserves `Copyright (c) 2026 Pau Kraft`. See [NOTICE](NOTICE) for the upstream reference and redistribution details.
