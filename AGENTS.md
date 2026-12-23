# AGENTS.md

Durable engineering facts and non-negotiable invariants for `t3bruny`.

## Repository Workflow

- **Never push directly to `main`.** Always work on a semantic branch (`feat/`, `fix/`, `docs/`, `perf/`, `refactor/`, `test/`, `chore/`) and open a pull request.
- **Use Conventional Commits** (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `chore:`, `ci:`).
- **No AI attribution** in commit messages, trailers (`Co-Authored-By`), or PR bodies.
- **PRs:** Follow the `pr-writing` skill. Assign PRs to `@me` and apply matching existing labels: at least one `area:*` label, one kind label (`bug`, `enhancement`, `documentation`, `dependencies`, `ci`), and `Security` when relevant. Never apply issue-triage labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`) to PRs.

## Hard Invariants (Security, ToS & Platform)

1. **No Bruny API keys inside VMs:** Never write `BRUNY_API_KEY` or any `abx_*` credential into a VM, provisioning script, or synced file. Never install an in-VM Bruny API pause/watchdog script.
2. **Respect Bruny plan boundaries:** On Work/Company plans, configure Bruny's native `idle_pause_minutes` (`10–60m`). On Trial or unknown plans, never auto-pause silently—fire a host-side **Idle Nudge** desktop notification with a manual 1-click **Pause** action instead. Explicit user pauses, MCP `pause_machine`, and `pool_release` are intentional actions, not background auto-pause.
3. **Never accidentally wake paused VMs:** Check VM status via Bruny REST API before opening tunnels or polling; pass `--no-wake` to **every background `bruny ssh`, `exec`, `push`, and `pull`** command; disable SSH `ControlMaster`/`ControlPersist` (`-o ControlMaster=no -o ControlPath=none`) on managed T3 tunnels; never use `StrictHostKeyChecking=no`. User launchers that wake a machine are explicit wake actions (`POST /v1/vms/{id}/actions` with `{"action":"resume"}`).
4. **Safe sync defaults & `abx_` blocking:** Exclude `.git`, `node_modules`, `.env`, `.env.*`, `.envrc`, `*.key`, `*.pem`, `credentials.yml.enc`, `**/bruny/config.json`, and `.DS_Store` by default in every push/sync flow. Scan all outgoing synced files for `abx_`: scrub `BRUNY_API_KEY` / `abx_*` inside explicitly opted-in `.env` files, and **block the entire transfer** if `abx_` appears in any other outgoing file.
5. **Localhost-only bindings & trust boundaries:** Bind Sleep-Aware Proxy and MCP HTTP servers strictly to `127.0.0.1`. Retain upstream pairing/bearer/ticket auth on the Sleep-Aware Proxy. On MCP, reject any request with an `Origin` header and any non-loopback `Host` header.
6. **Confirm destructive or public actions:** Require explicit human confirmation for `Delete VM`, `Unlock delete-lock`, `bruny host public`, `Restore snapshot` (always—a Paused machine gets no undo snapshot), `Force Unlock`, and `Pause All`. Exclude or gate these operations in the embedded MCP server.
7. **Polite REST polling:** Poll VM lists at `30–60s` (slower when popover is hidden), full metrics at `~60s` while popover is open, low-rate background metrics at `5m` *only* for currently running machines eligible for Idle Nudges, cache `/v1/regions`, `/v1/plans`, and `/v1/images` daily, and use `?wait=20` long-poll with backoff for operations.
8. **Docker resume-stall safety:** Never create custom Docker bridges with host IPv4 addresses during VM provisioning (`inhibit_ipv4=true` guardrail on Debian 13 Bruny VMs).
9. **Cross-platform architecture, macOS-first v1:** Verify macOS menu bar builds end-to-end in v1 while keeping Rust/Tauri code cross-platform (including the `wsl.exe` `bruny` shim on Windows).
10. **Upstream MIT attribution & non-affiliation:** Keep `LICENSE` (preserving `Copyright (c) 2026 Pau Kraft` verbatim) and `NOTICE` intact in source and release bundles, and maintain the non-affiliation disclaimer.

## Agent skills

### Issue tracker

Issues and specs are tracked in GitHub Issues for `deeno13/t3bruny` via `gh`. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five canonical issue-triage labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context layout (`GLOSSARY.md` at repo root and `docs/adr/`). See `docs/agents/domain.md`.
