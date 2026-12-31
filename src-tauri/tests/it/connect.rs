//! Integration tests for T3 Connect enable/disable, staleness flagging,
//! cancellable headless & OAuth login flows, hardened SSH callback forwarding,
//! and Bruny saved dashboard agent login detection.

use crate::support::{KEY, MockBruny, fake_executable, until, vm};
use async_trait::async_trait;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::DateTime;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::app::App;
use t3bruny_lib::bruny::AuthEnv;
use t3bruny_lib::clock::FakeClock;
use t3bruny_lib::connect::{AgentLoginSource, AgentProvider, Cancelled, ConnectStatus};
use t3bruny_lib::contracts::NoPoolLeaseGuard;
use t3bruny_lib::contracts::Transport;
use t3bruny_lib::launchers::{LaunchSpec, LauncherError, LauncherRunner};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::proxy::staleness::is_stale;

const VM: &str = "vm-1";
const NAME: &str = "calm-otter";
const UPSTREAM_TOKEN: &str = "t3-upstream-secret";

#[derive(Default)]
struct Opened(Mutex<Vec<String>>);

#[async_trait]
impl LauncherRunner for Opened {
    async fn spawn(&self, _spec: LaunchSpec) -> Result<(), LauncherError> {
        Ok(())
    }

    async fn open_url(&self, url: &str) -> Result<(), LauncherError> {
        self.0.lock().unwrap().push(url.to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct MockT3Connect {
    unlinked: Mutex<bool>,
    failing: Mutex<bool>,
    preferences: Mutex<Vec<Value>>,
    auth_headers: Mutex<Vec<Option<String>>>,
}

async fn start_mock_t3() -> (u16, Arc<MockT3Connect>) {
    let state = Arc::new(MockT3Connect::default());
    let router = Router::new()
        .route("/api/connect/link-state", get(link_state))
        .route("/api/connect/preferences", post(set_preferences))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (port, state)
}

async fn link_state(State(state): State<Arc<MockT3Connect>>, req: Request) -> Response {
    state.auth_headers.lock().unwrap().push(
        req.headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned),
    );
    let linked = !*state.unlinked.lock().unwrap();
    (
        StatusCode::OK,
        axum::Json(json!({
            "linked": linked,
            "managedTunnelActive": linked,
            "publishAgentActivity": true,
            "holdWebhooksWhileOffline": false
        })),
    )
        .into_response()
}

async fn set_preferences(State(state): State<Arc<MockT3Connect>>, req: Request) -> Response {
    if *state.failing.lock().unwrap() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if *state.unlinked.lock().unwrap() {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({ "error": "not linked" })),
        )
            .into_response();
    }
    let body = axum::body::to_bytes(req.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    state.preferences.lock().unwrap().push(value);
    (StatusCode::OK, axum::Json(json!({ "ok": true }))).into_response()
}

struct Rig {
    bruny: Arc<MockBruny>,
    _root: tempfile::TempDir,
    app: Arc<App>,
    opened: Arc<Opened>,
    events: Arc<Mutex<Vec<(String, Value)>>>,
    cli_log: std::path::PathBuf,
    ssh_args: std::path::PathBuf,
}

impl Rig {
    async fn new(status: &str, cli_script: &str, ssh_script: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        let cli_log = root.path().join("cli.log");
        let ssh_args = root.path().join("ssh.args");

        fake_executable(
            &bin.join("bruny"),
            &format!(
                "LOG=\"{}\"\nprintf '\\0%s' \"$*\" >> \"$LOG\"\n{cli_script}",
                cli_log.display()
            ),
        );
        let fake_ssh = fake_executable(
            &root.path().join("ssh"),
            &format!(
                "printf '%s\\n' \"$@\" > \"{}\"\n{ssh_script}",
                ssh_args.display()
            ),
        );

        let bruny = Arc::new(MockBruny::start().await);
        bruny.on(&format!("/v1/vms/{VM}"), 200, vm(VM, NAME, status));
        bruny.on(
            "/v1/vms",
            200,
            json!({ "items": [vm(VM, NAME, status)], "next_cursor": null }),
        );

        let paths = AppPaths::under(root.path());
        std::fs::create_dir_all(paths.bruny_cli_config().parent().unwrap()).unwrap();
        std::fs::write(
            paths.bruny_cli_config(),
            json!({ "url": bruny.url, "api_key": KEY }).to_string(),
        )
        .unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let emit_events = events.clone();
        let emit = Box::new(move |topic: &'static str, value: Value| {
            emit_events.lock().unwrap().push((topic.to_owned(), value));
        });

        let app = App::new(
            paths,
            AuthEnv::default(),
            FakeClock::new(DateTime::UNIX_EPOCH),
            Arc::new(NoPoolLeaseGuard),
            emit,
        )
        .unwrap();
        app.transport.set_ssh_program(fake_ssh);
        let opened = Arc::new(Opened::default());
        app.launchers.set_runner(opened.clone());

