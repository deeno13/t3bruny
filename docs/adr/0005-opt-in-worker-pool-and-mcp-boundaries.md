# ADR-0005: Opt-In Worker Pool Plugin and Safe Embedded MCP Boundaries

- **Status:** Accepted
- **Date:** 2026-12-23

## Context

Two power-user workflows elevate `t3bruny` from a passive status tray into a daily driver for multi-agent development:

1. **Cross-device Worker Pool (`bruny-pool`):** Developers working across laptops, desktops, and headless hubs share a small pool of sleeping Bruny VMs (e.g., `worker-01`, `worker-02` forked from `dev-golden`) using atomic SSH directory locks (`~/.cache/bruny-pool/locks/<worker>.lock/lease.json`) with 2h stale-lock reclamation and local fallback.
2. **Embedded Localhost MCP Server:** Coding agents (Claude Code, Codex, Antigravity) benefit from calling control-plane operations over streamable HTTP MCP (`127.0.0.1`), similar to `t3boat`'s MCP server.

However, public users should not be confronted with missing lock hosts on first launch, local lock fallback must not silently break cross-device exclusion, and autonomous agents must never silently delete VMs, restore paused VMs without undo, remove delete locks, or expose private ports publicly.

## Decision

1. **Opt-in native Rust Worker Pool plugin:**
   - Disabled by default for clean public onboarding; auto-suggested/detected when `bruny-pool` is found on `PATH`, or manually enabled in Settings.
   - Implement a **native Rust SSH lock-store client** wire-compatible with `bruny-pool`'s exact `~/.cache/bruny-pool/locks/<worker>.lock/lease.json` protocol:
     - Atomic `mkdir <worker>.lock` lock acquisition writing `lease.json` with fields `worker`, `owner` (persisted across app restarts so burst-fork ownership survives restart), `host` (lowercase short hostname from `gethostname()`), `label`, `acquired_at` (integer Unix epoch seconds from lock host clock), and `expires_at` (integer Unix epoch seconds).
     - Automatic stale-lease reclaim strictly when `now > expires_at` (using the lock host's clock; stale foreign leases may also be released without `--force`), and automatic **30-second orphan-directory reclaim** strictly when `age > 30` and `<worker>.lock` has no `lease.json` or unparseable JSON. Document the `rmtree`+`mkdir` reclaim race inherent to `bruny-pool` parity.
   - **Local fallback safety:** Ship with an empty default lock host (never hardcode a personal host). When the local machine *is* the configured lock host (or mode is local by configuration), local locks are authoritative and no fallback banner is shown. When a configured remote SSH lock host is unreachable and the client falls back to local locks, display a prominent **"Local locks only (lock host unreachable)"** banner and **require explicit desktop confirmation** before acquiring or releasing shared persistent workers so two devices cannot silently double-acquire.
     - The same applies to pausing: when the Leases cannot be checked, a persistent worker or `burst-*` machine is not paused without that confirmation (MCP returns `desktop_confirmation_required`, `Pause All` leaves it out unless explicitly included), and no Idle Nudge is sent for it. Other machines are unaffected.
   - **Acquire by name:** only a configured persistent worker can be named, so an agent cannot lease an expired or unlocked `burst-*` machine and then have Release delete it.
   - **Safe `burst-*` deletion & foreign-lease protection:**
     - `pool_release` may delete a Burst Fork without desktop confirmation **only** when (a) `t3bruny`'s local store explicitly recorded creating that machine as a Burst Fork AND (b) the caller's persisted `owner` matches the Lease's `owner`. Any other delete—including another machine that merely starts with `burst-`—requires explicit desktop confirmation.
     - When Worker Pool is enabled, `pause_machine` and `Pause All` **skip machines leased by another host by default**, displaying a clear warning (e.g., *"Skipped worker-01: leased by my-desktop"*), unless the user explicitly checks **"Include machines leased by other hosts"** in the confirmation dialog.
   - Configurable settings: lock host (default empty), persistent worker names, golden snapshot name, max VM slots, and lease TTL.
   - Tray controls when enabled: display active host + label + remaining TTL per worker, with **Acquire**, **Pause & Release**, **Force Unlock** (always requires confirmation), and **Burst Fork**.
2. **Safe embedded localhost MCP server (streamable HTTP on `127.0.0.1`):**
   - **Trust boundary:** Reject any request with an `Origin` header and any non-loopback `Host` header (`127.0.0.1` / `localhost` only), and any request without the install's bearer token, reinforced by strict destructive-action gates below. The token is random, replaced when the server moves to another port, kept in the app's owner-only state file, and written by registration into the agent's own config, which becomes owner-only too. It keeps out other users and programs that weren't given it, not a program that runs as the user and reads those files.
   - Expose read and reversible lifecycle tools: `list_machines`, `get_metrics`, `wake_machine`, `pause_machine` (respecting foreign leases), `create_machine`, `fork_snapshot`, `create_snapshot`, `manage_port_links` (token-protected links only), and (when Worker Pool is enabled) `pool_status`, `pool_acquire` (returning a structured `desktop_confirmation_required` error under local-lock fallback), `pool_release` (with tracked-burst/owner deletion guard above, returning `desktop_confirmation_required` for untracked/foreign bursts).
   - **Exclude completely in v1:** `delete_machine`, `unlock_delete_lock`, `host_public`, `force_unlock`, and `restore_snapshot` (**always**, because a Paused machine receives no 7-day undo snapshot).
   - Provide 1-click MCP registration in Settings for **Claude Code**, **Codex**, and **Antigravity**.

## Consequences

- **Positive:** Any public user can enable multi-device worker coordination without installing Python scripts, while remaining 100% interoperable with existing `bruny-pool` CLI users; prevents silent dual-acquisition during lock-host outages and prevents agents from triggering irreversible deletes or restores.
- **Negative:** Must maintain wire-format compatibility with `bruny-pool`'s lock directory schema (covered by unit tests against fixture lock dirs).
