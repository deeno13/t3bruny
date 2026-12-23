#!/usr/bin/env bash
# Sets up T3 Code's server in a Bruny machine (Debian 13), as the machine's user. Adapted from
# t3boat (see NOTICE). Every mode can be run again:
#   probe                                          what is there now; changes nothing
#   stage <version>                                download a version without switching to it
#   install <version|latest|keep> <name> <may-restart:0|1> <allow-downgrade:0|1>
#   new-identity                                   stop being the machine this one was forked from
#   token                                          let t3bruny in
# Findings are printed as `t3bruny:<key>=<value>` lines, apart from whatever a login shell prints.
# No Bruny credential ever comes here: agents find the logins Bruny put in the machine by themselves.
set -euo pipefail
umask 077

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
origin=http://127.0.0.1:3773
userdata="$HOME/.t3/userdata"
staged="$HOME/.t3bruny/staged"
t3="$HOME/.local/bin/t3"
[ -x "$t3" ] || t3="$(command -v t3 || echo "$t3")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

report() { printf 't3bruny:%s=%s\n' "$1" "$2"; }

fail() {
  echo "$1" >&2
  [ ! -s "$work/log" ] || tail -n 20 "$work/log" >&2
  exit 1
}

# On a new machine its Starter Package may be installing with apt at the same time: wait for its
# lock, and try again where apt does not wait.
ensure_tools() {
  for _ in $(seq 1 20); do
    if command -v curl && command -v tar; then return; fi
    if ! sudo apt-get -o DPkg::Lock::Timeout=120 update ||
      ! sudo DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=120 install -y ca-certificates curl tar; then
      sleep 10
    fi
  done >"$work/log" 2>&1
  fail "curl could not be installed"
}

# download <version, or empty for the latest> <folder for the t3 command>
download() {
  ensure_tools
  for _ in 1 2 3; do
    if curl -fsSL https://t3.codes/install.sh -o "$work/install.sh" 2>"$work/log" &&
      T3CODE_VERSION="$1" T3CODE_INSTALL_BIN_DIR="$2" sh "$work/install.sh" >"$work/log" 2>&1; then
      return
    fi
    sleep 5
  done
  fail "T3 Code could not be installed"
}

descriptor() { curl -sf -m 10 "$origin/.well-known/t3/environment"; }

service_is_active() { systemctl --user is-active --quiet t3code.service; }

# Whether anything but this machine itself could connect to the server.
is_exposed() { ss -Hltn 'sport = :3773' | awk '{ print $4 }' | grep -qv '^127\.0\.0\.1:'; }

wait_until_ready() {
  for _ in $(seq 1 120); do
    if service_is_active && descriptor >"$work/descriptor"; then
      ! is_exposed || fail "T3 Code's server is open to other machines"
      report descriptor "$(cat "$work/descriptor")"
      return
    fi
    sleep 0.5
  done
  tail -n 20 "$userdata/logs/boot-service.log" >"$work/log" 2>/dev/null || true
  fail "T3 Code's server did not start"
}

case "$1" in
probe)
  report cli "$("$t3" --version 2>/dev/null || true)"
  if descriptor >"$work/descriptor"; then
    report descriptor "$(cat "$work/descriptor")"
    token="$("$t3" auth session issue --token-only --ttl 5m --label t3bruny-probe --scope orchestration:read 2>/dev/null || true)"
    # Read from standard input, so that the token is in no command line.
    report shell "$(printf 'header = "Authorization: Bearer %s"\n' "$token" |
      curl -sf -m 20 -K - -H 'x-t3-orchestration-protocol: 2' "$origin/api/orchestration/shell" || true)"
  fi
  ;;

stage)
  # With a command of its own: T3 removes versions that none points at.
  download "$2" "$staged"
  ;;

install)
  version="$2" name="$3" may_restart="$4" allow_downgrade="$5"

  # T3's own settings for its service, with the lines that decide where it listens replaced.
  env_file="$HOME/.t3/service.env"
  mkdir -p "$HOME/.t3"
  {
    grep -vE '^[[:space:]]*(export[[:space:]]+)?T3CODE_(HOST|PORT|LAN)[[:space:]]*=' "$env_file" 2>/dev/null || true
    printf 'T3CODE_HOST=127.0.0.1\nT3CODE_PORT=3773\nT3CODE_LAN=false\n'
  } >"$work/service.env"
  restart=0
  if ! cmp -s "$work/service.env" "$env_file" || ! service_is_active || is_exposed; then restart=1; fi

  if [ "$may_restart" = 0 ]; then
    [ "$restart" = 0 ] || fail "An agent is working on this Machine. Try again once it finishes."
  else
    if [ "$version" != keep ]; then
      [ "$version" != latest ] || version=""
      download "$version" "$HOME/.local/bin"
      t3="$HOME/.local/bin/t3"
      restart=1
    fi
    rm -rf "$staged"
    cat "$work/service.env" >"$env_file"
  fi

  # The name T3 Code shows for the machine; T3 reads it as it starts.
  label="PRETTY_HOSTNAME=\"$name\""
  if ! grep -qxF "$label" /etc/machine-info 2>/dev/null; then
    {
      grep -v '^PRETTY_HOSTNAME=' /etc/machine-info 2>/dev/null || true
      echo "$label"
    } >"$work/machine-info"
    sudo install -m 644 "$work/machine-info" /etc/machine-info
    restart=1
  fi

  if [ "$may_restart" = 1 ]; then
    downgrade=""
    [ "$allow_downgrade" = 0 ] || downgrade=--allow-downgrade
    "$t3" service install $downgrade >"$work/log" 2>&1 || fail "T3 Code's service could not be installed"
    systemctl --user daemon-reload
    [ "$restart" = 0 ] || systemctl --user restart t3code.service
  fi
  wait_until_ready
  ;;

new-identity)
  systemctl --user stop t3code.service
  # T3 makes the id and the key its tokens are signed with anew as it starts, which ends every
  # token copied along. T3 Connect is only forgotten here: `t3 connect logout` would sign the
  # original machine out, whose credentials these are.
  rm -f "$userdata/environment-id" "$userdata/environment-id.recovery" \
    "$userdata/secrets/server-signing-key.bin" "$userdata"/secrets/cloud-*.bin
  systemctl --user start t3code.service
  wait_until_ready
  ;;

token)
  report token "$("$t3" auth session issue --token-only --ttl 3650d --label t3bruny)"
  ;;
esac