        app.store.add_machine(VM, NAME).unwrap();
        app.store
            .update(|state| {
                let record = state.machines.get_mut(VM).unwrap();
                record.proxy.upstream_token = Some(UPSTREAM_TOKEN.to_owned());
                // Any free one: the first real one may be taken.
                record.local_port = 0;
                Ok(())
            })
            .unwrap();
        app.refresh_fleet().await;

        Self {
            bruny,
            _root: root,
            app,
            opened,
            events,
            cli_log,
            ssh_args,
        }
    }

    fn cli_calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.cli_log)
            .unwrap_or_default()
            .split('\0')
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn ssh_argv(&self) -> Vec<String> {
        std::fs::read_to_string(&self.ssh_args)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn record(&self) -> t3bruny_lib::store::MachineRecord {
        self.app.store.read(|s| s.machines[VM].clone())
    }

    fn last_connect_event(&self) -> Option<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(topic, _)| topic == "connect")
            .map(|(_, value)| value.clone())
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn is_running(pid: i32) -> bool {
    // SAFETY: signal 0 only checks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn wait_for_pid_file(path: &Path) -> i32 {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<i32>()
        {
            return pid;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("pid file {} was not written in time", path.display());
}

/// Fake `ssh` that forwards the `-L 127.0.0.1:<local>:...` port to `target_port` via Python3.
pub(crate) fn tcp_forward_ssh_script(target_port: u16) -> String {
    format!(
        r#"while [ "$1" != -L ]; do shift; done
spec="$2"
local_port=${{spec#127.0.0.1:}}; local_port=${{local_port%%:*}}
exec python3 -c '
import socket, sys, threading
lp, tp = int(sys.argv[1]), int(sys.argv[2])
srv = socket.socket()
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", lp))
srv.listen(32)
print("forwarding", flush=True)
def pipe(a, b):
    try:
        while True:
            d = a.recv(4096)
            if not d: break
            b.sendall(d)
    except OSError: pass
    finally:
        a.close(); b.close()
while True:
    c, _ = srv.accept()
    try:
        u = socket.create_connection(("127.0.0.1", tp))
    except OSError:
        c.close(); continue
    threading.Thread(target=pipe, args=(c, u), daemon=True).start()
    threading.Thread(target=pipe, args=(u, c), daemon=True).start()
' "$local_port" "{target_port}""#
    )
}

/// Fake `ssh` that listens on the forwarded `-L` port and writes its PID.
fn hold_port_ssh_script(pid_file: &Path) -> String {
    format!(
        r#"echo "$$" > "{}"
while [ "$1" != -L ]; do shift; done
spec="$2"
local_port=${{spec#127.0.0.1:}}; local_port=${{local_port%%:*}}
exec python3 -c '
import socket, sys, time
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", int(sys.argv[1])))
s.listen(8)
print("forwarding", flush=True)
time.sleep(60)
' "$local_port""#,
        pid_file.display()
    )
}

fn write_capture(app: &App) {
    let dir = app.paths.recordings_dir(VM);
    std::fs::create_dir_all(&dir).unwrap();
    let capture = json!({
        "manifest": {
            "capturedAt": DateTime::UNIX_EPOCH,
            "serverVersion": "0.1.17",
            "perThreadSequences": {},
            "pauseOpId": null,
        },
        "shell": { "snapshotSequence": 1, "threads": [] }
    });
    std::fs::write(dir.join("capture.json"), capture.to_string()).unwrap();
}

#[tokio::test]
async fn enabling_and_disabling_t3_connect_updates_staleness_and_preferences() {
    let (mock_t3_port, mock_t3) = start_mock_t3().await;
    let approval = "https://accounts.t3.codes/device?user_code=ABCD-1234";
    let cli_script = format!(
        r#"case "$*" in
  *"connect login --headless"*)
    echo "Approve here: {approval}"
    exit 0
    ;;
  *"up --connect --headless --yes"*)
    echo "connected"
    exit 0
    ;;
  *"up --no-connect --headless --yes"*)
    echo "disconnected"
    exit 0
    ;;
  *)
    exit 0
    ;;
esac"#
    );
    let rig = Rig::new(
        "stopped",
        &cli_script,
        &tcp_forward_ssh_script(mock_t3_port),
    )
    .await;
    write_capture(&rig.app);
    rig.app.proxies.start(VM).await.unwrap();

    // Before enabling: fresh capture is NOT flagged stale.
    assert!(!is_stale(&rig.record()));
    assert!(!rig.app.proxies.machine(VM).unwrap().shows_stale());

    // Enabling wakes the Paused VM via Bruny REST.
    rig.bruny.on(
        &format!("/v1/vms/{VM}/actions"),
        202,
        json!({ "id": "op-wake", "status": "pending", "type": "resume", "vm_id": VM }),
    );
    rig.bruny.on(
        "/v1/operations/op-wake?wait=20",
        200,
        json!({ "id": "op-wake", "status": "succeeded", "type": "resume", "vm_id": VM }),
    );
    rig.bruny
        .then(&format!("/v1/vms/{VM}"), 200, vm(VM, NAME, "stopped"));
    rig.bruny
        .on(&format!("/v1/vms/{VM}"), 200, vm(VM, NAME, "running"));

    let status: ConnectStatus = rig.app.enable_t3_connect(VM).await.unwrap();
    assert!(status.connect_enabled);
    assert!(status.login.is_none());

    // Approval URL was opened locally.
    assert_eq!(*rig.opened.0.lock().unwrap(), vec![approval.to_owned()]);

    // Woke via REST, then ran exec strictly with --no-wake.
    let requests = rig.bruny.requests();
    assert!(requests.contains(&format!("POST /v1/vms/{VM}/actions")));
    let calls = rig.cli_calls();
    assert!(
        calls.iter().all(|c| c.starts_with("exec --no-wake ")),
        "{calls:?}"
    );
    assert!(calls.iter().any(|c| c.contains("connect login --headless")));
    assert!(
        calls
            .iter()
            .any(|c| c.contains("up --connect --headless --yes"))
    );

    // Configured holdWebhooksWhileOffline: true while preserving publishAgentActivity: true.
    assert_eq!(
        *mock_t3.auth_headers.lock().unwrap(),
        vec![Some(format!("Bearer {UPSTREAM_TOKEN}"))]
    );
    assert_eq!(
        *mock_t3.preferences.lock().unwrap(),
        vec![json!({
            "publishAgentActivity": true,
            "holdWebhooksWhileOffline": true,
        })]
    );

    // ADR-0006 staleness detector now flags closed-tunnel caches as potentially stale.
    let record = rig.record();
    assert!(record.connect_enabled);
    assert!(is_stale(&record));
    assert!(rig.app.proxies.machine(VM).unwrap().shows_stale());

    // Disabling restarts T3 with explicit --no-connect and clears connect_enabled.
    let disabled = rig.app.disable_t3_connect(VM).await.unwrap();
    assert!(!disabled.connect_enabled);
    assert!(disabled.login.is_none());
    assert!(!is_stale(&rig.record()));
    assert!(!rig.app.proxies.machine(VM).unwrap().shows_stale());
    let calls = rig.cli_calls();
    assert!(
        calls
            .iter()
            .any(|c| c.contains("up --no-connect --headless --yes")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn failed_enable_keeps_connect_enabled_fail_safe_unless_t3_confirms_off() {
    let approval = "https://accounts.t3.codes/device?user_code=PARTIAL-1";
    // Case 1: `t3 up --connect` fails (e.g., reachability check) while status does NOT confirm off.
    let cli_fail_unknown = format!(
        r#"case "$*" in
  *"connect login --headless"*)
    echo "Approve here: {approval}"
    exit 0
    ;;
  *"up --connect --headless --yes"*)
    echo "reachability check failed" >&2
    exit 1
    ;;
  *"status --json"*)
    echo 't3bruny:t3={{"connect":{{"enabled":true}}}}'
    exit 0
    ;;
  *)
    exit 0
    ;;
esac"#
    );
    let rig = Rig::new("running", &cli_fail_unknown, "exit 0").await;
    let err = rig.app.enable_t3_connect(VM).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("T3 Connect setup failed"),
        "{err:#}"
    );
    assert!(
        rig.record().connect_enabled,
        "must stay fail-safe enabled when T3 Connect may still be live"
    );

    // Case 2: `t3 up --connect` fails and `t3 status --json` confirms Connect is still off.
    let cli_fail_confirmed_off = format!(
        r#"case "$*" in
  *"connect login --headless"*)
    echo "Approve here: {approval}"
    exit 0
    ;;
  *"up --connect --headless --yes"*)
    echo "t3 not installed" >&2
    exit 1
    ;;
  *"status --json"*)
    echo 't3bruny:t3={{"connect":{{"enabled":false}}}}'
    exit 0
    ;;
  *)
    exit 0
    ;;
