# ADR-0006: Host-Driven Cache Freshness Protocol and Project Sync

- **Status:** Accepted
- **Date:** 2026-12-23

## Context

Two concrete design gaps arise from removing `t3boat`'s in-VM watchdog (ADR-0002) and replacing `boat`'s GitHub-linked project add flow on Bruny:

1. **Cache freshness without a watchdog:** Upstream `t3boat` trusts its offline T3 cache only after its in-VM watchdog drains active turns and acknowledges a sequence number before sleep. Without an in-VM watchdog, Bruny may pause a VM natively (on Work/Company) after `t3bruny`'s SSH tunnel has already closed, or a user may run turns out-of-band via T3 Connect from a phone/browser—meaning the local cache can fall behind the VM.
2. **"Add project" vs. folder sync:** Upstream `t3boat` clones repositories inside the sandbox so full `.git` history works in T3 Code, whereas `bruny push` with default safe excludes omits `.git`, which would leave no git repository for commits or PRs.

## Decision

### 1. Host-Driven Capture & Staleness Protocol

- **Capture triggers:**
  1. **Continuous passive capture** while the SSH tunnel is open (recording Effect-RPC thread/transcript snapshots as in `t3boat`).
  2. **Explicit pre-teardown capture** immediately before **Idle Tunnel Teardown** (ADR-0003).
  3. **Explicit pre-pause capture** immediately before any host-initiated Pause (Pause button, `Pause All`, MCP `pause_machine`, or `pool_release`).
