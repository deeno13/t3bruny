//! Optional in-VM Claude / Codex OAuth sign-in.
//!
//! Respects Bruny's saved dashboard agent logins and existing local CLI logins:
//! sign-in is only offered when neither is detected inside a running VM. When
//! started, the provider's CLI OAuth flow runs inside the VM with its localhost
//! callback port forwarded through a hardened app-owned SSH command (ADR-0003).
//! Credentials are created inside the VM and never copied to the host.

use super::{
    Cancelled, ConnectStatus, LoginGuard, LoginKind, LoginStep, ManagedChild, cancellable,
    check_approval_url, next_login_session_id, next_url, stop_remote_login,
};
use crate::app::App;
use crate::bruny::{BrunyCli, Vm};
use crate::process;
use crate::transport::ssh_tunnel::FORWARDING;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::net::TcpStream;
use url::Url;

const DETECT_TIMEOUT: Duration = Duration::from_secs(30);
const URL_TIMEOUT: Duration = Duration::from_secs(30);
const AUTHORIZE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const FORWARD_READY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentProvider {
    Claude,
    Codex,
}

impl AgentProvider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }

    fn login_kind(self) -> LoginKind {
        match self {
            Self::Claude => LoginKind::Claude,
            Self::Codex => LoginKind::Codex,
        }
    }

    fn login_command(self) -> &'static str {
        match self {
            Self::Claude => "claude auth login",
            Self::Codex => "codex login",
        }
    }
}

/// Where an active agent login inside the VM came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentLoginSource {
    /// Machine is Paused or has not been checked yet.
    Unknown,
    /// Bruny's saved dashboard agent login is active.
    Dashboard,
    /// An existing CLI login is active inside the VM.
    Cli,
    /// Checked while running: no saved dashboard or local CLI login detected.
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLoginStatus {
    pub provider: AgentProvider,
    pub source: AgentLoginSource,
    /// True only when checked while running and no dashboard or CLI login was found.
    pub needs_sign_in: bool,
}

impl AgentLoginStatus {
    fn from_source(provider: AgentProvider, source: AgentLoginSource) -> Self {
        Self {
            provider,
            source,
            needs_sign_in: source == AgentLoginSource::None,
        }
    }
}

pub(super) fn unknown_agents() -> Vec<AgentLoginStatus> {
    vec![
        AgentLoginStatus::from_source(AgentProvider::Claude, AgentLoginSource::Unknown),
        AgentLoginStatus::from_source(AgentProvider::Codex, AgentLoginSource::Unknown),
    ]
}

/// Parses `t3bruny:<claude|codex>=<dashboard|cli|none|unknown>` lines printed by `DETECT_SCRIPT`.
/// Never reads or returns credential values.
pub fn parse_detection_output(output: &str) -> Vec<AgentLoginStatus> {
    let mut claude = AgentLoginSource::Unknown;
    let mut codex = AgentLoginSource::Unknown;
    for line in output.lines() {
        let Some(rest) = line.trim().strip_prefix("t3bruny:") else {
            continue;
        };
        let Some((key, value)) = rest.split_once('=') else {
            continue;
        };
        let source = match value.trim() {
            "dashboard" => AgentLoginSource::Dashboard,
            "cli" => AgentLoginSource::Cli,
            "none" => AgentLoginSource::None,
            _ => AgentLoginSource::Unknown,
        };
        match key.trim() {
            "claude" => claude = source,
            "codex" => codex = source,
            _ => {}
        }
    }
    vec![
        AgentLoginStatus::from_source(AgentProvider::Claude, claude),
        AgentLoginStatus::from_source(AgentProvider::Codex, codex),
    ]
}