esac"#
    );
    let rig_off = Rig::new("running", &cli_fail_confirmed_off, "exit 0").await;
    assert!(rig_off.app.enable_t3_connect(VM).await.is_err());
    assert!(
        !rig_off.record().connect_enabled,
        "must clear connect_enabled when t3 status --json confirms off"
    );
}

/// A `bruny` that runs the script it is given with `t3` as the Machine's T3 Code.
fn machine_cli(dir: &Path, t3: &str) -> String {
    fake_executable(&dir.join("home/.local/bin/t3"), t3);
    // Not on every Mac.
    fake_executable(&dir.join("bin/timeout"), "shift 3; exec \"$@\"");
    let dir = dir.display();
    format!(r#"HOME="{dir}/home" PATH="{dir}/bin:$PATH" exec sh -c "$5""#)
}

#[tokio::test]
async fn what_t3_says_on_a_failure_is_shown() {
    let dir = tempfile::tempdir().unwrap();
    // T3 Code explains itself on stdout, before the stack trace.
    let expired = r#"case "$*" in *login*) ;; *) exit ;; esac
echo "Open https://accounts.t3.codes/device?user_code=LATE-1"
cat <<'LOG'
[23:11:23.006] ERROR (#1): CloudCliAuthorizationTimeoutError: Timed out waiting for T3 Connect authorization.
    at login (file:///home/worker/.t3/bin.mjs:12:34)
    at file:///home/worker/.t3/bin.mjs:56:78 {
  [cause]: Error: expired_token
      at poll (file:///home/worker/.t3/bin.mjs:90:12)
}
LOG
exit 1"#;
    let cli = machine_cli(dir.path(), expired);
    let rig = Rig::new("running", &cli, "exit 0").await;
    let error = format!("{:#}", rig.app.enable_t3_connect(VM).await.unwrap_err());
    assert_eq!(
        error,
        "the T3 Connect sign-in failed: Timed out waiting for T3 Connect authorization."
    );

    let dir = tempfile::tempdir().unwrap();
    let silent = r#"case "$*" in *login*) ;; *) exit ;; esac
echo "Open https://accounts.t3.codes/device?user_code=LATE-2"
exit 1"#;
    let cli = machine_cli(dir.path(), silent);
    let rig = Rig::new("running", &cli, "exit 0").await;
    let error = format!("{:#}", rig.app.enable_t3_connect(VM).await.unwrap_err());
    assert_eq!(error, "the T3 Connect sign-in failed: exit status: 1");

    let dir = tempfile::tempdir().unwrap();
    let not_installed = r#"echo "Restarting T3 Code"
cat <<'LOG'
[23:11:23.006] ERROR (#1): BootServiceInstallError: Could not set up the T3 Code background service.
    at install (file:///home/worker/.t3/bin.mjs:12:34) {
  [cause]: Error: EACCES: permission denied
}
LOG
exit 1"#;
    let cli = machine_cli(dir.path(), not_installed);
    let rig = Rig::new("running", &cli, "exit 0").await;
    let error = format!("{:#}", rig.app.disable_t3_connect(VM).await.unwrap_err());
    assert_eq!(
        error,
        "failed to disable T3 Connect with --no-connect: \
         Could not set up the T3 Code background service."
    );
}

#[tokio::test]
async fn the_token_of_a_machine_set_up_again_meanwhile_is_used() {
    let (mock_t3_port, mock_t3) = start_mock_t3().await;
    let dir = tempfile::tempdir().unwrap();
    let go = dir.path().join("go");
    let cli_script = format!(
        r#"case "$*" in
  *"connect login --headless"*)
    echo "https://accounts.t3.codes/device?user_code=RENEW-1"
    while [ ! -e "{}" ]; do sleep 0.02; done
    ;;
esac"#,
        go.display()
    );
    let ssh = tcp_forward_ssh_script(mock_t3_port);
    let rig = Rig::new("running", &cli_script, &ssh).await;
    let app = rig.app.clone();
    let task = tokio::spawn(async move { app.enable_t3_connect(VM).await });
    until("the page to open", || {
        rig.opened.0.lock().unwrap().len() == 1
    })
    .await;
    rig.app
        .store
        .update(|state| {
            let record = state.machines.get_mut(VM).unwrap();
            record.proxy.upstream_token = Some("renewed".into());
            Ok(())
        })
        .unwrap();
    std::fs::write(go, "").unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(
        *mock_t3.auth_headers.lock().unwrap(),
        [Some("Bearer renewed".to_owned())]
    );
}

#[tokio::test]
async fn enabling_at_the_tunnel_limit_says_so_and_can_be_turned_off() {
    let (mock_t3_port, mock_t3) = start_mock_t3().await;
    // Real T3 Code rejects `/api/connect/preferences` with 400 when not linked.
    *mock_t3.unlinked.lock().unwrap() = true;
    // `t3 up` waits for the tunnel in vain, then fails with Connect left on.
    let cli_script = r#"case "$*" in
  *"connect login --headless"*)
    echo "Approve here: https://accounts.t3.codes/device?user_code=LIMIT-1"
    ;;
  *"up --connect --headless --yes"*)
    exit 1
    ;;
  *"connect status --json"*)
    echo 't3bruny:connect={"desired":true,"linked":false,"reachability":{"status":"unreachable","cause":"not_linked","reason":"The server has not set up a T3 Connect tunnel."}}'
    echo 't3bruny:limit'
    ;;
  *"status --json"*)
    echo 't3bruny:t3={"connect":{"enabled":true}}'
    ;;
