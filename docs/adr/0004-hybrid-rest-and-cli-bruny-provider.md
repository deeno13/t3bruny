# ADR-0004: Hybrid Bruny Provider (Direct REST API + `bruny` CLI) and Unified Fleet

- **Status:** Accepted
- **Date:** 2026-12-23

## Context

Bruny provides both a REST API (`https://app.bruny.dev/v1/*`) and a CLI (`bruny`, currently `0.6.8`). Each exposes capabilities the other lacks:

- **REST-only / REST-optimal:** Non-waking VM status polling, long-poll operations (`?wait=20`), explicit user resume (`POST /v1/vms/{id}/actions` with `{"action":"resume"}`, unlike `/wake` which returns `409 auto_wake_off` when `auto_wake` is disabled), 15-minute VM telemetry (`/v1/vms/{id}/metrics`), activity events (`/v1/events`), Delete Lock (`PATCH /v1/vms/{id}`), and dynamic catalog discovery (`/v1/regions`, `/v1/plans`, `/v1/images`).
- **CLI-only / CLI-optimal:** `login`, `ssh --stdio`, `ssh-config`, `attach`, `exec`, `push`/`pull` incremental sync, `host` Port Link management, and `snapshot`/`fork`/`restore`.

Additionally, Bruny does not currently expose a `/v1/billing` endpoint (`price_cents_hour` is `null` in `/v1/plans`), and users frequently have existing Plain VMs on their account alongside T3-Managed Machines.

## Decision

1. **Hybrid provider crate (`src-tauri/src/bruny/`):**
   - Use **direct Rust `reqwest` REST calls** for VM listing/status, explicit wake (`POST /v1/vms/{id}/actions {"action":"resume"}`), pause, delete, Delete Lock, idle settings, long-poll operations (`?wait=20`), metrics, events, and daily-cached regions/plans/images.
   - Shell out to **`bruny` CLI** (with cross-platform `wsl.exe -d <distro>` shim support on Windows) for `login`, `create --starter --no-wait --json` (when creating with a Starter Package, which is not in the documented REST create payload), `ssh --stdio`, `ssh-config`, `attach`, `exec`, `push`/`pull`, `host`, and `snapshot`/`fork`/`restore`.
   - Pass `--no-wake` to **every background `ssh`, `exec`, `push`, and `pull`** call. User-clicked launchers (**Wake**, **Attach Terminal**, **Open Desktop**, **Open in Cursor / VS Code**) issue an explicit REST `POST /v1/vms/{id}/actions {"action":"resume"}` first so launchers work even when `auto_wake` is disabled and `bruny ssh-config` can install keys on a running VM.
2. **Zero-friction auth reuse + guided onboarding:** Automatically read `BRUNY_API_KEY` or the existing `bruny` CLI config file (`~/Library/Application Support/bruny/config.json` on macOS, `~/.config/bruny/config.json` on Linux/WSL) so existing CLI users sign in once. When `bruny` CLI or credentials are missing, display an onboarding screen offering the official `bruny` install step and API-key login (`bruny login`).
3. **Unified fleet view with 1-click adoption:** Display all VMs on the Bruny account in a single popover list—T3-Managed Machines at the top, Plain VMs below under a subtle divider. Every VM exposes full Bruny controls (Wake/Pause, Snapshot/Fork/Restore, Port Links, Metrics, Activity Feed, Delete Lock, Desktop, Attach Terminal, Open in Cursor/VS Code), and Plain VMs include a 1-click **Enable T3 Code** action (preserving existing `idle_pause_minutes` and `auto_wake`).
4. **Estimated spend & quota display:** Reconstruct approximate today/month spend from `/v1/events` + local state transitions multiplied by an editable hourly rate table (seeded with published Bruny USD rates + configurable USD→MYR conversion). Label all totals `Est.` with a 1-click link to `app.bruny.dev/billing`, and display a configurable Trial quota gauge (`VMs` and concurrent `RAM` active) in the header.

## Consequences

- **Positive:** Fast, low-overhead UI updates and sparklines without shelling out on every poll; user wakes work even when a VM has `auto_wake` disabled; full access to `bruny 0.6.8` snapshots, forks, links, and direct SSH; immediate value for existing Plain VMs.
- **Negative:** Requires keeping `bruny` CLI config-path parsing aligned if Bruny changes its local config schema (mitigated by honoring `BRUNY_API_KEY` and surfacing clear re-auth guidance on 401).