- **Idle traffic definition for tunnel teardown:** An open idle WebSocket connection and WebSocket `ping`/`pong` or status heartbeats do **not** count as live traffic. Only an **Active T3 Turn** or non-heartbeat mutating/live RPC resets the `3m` Idle Tunnel Teardown timer. When the timer fires, the proxy runs a pre-teardown Capture, transitions into **cached-while-disconnected** mode (keeping T3 Desktop's local WebSocket connected smoothly), and closes only the upstream `ssh -L` tunnel.
- **Behavior when VM is `running` but tunnel is closed:** Read-only browsing (thread list, cached shell assets, cached transcripts) is served from the local cache **without** reopening the tunnel. Mutating or live requests (sending a message, creating/deleting a thread, live terminal/file RPC, explicit **Wake & Refresh**) reopen the tunnel on demand (verifying REST `running` first, or issuing an explicit `resume` action if Paused).
- **Queued messages:** T3 Code is told Success for a message sent to a Paused machine, so the proxy never drops one silently. A message T3's server refuses stays on disk and is shown in the popover until dismissed; it is not sent again. If Bruny could not be reached for the wake the message asked for, the proxy asks again every 30s for up to 10 minutes. It stops once Bruny answers, and never wakes for a message left from an earlier pause or app run; that one is shown as waiting.
- **Capture manifest & proxy phases:** Because there is no in-VM watchdog, each Capture fetches the unfiltered shell snapshot plus each active thread's current sequence directly from the T3 server over the open tunnel, storing a host-computed `CaptureManifest` (`captured_at`, `server_version`, per-thread sequences, and optional host-initiated `pause_op_id`). The Sleep-Aware Proxy operates in three explicit phases: `LiveConnected`, `CachedWhileRunning` (after Idle Tunnel Teardown while the VM stays running), and `CachedWhilePaused` (`stopped/stopped`).
- **Shared pause pipeline:** Every pause entry point (Pause button, `Pause All`, Idle Nudge action, MCP `pause_machine`, `pool_release`) runs one shared pipeline: `LeaseGuard check → Capture (bounded 12s budget; if tunnel is already closed or Capture fails, proceed to pause and mark cache stale) → close tunnel → REST pause → verify stopped/stopped`.
- **Staleness detection & UX:** Record `last_captured_at` and any matched host-initiated `pause_op_id` per T3-Managed Machine, allowing a 1-minute server/host clock-skew tolerance and a 2-minute capture-to-stop window so our own pre-pause Capture followed by its `pause` event is treated as **fresh**. A Native Idle Pause occurring after Idle Tunnel Teardown with no intervening unmatched `resume` is also treated as fresh when T3 Connect is disabled. Mark the local cache as **potentially stale** when either (a) `GET /v1/events` shows an unmatched `resume` (or unmatched `pause` outside the matched pause window) after `last_captured_at`, or (b) `connect == true` (T3 Connect enabled) while the tunnel has been closed, or (c) pre-pause Capture failed or was skipped. Never force-wake a Paused machine merely to browse; serve read-only shell and chat transcripts with a subtle **"Cached · may be stale"** indicator and a 1-click **Wake & Refresh** action, while **refusing cached replay** (waking/reconnecting instead) for editable/decision reads (opened files and branch-decision reads) so T3 editors cannot overwrite state from stale data. T3 Code also sends two of these on its own as a chat opens, so neither wakes the machine: `t3.json` is served as last seen (T3 Code saves a file only if it still has the contents it showed, by `ifRevisions`), and `scheduledTasks.subscribe` waits until the machine is reached. Any live turn or explicit refresh reconnects and replaces the cached snapshot atomically.
- **Fork identity & Restore cache invalidation:** Instant Fork copies `~/.t3/userdata/environment-id`, T3 tokens, SSH keys, and T3 Connect state; `Enable T3 Code` and post-fork setup detect or regenerate a fresh `environmentId`, T3 token, and host-key pin (clearing inherited T3 Connect state) so T3 Code never rejects duplicate `environmentId`s. `Time-Travel Restore` drops the Capture, closes the tunnel, and re-verifies app SSH key, host key pin, and T3 server version on next wake.
- **Scheduled T3 automations (v1 scope):** Without an in-VM watchdog, **automatic waking of Paused machines for scheduled T3 automations is out of scope for v1**. Users who need unattended scheduled/webhook turns while away should enable T3 Connect (`holdWebhooksWhileOffline: true`) or keep the machine awake via **Stay Awake**.

### 2. Two Distinct Project Sync Flows

- **Add Project to T3-Managed Machine (Git-backed clone + T3 registration):**
  - Inspect the local repository's `origin` remote URL and active branch, strip any embedded URL userinfo (`user:token@`) and normalize SSH remotes to HTTPS (reporting unpushed local branches clearly), then drive T3's `projectClone.start` (registering the project in T3 under `~/work/<project>`) so `.git`, branches, commits, and PRs work natively in T3 Code.
  - **Private repo authentication:** Rely on the VM's own GitHub auth (Bruny's dashboard/agent auth or a guided `gh auth login` inside the VM). Never silently copy host `~/.ssh` private keys or host `GITHUB_TOKEN` into a VM.
  - **Optional `.env` transfer:** Present an unchecked **"Include `.env` files"** opt-in checkbox that copies `.env` files via `projects.writeFile` after clone, scrubbing `BRUNY_API_KEY` and `abx_*` values in memory/staging (never mutating local `.env` files in place) per ADR-0002.
- **Quick Folder Sync (`bruny push` / `pull`):**
  - Used for pushing local uncommitted edits or non-git artifacts into a VM (and pulling outputs back), matching `bruny-pool sync`.
  - Stage outgoing files into a temporary staging directory applying ADR-0002's unified default exclude list (`.git`, `node_modules`, `.env*`, `.envrc`, `*.key`, `*.pem`, `credentials.yml.enc`, `**/bruny/config.json`, `.DS_Store`), scan the exact staged tree for `abx_` (blocking the entire transfer if `abx_` appears in any staged file), and push from that staged copy so files cannot drift between scan and transfer.
  - Pull into a temporary directory too, and copy only regular files outside the default exclude list into the local folder: never symlinks, and never through a local symlink. Ask before replacing any local file, and write only what was asked about. Never delete local files.

## Consequences

- **Positive:** Eliminates silent stale-cache lies after out-of-band T3 Connect sessions; ensures idle WebSocket pings never prevent Idle Tunnel Teardown; gives T3 Code full Git workflows while keeping `bruny push` safe and secret-free.
- **Negative:** Users relying on unattended T3 cron automations on Paused VMs do not get automatic scheduled wakes in v1 (documented clearly in UI/README).