esac"#;
    let rig = Rig::new("running", cli_script, &tcp_forward_ssh_script(mock_t3_port)).await;

    let status = rig.app.enable_t3_connect(VM).await.unwrap();
    assert!(status.connect_enabled);
    let problem = status.problem.unwrap();
    assert!(problem.contains("Unlink an environment"), "{problem}");
    assert!(mock_t3.preferences.lock().unwrap().is_empty());
    // Still there when the popover is opened again.
    let status = rig.app.get_connect_status(VM).await.unwrap();
    assert_eq!(status.problem, Some(problem));

    let status = rig.app.disable_t3_connect(VM).await.unwrap();
    assert!(!status.connect_enabled);
    assert_eq!(status.problem, None);
}

/// Fake `bruny` whose `t3 up` fails with Connect left on, and which prints `status_file` when asked
/// whether the Machine is reachable.
fn unreachable_at_first_cli_script(status_file: &Path) -> String {
    format!(
        r#"case "$*" in
  *"connect login --headless"*)
    echo "Approve here: https://accounts.t3.codes/device?user_code=SLOW-1"
    ;;
  *"up --connect --headless --yes"*)
    exit 1
    ;;
  *"connect status --json"*)
    cat "{}"
    ;;
  *"status --json"*)
    echo 't3bruny:t3={{"connect":{{"enabled":true}}}}'
    ;;
