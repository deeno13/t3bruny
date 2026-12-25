# Glossary

Canonical vocabulary for `t3bruny`. Use these exact terms in code, UI copy, specs, issues, and tests; avoid the listed aliases.

## Machines & Fleet

- **Machine (or VM):** Any Bruny cloud virtual machine returned by `GET /v1/vms` (e.g., `worker-01`, `calm-otter`). Prefer **Machine** in UI copy and **VM** in Bruny REST/CLI internals. Avoid calling it a "container" or "boat".
- **T3-Managed Machine:** A Bruny machine provisioned with the T3 Code server (`t3code.service` on `127.0.0.1:3773`) and paired with a dedicated localhost proxy port in `t3bruny`.
- **Plain VM:** An existing Bruny machine on the user's account that is not paired with T3 Code yet. Displayed in the unified fleet list with full Bruny controls and a 1-click **Enable T3 Code** adoption flow.
- **Enable T3 Code (Adoption):** Provisioning `t3code.service` onto an existing Plain VM and pairing it with a local proxy port without recreating the VM or altering its existing `idle_pause_minutes` / `auto_wake` settings.
- **Starter Package:** Bruny's first-boot software bundle (`default`, `laravel`, `typescript`, `java`, `motion`, `marketing`) selected at machine creation.
- **Delete Lock:** Bruny's server-side protection (`PATCH /v1/vms/{id} { locked: true }`) that blocks deletion across CLI, API, and dashboard until explicitly unlocked.

## Power States & Idle Lifecycle

- **Paused (`stopped/stopped`):** Bruny's frozen state where both RAM and disk are preserved indefinitely at $0/s compute cost. Use **Pause** and **Wake** as the canonical UI verbs (`resume` is the underlying Bruny API/CLI action name). Avoid "destroyed", "hibernated", or "snapshotted-to-sleep".
- **Active T3 Turn:** An actively executing agent turn (or running background command/subagent work) observed by the Sleep-Aware Proxy (or reported by a `--no-wake` T3 probe) on a T3-Managed Machine. Turns paused strictly waiting on a user approval or blocking question prompt with no background work running do **not** count as active, preventing runaway billing while AFK. Prevents Idle Tunnel Teardown and Idle Nudges.
- **Capture:** Recording the current T3 thread list, transcripts, and shell state into `t3bruny`'s local cache so cached conversations remain browsable while the machine is Paused or disconnected. Triggered passively on live streams and explicitly before Idle Tunnel Teardown or host-initiated Pause.
- **Idle Tunnel Teardown:** Closing `t3bruny`'s local `ssh -L` tunnel process after a grace period (default `3m`) with no Active T3 Turn and no non-heartbeat live proxy mutations, so SSH keepalives do not block Bruny's Native Idle Pause.
- **Native Idle Pause:** Bruny's server-side auto-pause (`idle_pause_minutes`, `10–60m`) available on Work/Company plans, configured via `bruny set --idle` or `PATCH /v1/vms/{id}`.
- **Idle Nudge:** Host-side desktop notification fired on Trial (or unknown) plans when a running machine—T3-Managed or Plain VM—has low recent CPU metrics, no Active T3 Turn (verified via a short `--no-wake` probe for T3-Managed Machines), no active Worker Pool Lease, and no Stay Awake override for the configured threshold (default `15m`). Offers a manual 1-click **Pause** or **Snooze 30m** action—never pauses automatically without user action.
- **Stay Awake:** Temporary per-machine override (`30m` / `1h` / `2h`). On Trial, suppresses Idle Nudges; on Work/Company plans, temporarily sets `idle_pause_minutes` to `never` and restores the previous value when the timer expires (or when the Mac sleeps / on app exit / next-launch crash recovery).

## Proxy, Transport & Exposure

- **Sleep-Aware Proxy:** Localhost HTTP/WebSocket server (`127.0.0.1:<port>`) per T3-Managed Machine that serves cached T3 shell assets and thread history while the machine is Paused or its tunnel is closed, wakes the machine on demand, and queues live turns across wake transitions.
- **Transport:** Rust trait abstracting how the Sleep-Aware Proxy connects to `127.0.0.1:3773` inside a running VM. Default implementation is **Private SSH Tunnel** (`ssh -N -L` over `bruny ssh <vm> --stdio --no-wake --path auto` with an app-owned keypair, app-owned `known_hosts`, and `-o ControlMaster=no -o ControlPath=none`).
- **Port Link:** A Bruny-hosted public HTTPS/WebSocket endpoint created via `bruny host <vm> <port>` (`https://*.bruny.link?_token=...`), token-protected by default and optionally switched to public or renamed (paid plans). Used for user app previews, **not** the default T3 daemon transport.
- **T3 Connect:** T3 Code's own outbound-dialed relay (`t3 connect login` + `t3 up --connect`) enabling phone/browser access independent of local SSH tunnels or Port Links.

## Snapshots & Forking

- **Snapshot:** A Bruny point-in-time capture of a running machine's disk and memory (`bruny snapshot`), used as a rollback checkpoint or instant-fork template (e.g., `dev-golden`).
- **Instant Fork:** Creating one or more new machines directly from a Snapshot or running machine (`bruny fork` / `bruny create --from`), inheriting its region, size, and disk/memory state.
- **Time-Travel Restore:** Rolling a machine back to an earlier Snapshot (`bruny restore`), preserving its name, ID, and Port Links. Running machines automatically create a 7-day undo snapshot first unless `--no-undo` is passed; **Paused machines are NOT saved first**, making restore irreversible on a Paused machine.

## Opt-In Worker Pool (`bruny-pool` Interop)

- **Worker Pool:** Optional `t3bruny` plugin (disabled by default; auto-detected when `bruny-pool` is on `PATH`) for coordinating shared sleeping Bruny machines across multiple devices.
- **Worker:** A persistent Bruny machine managed by the Worker Pool (e.g., `worker-01`, `worker-02`).
- **Lease (or Lock):** An atomic directory lock (`~/.cache/bruny-pool/locks/<worker>.lock/lease.json`) on the configured SSH lock host (or local fallback) recording `worker`, `owner`, `host`, `label`, `acquired_at`, and `expires_at` (integer Unix epoch seconds, default 2h TTL).
- **Release:** Pausing a persistent Worker and verifying `stopped/stopped` (or deleting a `t3bruny`-tracked Burst Fork when the caller owns its Lease), then removing its Lease.
- **Force Unlock:** Clearing another host's or stuck process's Lease without pausing or deleting the underlying machine. Always requires explicit desktop confirmation.
- **Burst Fork:** A disposable machine (`burst-<stamp>`) forked from the configured golden snapshot when all persistent Workers are leased; deleted on Release only when tracked by `t3bruny` and owned by the releasing caller (otherwise requires confirmation).
