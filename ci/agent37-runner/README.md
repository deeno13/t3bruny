# Legacy Agent37 runner template

While this repository is private, trusted CI jobs use the Agent37 Linux runner for the frontend and the local Mac for Rust and release builds. Fork pull requests and all jobs on a public repository use GitHub-hosted runners.

Before making the project public, follow the [release checklist](../../docs/release-checklist.md). Never register a self-hosted runner or wake webhook on a public project.

The examples below require a separate private repository. Replace OWNER/PRIVATE-REPO with its name.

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
   RUNNER_TOKEN=$(gh api -X POST repos/OWNER/PRIVATE-REPO/actions/runners/registration-token -q .token)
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
         \"RUNNER_REPO_URL\": \"https://github.com/OWNER/PRIVATE-REPO\",
         \"RUNNER_TOKEN\": \"$RUNNER_TOKEN\",
         \"RUNNER_NAME\": \"agent37-t3bruny\",
         \"RUNNER_LABELS\": \"agent37\",
         \"WEBHOOK_SECRET\": \"$WEBHOOK_SECRET\"
       }
     }"
   ```
3. Register the returned public port URL as a `workflow_job` repository webhook on `OWNER/PRIVATE-REPO` using `WEBHOOK_SECRET`.
4. After the runner registers (`.runner` persisted on `/home/node`), clear `RUNNER_TOKEN` from the instance's `env` via `PATCH /v1/instances/{id}` (optional; the registration token expires after 1 hour regardless).