esac"#,
        status_file.display()
    )
}

const REACHABLE: &str =
    r#"t3bruny:connect={"desired":true,"linked":true,"reachability":{"status":"reachable"}}"#;

#[tokio::test]
async fn a_slow_tunnel_still_holds_webhooks() {
    let (mock_t3_port, mock_t3) = start_mock_t3().await;
    let dir = tempfile::tempdir().unwrap();
    let status_file = dir.path().join("status");
    std::fs::write(
        &status_file,
        r#"t3bruny:connect={"desired":true,"linked":true,"reachability":{"status":"unreachable","cause":"tunnel_down","reason":"The tunnel is still connecting."}}"#,
    )
    .unwrap();
    let cli_script = unreachable_at_first_cli_script(&status_file);
    let rig = Rig::new(
        "running",
        &cli_script,
        &tcp_forward_ssh_script(mock_t3_port),
    )
    .await;

    // Takes as long as T3 Connect is given to become reachable.
    let status = rig.app.enable_t3_connect(VM).await.unwrap();
    assert!(status.problem.unwrap().contains("still connecting"));
    let preferences = mock_t3.preferences.lock().unwrap().clone();
    assert_eq!(preferences.len(), 1);
    assert_eq!(preferences[0]["holdWebhooksWhileOffline"], true);
}

#[tokio::test]
async fn webhooks_are_held_once_an_unlinked_machine_recovers() {
    let (mock_t3_port, mock_t3) = start_mock_t3().await;
    *mock_t3.unlinked.lock().unwrap() = true;
    let dir = tempfile::tempdir().unwrap();
    let status_file = dir.path().join("status");
    std::fs::write(
        &status_file,
        "t3bruny:connect={\"desired\":true,\"linked\":false,\"reachability\":{\"status\":\"unreachable\",\"cause\":\"not_linked\"}}\nt3bruny:limit\n",
    )
    .unwrap();
    let cli_script = unreachable_at_first_cli_script(&status_file);
    let rig = Rig::new(
        "running",
        &cli_script,
        &tcp_forward_ssh_script(mock_t3_port),
    )
    .await;

    let status = rig.app.enable_t3_connect(VM).await.unwrap();
    assert!(status.problem.is_some());
    assert!(mock_t3.preferences.lock().unwrap().is_empty());

    // A failure is shown, and the next look tries again.
    *mock_t3.unlinked.lock().unwrap() = false;
    *mock_t3.failing.lock().unwrap() = true;
    std::fs::write(&status_file, REACHABLE).unwrap();
    let status = rig.app.get_connect_status(VM).await.unwrap();
    let problem = status.problem.unwrap();
    assert!(problem.contains("holdWebhooksWhileOffline"), "{problem}");

    *mock_t3.failing.lock().unwrap() = false;
    let status = rig.app.get_connect_status(VM).await.unwrap();
    assert_eq!(status.problem, None);
    assert!(
        rig.app.transport.tunnel_endpoint(VM).is_none(),
        "the app must not leave its own tunnel open"
    );
    let preferences = mock_t3.preferences.lock().unwrap().clone();
    assert_eq!(preferences.len(), 1);
    assert_eq!(preferences[0]["holdWebhooksWhileOffline"], true);
}

