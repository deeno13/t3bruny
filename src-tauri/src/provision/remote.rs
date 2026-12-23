//! `provision.sh`, run in a machine with `bruny exec --no-wake`.

use super::version::{Target, parse_cli};
use crate::bruny::{BrunyCli, Vm};
use crate::process;
use crate::store::Secret;
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

const SCRIPT: &str = include_str!("provision.sh");
/// Runs the script on standard input with nothing on its own, which its commands could consume.
const RUN: &str =
    r#"f=$(mktemp) && cat > "$f" && bash "$f" "$@" < /dev/null; s=$?; rm -f "$f"; exit $s"#;
const QUICK: Duration = Duration::from_secs(120);
/// Downloads, and waiting for a Starter Package to let go of apt.
const SLOW: Duration = Duration::from_secs(20 * 60);

pub struct RemoteT3<'a> {
    cli: &'a BrunyCli,
    vm: &'a Vm,
}

/// What a T3 server says of itself.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub environment_id: String,
    pub server_version: String,
}

pub struct Probe {
    /// The version of the `t3` command, which the server may be behind.
    cli_version: Option<String>,
    pub server: Option<Server>,
    /// Its threads; `None` if it did not say.
    shell: Option<Value>,
}

impl Probe {
    pub fn version(&self) -> Option<&str> {
        let running = self.server.as_ref().map(|s| s.server_version.as_str());
        running.or(self.cli_version.as_deref())
    }

    /// Whether a restart would cut something off: an Active T3 Turn, but also one waiting for the
    /// user, whose approvals T3 drops as it restarts. A server that does not say may well be busy.
    pub fn is_working(&self) -> bool {
        self.server.is_some() && self.shell.as_ref().is_none_or(has_open_turn)
    }

    /// Whether an Active T3 Turn runs; `None` if the server did not say.
    pub fn active_turn(&self) -> Option<bool> {
        self.shell.as_ref().and_then(active_turn)
    }
}

fn has_open_turn(shell: &Value) -> bool {
    let Some(threads) = shell["threads"].as_array() else {
        return true;
    };
    threads
        .iter()
        .any(|thread| has_open_run(thread) || has_background_work(thread))
}

/// Whether an Active T3 Turn runs, which one only waiting for the user is not; `None` if `shell`
/// does not list threads.
pub(crate) fn active_turn(shell: &Value) -> Option<bool> {
    let threads = shell["threads"].as_array()?;
    Some(threads.iter().any(|thread| {
        let request = &thread["pendingRuntimeRequest"];
        // An async question the run keeps working past is not blocking.
        let waits_on_user = !request.is_null() && request["blocking"] != false;
        has_background_work(thread) || (!waits_on_user && has_open_run(thread))
    }))
}

fn has_open_run(thread: &Value) -> bool {
    const OPEN: [&str; 5] = ["queued", "preparing", "starting", "running", "waiting"];
    let status = thread["status"].as_str().unwrap_or_default();
    !thread["activeRunId"].is_null()
        || !thread["activityRunStatus"].is_null()
        || OPEN.contains(&status)
}

fn has_background_work(thread: &Value) -> bool {
    // T3 watches pull requests for as long as they are open.
    let background = thread["pendingBackgroundTasks"].as_array();
    background.into_iter().flatten().any(|task| {
        let id = task["taskId"].as_str().unwrap_or_default();
        !id.starts_with("pull-request-watch:")
    })
}

impl<'a> RemoteT3<'a> {
    pub fn new(cli: &'a BrunyCli, vm: &'a Vm) -> Self {
        Self { cli, vm }
    }

    pub async fn probe(&self) -> Result<Probe> {
        let found = self.run(&["probe"], QUICK).await?;
        Ok(Probe {
            cli_version: found.get("cli").and_then(|printed| parse_cli(printed)),
            server: found
                .get("descriptor")
                .and_then(|json| serde_json::from_str(json).ok()),
            shell: found
                .get("shell")
                .and_then(|json| serde_json::from_str(json).ok()),
        })
    }

    /// Downloads a version next to the one that runs.
    pub async fn stage(&self, version: &str) -> Result<()> {
        self.run(&["stage", version], SLOW).await.map(drop)
    }

