# Self-Hosted CI Runners

`t3bruny` runs GitHub Actions on three self-hosted runners to avoid GitHub-hosted minute limits:

- **Agent37 Linux runner (`[self-hosted, linux, x64, agent37]`)**: Shares the `frontend` job with the PC runner (and has Rust 1.98 + Tauri Linux libs pre-installed if needed). Configured with `auto_sleep: true` (`idle_timeout_seconds: 900`) and woken on demand by a GitHub `workflow_job` webhook pointing at its Agent37 public port (`8080`).
- **Windows PC runner (`[self-hosted, linux, x64, local-pc]`)**: Shares the `frontend` job; whichever Linux runner is free takes it. It's a systemd service in WSL Ubuntu, with Node and Bun at the versions in the `Dockerfile`. It runs as its own `gha-t3bruny` user and can't reach home folders or Windows drives. It has no Rust or Tauri libraries, so a Linux job that needs them must ask for `agent37`.
- **Local macOS runner (`[self-hosted, macOS, ARM64]`)**: Runs the `rust` job and builds releases natively on Apple Silicon via `~/actions-runner` (`svc.sh` LaunchAgent).

## Rebuilding the Agent37 Template

From a host with `AGENT37_API_KEY` configured:

```bash
npx -y agent37 templates build ci/agent37-runner \
  --name t3bruny-gh-runner \
  --default-port 8080
```

## Provisioning a Fresh Agent37 Runner

1. Mint a short-lived GitHub runner registration token:
   ```bash
   RUNNER_TOKEN=$(gh api -X POST repos/deeno13/t3bruny/actions/runners/registration-token -q .token)
   WEBHOOK_SECRET=$(openssl rand -hex 32)
   ```
2. Create an auto-sleeping instance from `t3bruny-gh-runner` with a public port on `8080`:
   ```bash
   curl -sS -X POST https://api.agent37.com/v1/instances \
     -H "Authorization: Bearer $AGENT37_API_KEY" \
     -H "Content-Type: application/json" \
     -d "{
       \"template\": \"t3bruny-gh-runner\",
       \"region\": \"us\",
       \"resources\": {\"cpu\": 2, \"memory\": 4, \"disk\": 8},
       \"auto_sleep\": true,
       \"idle_timeout_seconds\": 900,
       \"auto_wake\": true,
       \"public_ports\": [{\"port\": 8080, \"prefix\": \"gh-wake\", \"label\": \"GitHub Actions wake\"}],
       \"env\": {
         \"RUNNER_REPO_URL\": \"https://github.com/deeno13/t3bruny\",
         \"RUNNER_TOKEN\": \"$RUNNER_TOKEN\",
         \"RUNNER_NAME\": \"agent37-t3bruny\",
         \"RUNNER_LABELS\": \"agent37\",
         \"WEBHOOK_SECRET\": \"$WEBHOOK_SECRET\"
       }
     }"
   ```
3. Register the returned public port URL as a `workflow_job` repository webhook on `deeno13/t3bruny` using `WEBHOOK_SECRET`.
4. After the runner registers (`.runner` persisted on `/home/node`), clear `RUNNER_TOKEN` from the instance's `env` via `PATCH /v1/instances/{id}` (optional; the registration token expires after 1 hour regardless).