#[tokio::test]
async fn disabling_t3_connect_refuses_a_paused_machine() {
    let rig = Rig::new("stopped", "exit 0", "exit 0").await;
    rig.app
        .store
        .update(|s| {
            s.machines.get_mut(VM).unwrap().connect_enabled = true;
            Ok(())
        })
        .unwrap();

    let err = rig.app.disable_t3_connect(VM).await.unwrap_err();
    assert!(err.to_string().contains("Wake calm-otter first"), "{err}");
    assert!(rig.record().connect_enabled);
    assert!(rig.cli_calls().is_empty());
}

#[tokio::test]
async fn cancelling_in_flight_t3_connect_login_terminates_child_and_resets_state() {
    let root = tempfile::tempdir().unwrap();
    let pid_file = root.path().join("login.pid");
    let cli_script = format!(
        r#"case "$*" in
  *check_claude*)
    printf 't3bruny:claude=none\nt3bruny:codex=none\n'
    ;;
  *touch*/stopped*)
    exit 0
    ;;
  *)
    echo "$$" > "{}"
    echo "https://accounts.t3.codes/device?user_code=WAIT-9999"
    exec sleep 60
    ;;
esac"#,
        pid_file.display()
    );
    let rig = Rig::new("running", &cli_script, "exit 0").await;
    let app = rig.app.clone();
    let task = tokio::spawn(async move { app.enable_t3_connect(VM).await });

    until("browser step", || {
        rig.last_connect_event().is_some_and(|v| {
            v["login"]["step"] == "browser"
                && v["login"]["approvalUrl"]
                    == "https://accounts.t3.codes/device?user_code=WAIT-9999"
        })
    })
    .await;
    let child_pid = wait_for_pid_file(&pid_file);
    assert!(is_running(child_pid));

    rig.app.cancel_sign_in(VM);
    let err = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("cancel must stop login promptly")
        .unwrap()
        .unwrap_err();
    assert!(err.downcast_ref::<Cancelled>().is_some(), "{err:?}");

    until("child process stopped", || !is_running(child_pid)).await;
    assert!(
        rig.cli_calls()
            .iter()
            .any(|c| c.starts_with("exec --no-wake ") && c.contains("touch \"$d/stopped\"")),
        "cancel must send a --no-wake remote stop script: {:?}",
        rig.cli_calls()
    );
    assert!(!rig.record().connect_enabled);
    let status = rig.app.get_connect_status(VM).await.unwrap();
    assert!(status.login.is_none());
}

#[tokio::test]
async fn saved_dashboard_login_hides_sign_in_and_paused_vm_is_never_probed() {
    let cli_script = r#"printf 't3bruny:claude=dashboard\nt3bruny:codex=none\n'"#;
    let rig_running = Rig::new("running", cli_script, "exit 0").await;
    let status = rig_running.app.get_connect_status(VM).await.unwrap();
    assert_eq!(status.agents.len(), 2);
    assert_eq!(status.agents[0].provider, AgentProvider::Claude);
    assert_eq!(status.agents[0].source, AgentLoginSource::Dashboard);
    assert!(!status.agents[0].needs_sign_in);
    assert_eq!(status.agents[1].provider, AgentProvider::Codex);
    assert_eq!(status.agents[1].source, AgentLoginSource::None);
    assert!(status.agents[1].needs_sign_in);
    assert!(
        rig_running
            .cli_calls()
            .iter()
            .all(|c| c.starts_with("exec --no-wake "))
    );

    // Calling start_agent_sign_in for Claude exits cleanly without opening a browser.
    let after = rig_running
        .app
        .start_agent_sign_in(VM, AgentProvider::Claude)
        .await
        .unwrap();
    assert!(after.login.is_none());
    assert!(rig_running.opened.0.lock().unwrap().is_empty());

    // Paused VM: ZERO bruny exec calls, Unknown status, needs_sign_in = false.
    let rig_paused = Rig::new("stopped", cli_script, "exit 0").await;
    let paused_status = rig_paused.app.get_connect_status(VM).await.unwrap();
    assert!(rig_paused.cli_calls().is_empty());
    assert!(
        paused_status
            .agents
            .iter()
            .all(|a| a.source == AgentLoginSource::Unknown && !a.needs_sign_in)
    );
}

#[tokio::test]
async fn cancelling_agent_oauth_login_uses_hardened_ssh_and_kills_both_processes() {
    let port = free_port();
    let root = tempfile::tempdir().unwrap();
    let login_pid_file = root.path().join("agent.pid");
    let ssh_pid_file = root.path().join("ssh.pid");
    let auth_url = format!(
        "https://auth.openai.com/oauth/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fauth%2Fcallback&state=abc"
    );
    let cli_script = format!(
        r#"case "$*" in
  *check_claude*)
    printf 't3bruny:claude=dashboard\nt3bruny:codex=none\n'
    ;;
  *touch*/stopped*)
    exit 0
    ;;
  *)
    echo "$$" > "{}"
    echo "{auth_url}"
    exec sleep 60
    ;;