/// Extracts the local callback port from a `redirect_uri=http://localhost:<port>/...`
/// (or `127.0.0.1`) query parameter. Ports below 1024 are never a login's own.
pub fn callback_port(url: &str) -> Option<u16> {
    let url = Url::parse(url).ok()?;
    let redirect = url.query_pairs().find(|(k, _)| k == "redirect_uri")?.1;
    let redirect = Url::parse(&redirect).ok()?;
    let local = matches!(redirect.host_str()?, "localhost" | "127.0.0.1");
    (local && redirect.scheme() == "http").then_some(())?;
    redirect.port().filter(|port| *port >= 1024)
}

/// Builds the remote bash script that launches the provider's CLI OAuth login with a
/// `$BROWSER` shim so the approval URL prints cleanly on stdout without opening a browser
/// inside the VM. Records its PID under `/tmp/t3bruny-login-<session_id>` so host-side
/// cancellation can terminate the remote process even if `bruny exec` does not forward signals.
pub(super) fn login_script(provider: AgentProvider, session_id: &str) -> String {
    let login = provider.login_command();
    let script = format!(
        r#"d="/tmp/t3bruny-login-{session_id}"
cli=""
cleanup() {{ [ -n "$cli" ] && kill "$cli" 2>/dev/null || true; rm -rf "$d"; }}
trap cleanup EXIT HUP INT TERM
umask 077
mkdir -p "$d"
[ ! -e "$d/stopped" ] || exit 1
mkfifo "$d/url"
printf '#!/bin/sh\necho "$1" > "%s/url"\n' "$d" > "$d/browser"
chmod +x "$d/browser"
BROWSER="$d/browser" timeout -k 5 660 script -qfec '{login}' "$d/log" >/dev/null 2>&1 &
cli=$!
echo "$cli" > "$d/pid"
[ ! -e "$d/stopped" ] || exit 1
exec 3<>"$d/url"
url=""
while [ -z "$url" ]; do
  if read -r -t 1 -u 3 line; then url="$line"; break; fi
  kill -0 "$cli" 2>/dev/null || break
done
[ -n "$url" ] && printf '%s\n' "$url"
wait "$cli" || {{
  tail -n 5 "$d/log" 2>/dev/null | sed 's/\x1b\[[0-9;?]*[A-Za-z]//g; s/\r$//; s/.*\r//; /^Script \(started\|done\) on /d' >&2
  exit 1
}}"#
    );
    format!("bash -c '{}'", script.replace('\'', r"'\''"))
}

/// Checks for saved Bruny dashboard agent logins and existing local CLI logins without
/// printing any credentials or secret values.
const DETECT_SCRIPT: &str = r#"check_claude() {
  if [ -n "${ANTHROPIC_API_KEY:-}" ] || [ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]; then
    echo "t3bruny:claude=dashboard"
    return
  fi
  if [ -s "$HOME/.claude/.credentials.json" ]; then
    echo "t3bruny:claude=cli"
    return
  fi
  if command -v claude >/dev/null 2>&1; then
    out="$(claude auth status 2>/dev/null || true)"
    if printf '%s' "$out" | grep -qE '"loggedIn"[[:space:]]*:[[:space:]]*true'; then
      echo "t3bruny:claude=cli"
      return
    fi
  fi
  echo "t3bruny:claude=none"
}
check_codex() {
  if [ -n "${OPENAI_API_KEY:-}" ] || [ -n "${CODEX_API_KEY:-}" ]; then
    echo "t3bruny:codex=dashboard"
    return
  fi
  if [ -s "$HOME/.codex/auth.json" ]; then
    echo "t3bruny:codex=cli"
    return
  fi
  if command -v codex >/dev/null 2>&1 && codex login status >/dev/null 2>&1; then
    echo "t3bruny:codex=cli"
    return
  fi
  echo "t3bruny:codex=none"
}
check_claude
check_codex"#;

impl App {
    /// Checks agent logins on a running VM via `--no-wake` `bruny exec`.
    pub(super) async fn detect_agent_logins(
        &self,
        cli: &BrunyCli,
        vm: &Vm,
    ) -> Result<Vec<AgentLoginStatus>> {
        let cmd = cli.background_command("exec", [vm.name.as_str(), "--", DETECT_SCRIPT]);
        let output = process::run(cmd, "", DETECT_TIMEOUT).await?;
        Ok(parse_detection_output(&output))
    }

