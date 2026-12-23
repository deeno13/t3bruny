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
- **Staleness detection & UX:** Record `last_captured_at` per T3-Managed Machine. Mark the local cache as **potentially stale** when either (a) `GET /v1/events` shows VM lifecycle activity (`resume`/`pause`) after `last_captured_at`, or (b) `connect == true` (T3 Connect enabled) and the tunnel has been closed. Never force-wake a Paused machine merely to browse; instead render a subtle **"Cached · may be stale"** indicator with a 1-click **Wake & Refresh** action. Any live turn or explicit refresh reconnects and replaces the cached snapshot atomically.
- **Scheduled T3 automations (v1 scope):** Without an in-VM watchdog, **automatic waking of Paused machines for scheduled T3 automations is out of scope for v1**. Users who need unattended scheduled/webhook turns while away should enable T3 Connect (`holdWebhooksWhileOffline: true`) or keep the machine awake via **Stay Awake**.

### 2. Two Distinct Project Sync Flows

- **Add Project to T3-Managed Machine (Git-backed clone):**
  - Inspect the local repository's `origin` remote URL and active branch, then run `git clone` inside the VM under `~/work/<project>` so `.git`, branches, commits, and PRs work natively in T3 Code.
  - **Private repo authentication:** Rely on the VM's own GitHub auth (Bruny's dashboard/agent auth or a guided `gh auth login` inside the VM). Never silently copy host `~/.ssh` private keys or host `GITHUB_TOKEN` into a VM.
  - **Optional `.env` transfer:** Present an unchecked **"Include `.env` files"** opt-in checkbox that runs after clone, scrubbing `BRUNY_API_KEY` and `abx_*` values per ADR-0002.
- **Quick Folder Sync (`bruny push` / `pull`):**
  - Used for pushing local uncommitted edits or non-git artifacts into a VM (and pulling outputs back), matching `bruny-pool sync`.
  - Applies ADR-0002's default exclude list (`.git`, `node_modules`, `.env*`, `.envrc`, `*.key`, `*.pem`, `credentials.yml.enc`, `**/bruny/config.json`, `.DS_Store`) and blocks the entire transfer if the pre-transfer scanner finds `abx_` in any outgoing file.

## Consequences

- **Positive:** Eliminates silent stale-cache lies after out-of-band T3 Connect sessions; ensures idle WebSocket pings never prevent Idle Tunnel Teardown; gives T3 Code full Git workflows while keeping `bruny push` safe and secret-free.
- **Negative:** Users relying on unattended T3 cron automations on Paused VMs do not get automatic scheduled wakes in v1 (documented clearly in UI/README).