esac"#,
        login_pid_file.display()
    );
    let rig = Rig::new("running", &cli_script, &hold_port_ssh_script(&ssh_pid_file)).await;
    let app = rig.app.clone();
    let task = tokio::spawn(async move { app.start_agent_sign_in(VM, AgentProvider::Codex).await });

    until("browser step with OAuth URL", || {
        rig.last_connect_event().is_some_and(|v| {
            v["login"]["kind"] == "codex"
                && v["login"]["step"] == "browser"
                && v["login"]["approvalUrl"] == auth_url
        })
    })
    .await;

    let login_pid = wait_for_pid_file(&login_pid_file);
    let ssh_pid = wait_for_pid_file(&ssh_pid_file);
    assert!(is_running(login_pid));
    assert!(is_running(ssh_pid));

    // Verify ADR-0003 SSH hardening flags on the OAuth callback forward.
    let argv = rig.ssh_argv();
    let options: HashMap<String, String> = argv
        .windows(2)
        .filter(|w| w[0] == "-o")
        .filter_map(|w| {
            w[1].split_once('=')
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
        })
        .collect();
    assert!(argv.contains(&"-N".to_owned()));
    assert!(argv.windows(2).any(|w| w == ["-F", "/dev/null"]));
    assert!(
        argv.windows(2)
            .any(|w| w == ["-L", &format!("127.0.0.1:{port}:127.0.0.1:{port}")])
    );
    assert_eq!(options.get("BatchMode").map(String::as_str), Some("yes"));
    assert_eq!(
        options.get("ExitOnForwardFailure").map(String::as_str),
        Some("yes")
    );
    assert_eq!(
        options.get("IdentitiesOnly").map(String::as_str),
        Some("yes")
    );
    assert_eq!(
        options.get("StrictHostKeyChecking").map(String::as_str),
        Some("yes")
    );
    assert_eq!(options.get("ControlMaster").map(String::as_str), Some("no"));
    assert_eq!(options.get("ControlPath").map(String::as_str), Some("none"));
    assert_eq!(
        options.get("HostKeyAlias").map(String::as_str),
        Some("t3bruny-vm-1")
    );
    assert!(
        options["UserKnownHostsFile"].starts_with('"')
            && options["UserKnownHostsFile"].ends_with('"'),
        "UserKnownHostsFile must be embedded-quoted: {}",
        options["UserKnownHostsFile"]
    );
    assert!(
        options["ProxyCommand"].contains("--no-wake"),
        "ProxyCommand must pass --no-wake: {}",
        options["ProxyCommand"]
    );

    // Cancel terminates both the remote login child and the SSH forward cleanly.
    rig.app.cancel_sign_in(VM);
    let err = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("cancel must stop OAuth login promptly")
        .unwrap()
        .unwrap_err();
    assert!(err.downcast_ref::<Cancelled>().is_some(), "{err:?}");

    until("remote login stopped", || !is_running(login_pid)).await;
    until("ssh forward stopped", || !is_running(ssh_pid)).await;
    assert!(
        rig.cli_calls()
            .iter()
            .any(|c| c.starts_with("exec --no-wake ") && c.contains("touch \"$d/stopped\"")),
        "cancel must send a --no-wake remote stop script for agent sign-in: {:?}",
        rig.cli_calls()
    );
    assert_eq!(*rig.opened.0.lock().unwrap(), vec![auth_url]);
    assert!(rig.last_connect_event().unwrap()["login"].is_null());
}

#[tokio::test]
async fn agent_oauth_login_completes_and_clears_sign_in_prompt() {
    let port = free_port();
    let root = tempfile::tempdir().unwrap();
    let done_file = root.path().join("codex.done");
    let ssh_pid_file = root.path().join("ssh.pid");
    let auth_url = format!(
        "https://auth.openai.com/oauth/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fauth%2Fcallback&state=ok"
    );
    let cli_script = format!(
        r#"case "$*" in
  *check_claude*)
    if [ -f "{}" ]; then
      printf 't3bruny:claude=dashboard\nt3bruny:codex=cli\n'
    else
      printf 't3bruny:claude=dashboard\nt3bruny:codex=none\n'
    fi
    ;;
  *)
    echo "{auth_url}"
    sleep 0.4
    touch "{}"
    exit 0
    ;;
esac"#,
        done_file.display(),
        done_file.display()
    );
    let rig = Rig::new("running", &cli_script, &hold_port_ssh_script(&ssh_pid_file)).await;
    let status = rig
        .app
        .start_agent_sign_in(VM, AgentProvider::Codex)
        .await
        .unwrap();
    assert!(status.login.is_none());
    assert_eq!(status.agents[1].source, AgentLoginSource::Cli);
    assert!(!status.agents[1].needs_sign_in);
    let ssh_pid = wait_for_pid_file(&ssh_pid_file);
    until("ssh forward closed after login", || !is_running(ssh_pid)).await;
}

