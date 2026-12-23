# ADR-0001: Adapt `paukraft/t3boat` into a Clean Single-App Repository

- **Status:** Accepted
- **Date:** 2026-12-23

## Context

Building a sleep-aware T3 Code proxy from scratch requires reproducing ~2,500 lines of subtle Effect-RPC WebSocket/HTTP caching, message queuing past T3's 15-second slow-request threshold, media asset serving, and linked-environment proxying, plus cross-platform Tauri v2 tray/popover plumbing.

[`paukraft/t3boat`](https://github.com/paukraft/t3boat) (MIT License) already solves the T3 proxy and Tauri tray layers cleanly, but couples them tightly to `boat.dev` (snapshot-on-sleep, 12-day keep-alive, `boat` CLI-only control, Boat billing API, marketing site `apps/web`, and Boat pixel-art UI).

## Decision

1. **Adapt, do not rebuild clean-room:** Reuse and adapt `t3boat`'s `proxy/` layer and Tauri v2 tray/desktop plumbing in `t3bruny`, referencing upstream commit `5a6d2c0d02850fef7ee780d3dbb3d800dfe862d8`.
2. **Clean single-app repository layout:** Root of `t3bruny` holds the Tauri v2 + React desktop app (`src/` and `src-tauri/`). Drop `apps/web` and strip all Boat-specific snapshot-on-sleep, 12-day keep-alive, in-VM watchdog (replaced by ADR-0006), and pixel-boat code.
3. **Attribution & non-affiliation:** Preserve Pau Kraft's exact MIT copyright line (`Copyright (c) 2026 Pau Kraft`) verbatim in `LICENSE`, document the upstream source and reference SHA in `NOTICE`, ship both `LICENSE` and `NOTICE` inside every packaged app bundle, and include a prominent non-affiliation disclaimer (*not affiliated with T3 Code, Bruny, Maideasy Sdn. Bhd., Boat, or t3boat*).
4. **Public-first OSS positioning:** Ship as `t3bruny` (initialized as a private GitHub repo during initial build and flipped to public once v1 passes verification and security review). Personal workflows (such as `bruny-pool`) live behind opt-in settings.
5. **macOS-first v1, cross-platform architecture:** Verify macOS menu bar builds end-to-end in v1 while keeping Rust/Tauri code cross-platform (including Windows `wsl.exe` `bruny` CLI shim and standard tray positioning) for Windows and Linux follow-up.

## Consequences

- **Positive:** Immediate reliability on T3's offline caching/queuing protocol; clean single-app repo for parallel agent work; distinct native macOS developer-utility UI (`OrbStack`/`Raycast` craft) instead of a Boat reskin.
- **Negative:** Future upstream `t3boat` proxy fixes require manual diff/port against the recorded reference commit SHA in `NOTICE`.
- **Trademark note:** `t3bruny` combines two product names; the disclaimer mitigates confusion, and we may optionally notify `help@bruny.dev` once public.