    /// Runs the optional in-VM Claude / Codex CLI OAuth sign-in flow with local callback
    /// port forwarding over a hardened app-owned SSH tunnel.
    pub async fn start_agent_sign_in(
        &self,
        vm_id: &str,
        provider: AgentProvider,
    ) -> Result<ConnectStatus> {
        let _record = self
            .store
            .read(|state| state.machines.get(vm_id).cloned())
            .context("T3 Code is not enabled on this Machine")?;
        let cancel = self.connect.begin(vm_id, provider.login_kind())?;
        let _guard = LoginGuard {
            app: self,
            vm_id: vm_id.to_owned(),
        };
        self.emit("connect", &self.connect_snapshot(vm_id));

        let client = self.signed_in().await?;
        let cli = self.cli().await.context("The bruny CLI is not installed")?;
        let vm = self.ensure_vm_running_for_login(&client, vm_id).await?;
        if cancel.is_cancelled() {
            return Err(Cancelled.into());
        }

        self.set_login_step(vm_id, LoginStep::Starting, None);

        // Respect saved Bruny dashboard or existing local CLI logins.
        if let Ok(statuses) = self.detect_agent_logins(&cli, &vm).await {
            let already_signed_in = statuses
                .iter()
                .find(|s| s.provider == provider)
                .is_some_and(|s| {
                    matches!(
                        s.source,
                        AgentLoginSource::Dashboard | AgentLoginSource::Cli
                    )
                });
            self.connect.set_agents(vm_id, statuses);
            if already_signed_in {
                drop(_guard);
                return Ok(self.connect_snapshot(vm_id));
            }
        }
        if cancel.is_cancelled() {
            return Err(Cancelled.into());
        }

        let session_id = next_login_session_id();
        let script = login_script(provider, &session_id);
        let cmd = cli.background_command("exec", [vm.name.as_str(), "--", &script]);
        let mut child = ManagedChild::spawn(cmd)?;
        let result = cancellable(&cancel, async {
            let name = provider.name();
            let url = tokio::time::timeout(URL_TIMEOUT, next_url(&mut child.lines))
                .await
                .map_err(|_| anyhow!("the {name} login did not start on the Machine"))?;
            let Some(url) = url else {
                child
                    .wait()
                    .await
                    .with_context(|| format!("the {name} login failed"))?;
                bail!("the {name} login ended without a sign-in page");
            };
            let url = check_approval_url(provider.login_kind(), &url)?;
            let port = callback_port(&url)
                .ok_or_else(|| anyhow!("the {name} login has no local callback port"))?;
            // It would pass for the forward and receive the login's callback.
            ensure!(
                TcpStream::connect(("localhost", port)).await.is_err(),
                "port {port}, which the {name} login needs, is already in use on this computer; \
                 finish or cancel any other {name} sign-in, then try again"
            );

            // Forward host 127.0.0.1:<port> -> VM 127.0.0.1:<port> with hardened SSH flags.
            let forward_cmd = self.transport.forward_command(&cli, &vm, port, port);
            let mut forward = ManagedChild::spawn(forward_cmd)?;
            let ready = wait_for_forward(&mut forward).await;
            if let Err(e) = ready {
                forward.stop().await;
                return Err(e)
                    .with_context(|| format!("forwarding port {port} for the {name} login"));
            }

            self.open_approval_url(vm_id, &url).await;
            let waited = tokio::time::timeout(AUTHORIZE_TIMEOUT, child.wait())
                .await
                .map_err(|_| anyhow!("the {name} sign-in was not finished in the browser"))
                .and_then(|res| res.with_context(|| format!("the {name} login failed")));
            forward.stop().await;
            waited
        })
        .await;

        if let Err(e) = result {
            child.stop().await;
            stop_remote_login(&cli, &vm, &session_id).await;
            return Err(e);
        }
        child.stop().await;

        self.set_login_step(vm_id, LoginStep::Finishing, None);
        if let Ok(statuses) = self.detect_agent_logins(&cli, &vm).await {
            self.connect.set_agents(vm_id, statuses);
        } else {
            let mut current = self.connect.cached_agents(vm_id);
            if let Some(entry) = current.iter_mut().find(|s| s.provider == provider) {
                entry.source = AgentLoginSource::Cli;
                entry.needs_sign_in = false;
            }
            self.connect.set_agents(vm_id, current);
        }
        drop(_guard);
        Ok(self.connect_snapshot(vm_id))
    }
}