/// Starts T3 Connect's sign-in, or `provider`'s, on a Machine whose login prints `url`, and returns how it failed.
async fn refused_sign_in(provider: Option<AgentProvider>, url: &str) -> String {
    let cli_script = format!(
        r#"case "$*" in
  *check_claude*) printf 't3bruny:claude=none\nt3bruny:codex=none\n' ;;
  *touch*/stopped*) exit 0 ;;
  *) echo '{url}'; exec sleep 60 ;;
esac"#
    );
    let rig = Rig::new("running", &cli_script, "exit 1").await;
    let sign_in = async {
        match provider {
            Some(provider) => rig.app.start_agent_sign_in(VM, provider).await,
            None => rig.app.enable_t3_connect(VM).await,
        }
    };
    let error = tokio::time::timeout(Duration::from_secs(10), sign_in)
        .await
        .unwrap_or_else(|_| panic!("{url} was not refused"))
        .unwrap_err();
    assert_eq!(*rig.opened.0.lock().unwrap(), [] as [String; 0], "{url}");
    assert!(rig.ssh_argv().is_empty(), "no forward for {url}");
    assert!(
        rig.cli_calls().iter().any(|c| c.contains("$d/stopped")),
        "the login on the Machine is stopped"
    );
    format!("{error:#}")
}

#[tokio::test]
async fn a_machine_cannot_open_a_page_that_is_not_the_logins() {
    use AgentProvider::{Claude, Codex};
    let callback = "redirect_uri=http%3A%2F%2Flocalhost%3A43327%2Fcallback";
    for (provider, page) in [
        (None, "https://accounts.t3.codes.evil.example/device"),
        (None, "http://accounts.t3.codes/device"),
        (None, "https://claude.com/cai/oauth/authorize"),
        (Some(Claude), "https://claude.com@evil.example/authorize"),
        (Some(Claude), "https://auth.openai.com/oauth/authorize"),
        (Some(Codex), "https://evil.example/oauth/authorize"),
        (Some(Codex), "http://auth.openai.com/oauth/authorize"),
    ] {
        let error = refused_sign_in(provider, &format!("{page}?{callback}")).await;
        assert!(error.contains("unexpected page"), "{page}: {error}");
    }
}

#[tokio::test]
async fn a_callback_port_in_use_is_not_taken_for_the_forward() {
    // Another sign-in, or any other program.
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = other.local_addr().unwrap().port();
    let url = format!(
        "https://auth.openai.com/oauth/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fauth%2Fcallback"
    );
    let error = refused_sign_in(Some(AgentProvider::Codex), &url).await;
    assert!(error.contains(&format!("port {port}")), "{error}");
    assert!(error.contains("already in use"), "{error}");
}

#[tokio::test]
async fn another_program_on_the_callback_port_is_not_taken_for_the_forward() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let cli_script = format!(
        r#"case "$*" in
  *check_claude*) printf 't3bruny:claude=none\nt3bruny:codex=none\n' ;;
  *touch*/stopped*) exit 0 ;;
  *) echo 'https://auth.openai.com/oauth/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fauth%2Fcallback'
     exec sleep 60 ;;
esac"#
    );
    // It answers while `ssh` is still on its way to being refused.
    let ssh = format!(
        r#"echo 'some notice'
nc -lk 127.0.0.1 {port} >/dev/null 2>&1 &
sleep 1
kill $!
echo 'Permission denied (publickey).' >&2
exit 255"#
    );
    let rig = Rig::new("running", &cli_script, &ssh).await;

    let sign_in = rig.app.start_agent_sign_in(VM, AgentProvider::Codex).await;

    let error = format!("{:#}", sign_in.unwrap_err());
    assert!(error.contains("Permission denied"), "{error}");
    assert_eq!(*rig.opened.0.lock().unwrap(), [] as [String; 0]);
}

#[tokio::test]
async fn the_approval_page_can_be_opened_again_while_it_is_awaited() {
    let page = "https://accounts.t3.codes/device?user_code=AGAIN-1";
    let cli_script = format!(
        r#"case "$*" in
  *touch*/stopped*) exit 0 ;;
  *) echo "{page}"; exec sleep 60 ;;
esac"#
    );
    let rig = Rig::new("running", &cli_script, "exit 0").await;
    assert!(rig.app.open_approval_page(VM).await.is_err());

    let app = rig.app.clone();
    let task = tokio::spawn(async move { app.enable_t3_connect(VM).await });
    until("the page to open", || {
        rig.opened.0.lock().unwrap().len() == 1
    })
    .await;
    rig.app.open_approval_page(VM).await.unwrap();
    assert_eq!(*rig.opened.0.lock().unwrap(), [page, page]);

    rig.app.cancel_sign_in(VM);
    task.await.unwrap().unwrap_err();
    assert!(rig.app.open_approval_page(VM).await.is_err());
    assert_eq!(rig.opened.0.lock().unwrap().len(), 2);
}
