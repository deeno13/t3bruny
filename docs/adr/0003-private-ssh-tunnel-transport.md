# ADR-0003: Private SSH Tunnel Transport for the Sleep-Aware T3 Proxy

- **Status:** Accepted
- **Date:** 2026-12-23

## Context

Each T3-Managed Machine runs `t3code.service` bound to `127.0.0.1:3773` inside the VM. `t3bruny` needs a reliable upstream transport from the host's localhost Sleep-Aware Proxy to that daemon without:

- exposing the T3 daemon on a public internet URL,
- consuming any of a VM's 10 `bruny host` Port Links or requiring `_bruny_link` cookie/Origin/Location rewriting,
- accidentally waking a Paused VM during background checks or reconnects,
- keeping an SSH connection alive indefinitely and blocking Bruny's Native Idle Pause, or
- silently mutating the user's `~/.ssh/config`.

Static inspection of `bruny 0.6.8` confirmed that `bruny ssh <machine> --stdio --no-wake --path auto` is natively supported (`--no-wake` refuses to resume a paused VM; `--path auto` uses direct P2P when available with relay fallback). However, `bruny ssh-config` enables OpenSSH `ControlPersist 1m` by default and edits `~/.ssh/config`.

## Decision

1. **Abstract upstream connectivity behind a Rust `Transport` trait** so alternative transports (such as `bruny host` cookie-proxying for environments where SSH is blocked) can be added later without changing the Sleep-Aware Proxy.
2. **Default implementation: Private SSH Tunnel (`ssh -N -L`) with app-owned SSH identity:**
   - Generate and store an **app-owned Ed25519 keypair** (`<app_data>/ssh/id_ed25519`, `0600`) and an **app-owned `known_hosts` file** (`<app_data>/ssh/known_hosts`).
   - During provisioning or adoption (`Enable T3 Code`), install the app's public key into the VM's `~/.ssh/authorized_keys` and record the VM's verified host key(s) into `<app_data>/ssh/known_hosts`.
   - Spawn OpenSSH forwarding `127.0.0.1:<ephemeral-upstream-port>:127.0.0.1:3773` with:
     - `-F /dev/null` (so host `~/.ssh/config` cannot inject `SendEnv`—which could leak `BRUNY_API_KEY`—or extra forwards)
     - `-o BatchMode=yes -o ExitOnForwardFailure=yes`
     - `-i <app_data>/ssh/id_ed25519 -o IdentitiesOnly=yes`
     - `-o HostKeyAlias=t3bruny-<vm-id>`
     - `-o UserKnownHostsFile="<app_data>/ssh/known_hosts"` (embedded quotes so spaces such as `Application Support` are not split by OpenSSH) `-o StrictHostKeyChecking=yes` (**`StrictHostKeyChecking=no` is strictly forbidden**)
     - `-o ProxyCommand="\"<abs-bruny-path>\" ssh <machine> --stdio --no-wake --path auto"` (absolute resolved `bruny` path, because GUI apps do not inherit shell `PATH`)
     - `-o ControlMaster=no -o ControlPath=none`
     - `-o PermitLocalCommand=yes -o LocalCommand="echo forwarding"` (`ssh` runs it only once it is let into the VM and holds the local port, so the tunnel counts as open from then; a port that merely answers may belong to another program)
   - Never mutate `~/.ssh/config` for managed T3 tunnels. Reserve `bruny ssh-config` strictly for user-triggered **"Open in Cursor / VS Code"** (requesting consent once before allowing `bruny ssh-config` to add `Include ~/.bruny/ssh_config`).
3. **Strict non-waking background policy:** Always verify VM state via Bruny REST (`GET /v1/vms/{id}`) before opening a tunnel, and pass `--no-wake` to **every background `bruny ssh`, `exec`, `push`, and `pull`** command. Wake a paused VM only on explicit user/agent demand via `POST /v1/vms/{id}/actions` (`{"action":"resume"}`).
4. **Idle Tunnel Teardown:** Track Active T3 Turns and non-heartbeat live proxy mutations inside the Sleep-Aware Proxy (open idle WebSockets and ping/pong heartbeats do **not** count as live traffic; see ADR-0006). After `3 minutes` (configurable) with no Active T3 Turn and no live mutations, run a final **Capture** and terminate the tunnel process immediately. Because `ControlMaster=no` is set, the SSH session closes right away without a 60-second `ControlPersist` linger, allowing Bruny's Native Idle Pause to trigger cleanly.
5. **Reserve `bruny host` for Port Links and T3 Connect for mobile/web:** `bruny host` remains dedicated to user-requested preview ports, and phone/browser access uses T3 Code's own outbound-dialed T3 Connect (`t3 connect login` + `t3 up --connect`).
6. **Provisioning guardrail:** Debian 13 `provision.sh` installs `t3code.service` as a user `systemd` unit, respects Bruny's saved dashboard agent logins (with optional in-VM Claude/Codex OAuth sign-in), and never alters or adds host-IPv4 Docker bridges (preserving `inhibit_ipv4=true` so VM resumes never stall).

## Consequences

- **Positive:** Zero public T3 attack surface; zero mutation of `~/.ssh/config`; strict host-key verification; low-latency direct P2P streaming when available; designed to be non-waking and cleanly tear down on idle, pending live validation.
- **Negative:** Requires OpenSSH on the host (standard on macOS/Linux and modern Windows; Windows falls back through `wsl.exe` when `bruny` lives in WSL) and key rotation/re-pinning if a VM is restored to a snapshot taken before key installation.
- **Verification plan:** Validate live `ssh -N -L` startup, app-owned key/host-key auth, `--no-wake` rejection on a Paused VM, and immediate teardown in the first tracer-bullet transport ticket.
