#!/usr/bin/env bash
# /home/node is Agent37's persistent volume, so runner registration survives sleep/restart.
set -euo pipefail

export HOME=/home/node
RUNNER_DIR="$HOME/actions-runner"
token="${RUNNER_TOKEN:-}"
unset RUNNER_TOKEN

python3 /usr/local/bin/wake.py &

if [ ! -f "$RUNNER_DIR/.runner" ]; then
  if [ -z "$token" ] || [ -z "${RUNNER_REPO_URL:-}" ]; then
    echo "Runner not configured yet; waiting for RUNNER_TOKEN/RUNNER_REPO_URL or manual config." >&2
    exec sleep infinity
  fi
  mkdir -p "$RUNNER_DIR"
  cp -a /opt/actions-runner/. "$RUNNER_DIR/"
  cd "$RUNNER_DIR"
  ./config.sh --unattended --replace \
    --url "$RUNNER_REPO_URL" \
    --token "$token" \
    --name "${RUNNER_NAME:-agent37-t3bruny}" \
    --labels "${RUNNER_LABELS:-agent37}" \
    --work _work
fi

cd "$RUNNER_DIR"
exec ./run.sh
