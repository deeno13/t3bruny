# ADR-0002: Bruny ToS Guardrails, Host-Only Keys, and Plan-Aware Idle Policy

- **Status:** Accepted
- **Date:** 2026-12-23

## Context

An independent ToS, AUP, and security review of `t3bruny` against `bruny.dev/terms`, `bruny.dev/acceptable-use`, and `docs.bruny.dev` surfaced two critical constraints:

1. **Account-wide API keys:** Bruny `abx_` API keys currently grant full account access (machines, activity, and billing) with no documented per-VM scoped pause token. Placing an `abx_` key inside a sandbox VM where coding agents run with approvals disabled risks full account compromise.
2. **Trial vs. Paid auto-pause:** Bruny's web documentation (`docs.bruny.dev`) states that Trial supports manual pausing only (note: `bruny set --help` mentions either 30m or manual depending on Trial account settings), reserving configurable `10–60m` idle auto-pause for Work/Company plans. Shipping silent client-side auto-pausing for Trial users in a public OSS tool risks undermining a paid tier feature.

Meanwhile, `bruny 0.6.8` natively detects coding-agent activity, terminal/SSH/link traffic, desktop input, and CPU load for server-side idle pause.

## Decision

1. **Host-only credentials (zero `abx_` in VMs):** Never write `BRUNY_API_KEY` or any `abx_*` token into a VM, provisioning script, or synced file. Remove `t3boat`'s in-VM watchdog daemon entirely (cache freshness is handled on the host per ADR-0006).
2. **Plan detection, Idle Nudge, and Stay Awake:**
   - **Plan detection:** Read account plan metadata if exposed by Bruny's API/`whoami`, and provide an explicit plan tier selector in Settings (`Auto / Trial / Work & Company`). Because `effective_idle_pause_minutes == 0` can mean either Trial or Work (`never`), never infer Work solely from VM idle fields. When the plan is **unknown**, fail safe to Trial behavior (never auto-pause, never overwrite server-side `idle_pause_minutes`).
   - **Work / Company plans:** Configure Bruny's **Native Idle Pause** (`idle_pause_minutes`, `10–60m`) via REST/CLI and rely on **Idle Tunnel Teardown** (ADR-0003) so `t3bruny` does not block Bruny's native idle timer. **Adoption (`Enable T3 Code`)** preserves the user's existing `idle_pause_minutes` and `auto_wake` settings untouched.
   - **Trial (and unknown) plans — Idle Nudge:** Applies to **both** T3-Managed Machines and Plain VMs.
     - Allow a **low-rate background metrics poll every 5 minutes** *only* for currently running machines eligible for Idle Nudges (zero background metrics polling when all machines are Paused).
     - Idle condition: average CPU utilization `< 5%` over a `15m` metrics window (configurable), no active Worker Pool Lease, and no Stay Awake override.
     - For T3-Managed Machines whose tunnel is already closed, perform **one short `--no-wake` T3 turn probe** (only after REST confirms `status == "running"`) immediately before firing the nudge; if an **Active T3 Turn** is detected (e.g., started via T3 Connect), reset the idle timer and close the probe.
     - **Unknown-signal fail-safe:** If metrics or the T3 turn probe fail/time out, suppress the nudge rather than firing a false positive, and retry on the next 5-minute tick.
     - When idle criteria pass, fire a desktop notification (*"<machine> idle for 15m — Pause now?"*) with manual **Pause** and **Snooze 30m** actions (implemented via native macOS `UNUserNotificationCenter` because `tauri-plugin-notification`'s Actions API is mobile-only). Never auto-pause a Trial VM without user action.
   - **Explicit actions vs. auto-pause:** User-initiated Pause, MCP `pause_machine`, and Worker Pool `pool_release` are explicit lifecycle actions, not background auto-pause.
   - **Stay Awake (`30m` / `1h` / `2h`):** On Trial/unknown plans, suppresses Idle Nudges for the duration. On Work/Company plans, temporarily sets `idle_pause_minutes` to `never` (`0`) via `PATCH /v1/vms/{id}`, persists the raw prior `idle_pause_minutes` value locally (preserving `null` for account default vs `0` for never, never substituting `effective_idle_pause_minutes`), and ends it, restoring that value, when the timer expires, when the Mac sleeps, shuts down or logs out, when the app exits, or on next-launch crash recovery. A Machine whose live value is already `0` gets no Stay Awake, since that `0` may be another computer's, and a restore leaves alone a value that is no longer `0`. After a crash or without a network at that moment, the Machine stays at `never` until t3bruny runs again and reaches Bruny.
3. **Safe-by-default sync & global `abx_` secret guard:** Exclude `.git`, `node_modules`, `.env`, `.env.*`, `.envrc`, `*.key`, `*.pem`, `credentials.yml.enc`, `**/bruny/config.json`, and `.DS_Store` by default in every push/sync flow. Stage outgoing files into a temporary directory applying the exclude rules, scrub `BRUNY_API_KEY` / `abx_*` inside explicitly opted-in `.env` files in staging (never in place), scan all other staged files for `abx_` (**blocking the entire transfer** and surfacing the offending file path if found), and transfer from the verified staged copy.
4. **Destructive & public action confirmations:** Require explicit desktop confirmation for `Delete VM`, `Unlock delete-lock`, `bruny host public` (explicitly warning that visiting a public link wakes the machine and starts billing when `auto_wake` is on), `Restore snapshot` (always—running machines create a 7-day undo snapshot, whereas **Paused machines are NOT saved first** and restore is irreversible), `Force Unlock`, and `Pause All`.
5. **Localhost trust model & polite polling:**
   - Bind Sleep-Aware Proxy and MCP servers strictly to `127.0.0.1`.
   - **Sleep-Aware Proxy** retains upstream `t3boat` pairing codes, bearer tokens, and auth tickets.
   - **Embedded MCP server** rejects any request carrying an `Origin` header and any non-loopback `Host` header, explicitly adopting local-process trust (same model as `t3boat`) paired with ADR-0005's destructive-action gates.
   - Poll VM lists at `30–60s` (slower when hidden), full popover metrics at `~60s` only while open, background Trial idle metrics at `5m` only for running machines, cache catalog endpoints (`/v1/regions`, `/v1/plans`, `/v1/images`) daily, and use `?wait=20` long-poll with backoff for operations.

## Consequences

- **Positive:** Eliminates an entire in-VM daemon and secret surface; prevents accidental `abx_` leakage across all outgoing files; provides reliable Idle Nudge signals even when the popover is closed; respects Bruny's paid vs. Trial boundaries.
- **Negative:** Trial users must click **Pause** on the notification (or use **Pause All**) rather than getting silent auto-sleep; Work Stay Awake requires crash-recovery restoration of `idle_pause_minutes`.
- **Reopen trigger:** If Bruny ships scoped per-VM pause tokens or changes Trial auto-pause terms publicly, this ADR can be revisited.