    pub async fn install(
        &self,
        target: &Target,
        may_restart: bool,
        allow_downgrade: bool,
    ) -> Result<()> {
        let version = match target {
            Target::Keep => "keep",
            Target::Latest => "latest",
            Target::Exactly(version) => version,
        };
        let flag = |on: bool| if on { "1" } else { "0" };
        let args = [
            "install",
            version,
            &self.vm.name,
            flag(may_restart),
            flag(allow_downgrade),
        ];
        self.run(&args, SLOW).await.map(drop)
    }

    /// Gives the server an id and token key of its own and forgets T3 Connect.
    pub async fn new_identity(&self) -> Result<Server> {
        let found = self.run(&["new-identity"], QUICK * 2).await?;
        let descriptor = found.get("descriptor").context("no T3 server answered")?;
        serde_json::from_str(descriptor).context("the T3 server's answer makes no sense")
    }

    pub async fn token(&self) -> Result<Secret> {
        let mut found = self.run(&["token"], QUICK).await?;
        let token = found.remove("token").filter(|t| !t.is_empty());
        Ok(Secret(token.context("T3 Code issued no token")?))
    }

    async fn run(&self, args: &[&str], timeout: Duration) -> Result<HashMap<String, String>> {
        let script = remote_command(args);
        let cmd = self
            .cli
            .background_command("exec", [self.vm.name.as_str(), "--", &script]);
        let printed = process::run(cmd, SCRIPT, timeout).await?;
        Ok(printed
            .lines()
            .filter_map(|line| line.strip_prefix("t3bruny:")?.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect())
    }
}

/// One line of shell code: `bruny exec` runs a single argument in the machine's login shell.
fn remote_command(args: &[&str]) -> String {
    let words = ["bash", "-c", RUN, "provision"];
    let words = words.iter().chain(args);
    let quoted: Vec<_> = words
        .map(|word| format!("'{}'", word.replace('\'', r"'\''")))
        .collect();
    quoted.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_script_keeps_to_the_guardrails() {
        let script = SCRIPT.to_lowercase();
        for never in ["abx_", "bruny_api_key", "watchdog", "docker", "bridge"] {
            assert!(!script.contains(never), "{never}");
        }
        assert!(SCRIPT.contains(r"T3CODE_HOST=127.0.0.1\nT3CODE_PORT=3773\n"));
        assert!(!SCRIPT.contains("0.0.0.0"));
        // It would sign out the machine a fork was made from.
        assert!(!SCRIPT.lines().any(|line| line.contains("\"$t3\" connect")));
    }

    #[test]
    fn a_turn_only_waiting_for_the_user_is_not_active() {
        let active = |thread: Value| active_turn(&json!({ "threads": [thread] }));
        let waiting = |request: Value| json!({ "status": "waiting", "activeRunId": "run-1", "pendingRuntimeRequest": request });
        assert_eq!(active(waiting(json!({ "kind": "command" }))), Some(false));
        assert_eq!(active(waiting(Value::Null)), Some(true));
        assert_eq!(active(waiting(json!({ "blocking": false }))), Some(true));
        let mut busy = waiting(json!({ "kind": "command" }));
        busy["pendingBackgroundTasks"] = json!([{ "taskId": "build" }]);
        assert_eq!(active(busy), Some(true));
        assert_eq!(active(json!({ "status": "idle" })), Some(false));
        assert_eq!(active_turn(&json!({ "error": "unauthorized" })), None);
    }

    #[test]
    fn any_open_turn_forbids_a_restart() {
        let idle = json!({ "id": "t", "status": "idle", "activeRunId": null });
        let busy = |thread: Value| has_open_turn(&json!({ "threads": [idle, thread] }));
        assert!(!busy(idle.clone()));
        assert!(!busy(
            json!({ "pendingBackgroundTasks": [{ "taskId": "pull-request-watch:1" }] })
        ));
        assert!(busy(json!({ "activeRunId": "run-1" })));
        assert!(busy(json!({ "status": "waiting" })));
        assert!(busy(json!({ "activityRunStatus": "running" })));
        assert!(busy(
            json!({ "pendingBackgroundTasks": [{ "taskId": "build" }] })
        ));
        assert!(has_open_turn(&json!({ "error": "unauthorized" })));
    }
}