/// Waits until `ssh` says it listens, and is still there to do so.
async fn wait_for_forward(forward: &mut ManagedChild) -> Result<()> {
    let opened = async {
        while let Some(line) = forward.lines.recv().await {
            if line != FORWARDING {
                continue;
            }
            if let Some(child) = forward.child.as_mut()
                && child.try_wait()?.is_none()
            {
                return Ok(());
            }
            break;
        }
        forward.wait().await?;
        bail!("ssh callback forward exited early")
    };
    match tokio::time::timeout(FORWARD_READY_TIMEOUT, opened).await {
        Ok(opened) => opened,
        Err(_) => bail!(
            "ssh callback forward did not open within {}s",
            FORWARD_READY_TIMEOUT.as_secs()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_local_callback_ports() {
        let claude = "https://claude.com/cai/oauth/authorize?code=true&redirect_uri=http%3A%2F%2Flocalhost%3A43327%2Fcallback&state=x";
        let codex = "https://auth.openai.com/oauth/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A1455%2Fauth%2Fcallback";
        let manual = "https://claude.com/cai/oauth/authorize?redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback";
        assert_eq!(callback_port(claude), Some(43327));
        assert_eq!(callback_port(codex), Some(1455));
        assert_eq!(callback_port(manual), None);
        assert_eq!(callback_port("not-a-url"), None);
        for refused in [
            "https://localhost:43327/callback",
            "http://localhost:631/callback",
            "http://localhost/callback",
            "http://192.168.1.2:43327/callback",
        ] {
            let redirect = urlencoding::encode(refused);
            let url = format!("https://claude.com/cai/oauth/authorize?redirect_uri={redirect}");
            assert_eq!(callback_port(&url), None, "{refused}");
        }
    }

    #[test]
    fn parses_saved_dashboard_and_cli_detection_output() {
        let statuses =
            parse_detection_output("noise line\nt3bruny:claude=dashboard\nt3bruny:codex=none\n");
        assert_eq!(
            statuses,
            vec![
                AgentLoginStatus {
                    provider: AgentProvider::Claude,
                    source: AgentLoginSource::Dashboard,
                    needs_sign_in: false,
                },
                AgentLoginStatus {
                    provider: AgentProvider::Codex,
                    source: AgentLoginSource::None,
                    needs_sign_in: true,
                },
            ]
        );

        let cli = parse_detection_output("t3bruny:claude=cli\nt3bruny:codex=dashboard\n");
        assert!(!cli[0].needs_sign_in);
        assert_eq!(cli[0].source, AgentLoginSource::Cli);
        assert!(!cli[1].needs_sign_in);
        assert_eq!(cli[1].source, AgentLoginSource::Dashboard);

        let empty = parse_detection_output("");
        assert!(
            empty
                .iter()
                .all(|s| s.source == AgentLoginSource::Unknown && !s.needs_sign_in)
        );
    }

    #[test]
    fn agent_scripts_contain_no_bruny_credentials() {
        for script in [
            DETECT_SCRIPT.to_owned(),
            login_script(AgentProvider::Claude, "test-1"),
            login_script(AgentProvider::Codex, "test-2"),
        ] {
            let lower = script.to_lowercase();
            assert!(!lower.contains("abx_"));
            assert!(!lower.contains("bruny_api_key"));
        }
    }
}
