# t3bruny

An **unofficial** menu bar and system tray control plane for [Bruny](https://bruny.dev) cloud sandboxes and [T3 Code](https://t3.codes), built with Tauri v2, Rust, and React.

> **Disclaimer:** Unofficial community project. Not affiliated with, sponsored by, or endorsed by T3 Code, Bruny, Maideasy Sdn. Bhd., Boat, or t3boat.

## What `t3bruny` Does

- **Unified Bruny fleet in the menu bar:** Manage both T3-Managed Machines and Plain VMs from a single popover, with 1-click **Enable T3 Code** adoption on any existing VM.
- **Sleep-aware T3 Code proxy:** Localhost proxy (`127.0.0.1`) caches T3 threads and shell assets while a machine is Paused so browsing cached conversations never wakes or bills the VM, and wakes cleanly on demand.
- **Private SSH transport:** Tunnels T3 daemon traffic over private `ssh -L` via `bruny ssh --stdio --no-wake --path auto` using an app-owned SSH key and `known_hosts`, with immediate idle teardown—no public T3 endpoint exposed and no interference with Bruny's native idle pause.
- **Host-only compliance & safety:** Never stores a Bruny `abx_` API key inside any VM. Uses Bruny's native `idle_pause_minutes` on paid plans and host-side **Idle Nudge** desktop notifications on Trial.
- **Bruny-native controls:** Live 15-minute CPU/RAM/Disk sparklines, Snapshot / Instant Fork / Time-Travel Restore, Port Links manager (`bruny host`), Activity Feed, Delete Lock, `Pause All`, USD/MYR cost estimator, and Trial quota gauge.
- **Developer launchers:** One-click Open in T3 Code, Bruny Desktop, Attach Terminal (`Ghostty` / `iTerm2` / `Terminal.app`), and Open in Cursor / VS Code Remote-SSH.
- **Extensible:** Embedded localhost MCP server (streamable HTTP) and an opt-in **Worker Pool** plugin wire-compatible with cross-device `bruny-pool` SSH lock stores.

## Scheduled Automations (v1)

Automatic waking of Paused Machines for scheduled T3 automations is out of scope in v1. For unattended scheduled or webhook turns while away, enable **T3 Connect** (`holdWebhooksWhileOffline: true`) in Machine details or keep the Machine running with **Stay Awake**.

## Architecture & Docs

- [GLOSSARY.md](GLOSSARY.md) — Canonical domain vocabulary
- [docs/adr/](docs/adr/) — Architecture Decision Records
- [AGENTS.md](AGENTS.md) — Repository engineering rules and invariants
- [docs/release-checklist.md](docs/release-checklist.md) — Pre-public release sign-off checklist (`ready-for-human` gates)

## Development

Needs [Bun](https://bun.sh), Node.js 22+, and stable Rust.

```sh
bun install
bun run tauri dev      # the menu bar app
bun run dev            # the popover in a browser, on mock data
bun test && bun run typecheck
cargo test --manifest-path src-tauri/Cargo.toml
```

`bun run tauri build --bundles app` makes `t3bruny.app`.

## License & Attribution

Licensed under the [MIT License](LICENSE). Adapts the T3 sleep-aware proxy and Tauri tray foundations from [paukraft/t3boat](https://github.com/paukraft/t3boat) by Pau Kraft; see [NOTICE](NOTICE).
