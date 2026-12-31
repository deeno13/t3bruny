//! T3 Connect management and optional in-VM agent CLI OAuth sign-in.
//!
//! Adapted from t3boat (see NOTICE) for Bruny: zero `abx_` keys ever enter a VM,
//! every background probe uses `bruny exec --no-wake`, and in-VM agent sign-in
//! respects Bruny's saved dashboard agent logins.

mod agent_signin;

pub use agent_signin::{
    AgentLoginSource, AgentLoginStatus, AgentProvider, callback_port, parse_detection_output,
};

use crate::app::App;
use crate::bruny::{PowerState, Vm};
use crate::contracts::Transport;
use crate::process::{self, ProcessError};
use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use url::Url;

/// How long to wait for `t3 connect login --headless` to print its approval URL or exit.
const URL_TIMEOUT: Duration = Duration::from_secs(120);
/// T3's device sign-in lasts 10 minutes, then `t3 connect login` fails by itself.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(11 * 60);
/// `t3 up --connect`: restart plus initial relay connection check.
const UP_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const API_TIMEOUT: Duration = Duration::from_secs(15);
const STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// `t3 connect status` tests the tunnel from outside.
const CHECK_TIMEOUT: Duration = Duration::from_secs(45);
/// T3 sets the link up in the background after it restarts.
const CHECKS_AFTER_ENABLE: u32 = 10;
const CHECK_INTERVAL: Duration = Duration::from_secs(3);

static NEXT_LOGIN_ID: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_login_session_id() -> String {
    let seq = NEXT_LOGIN_ID.fetch_add(1, Ordering::Relaxed);
    format!("{}-{seq}", std::process::id())
}

pub(super) async fn stop_remote_login(cli: &crate::bruny::BrunyCli, vm: &Vm, session_id: &str) {
    let script = stop_login_script(session_id);
    let cmd = cli.background_command("exec", [vm.name.as_str(), "--", &script]);
    if let Err(err) = process::run(cmd, "", STOP_TIMEOUT).await {
        tracing::warn!(
            "could not stop remote login {session_id} on {}: {err:#}",
            vm.name
        );
    }
}

/// A sign-in currently running for one Machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LoginKind {
    T3Connect,
    Claude,
    Codex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LoginStep {
    Waking,
    /// Starting the login process inside the VM until its approval URL is ready.
    Starting,
    /// The approval URL is ready (and opened locally); waiting for user approval.
    Browser,
    /// Signed in; applying configuration (no longer cancellable).
    Finishing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginView {
    pub kind: LoginKind,
    pub step: LoginStep,
    pub approval_url: Option<String>,
}

/// What the UI shows in the T3 Connect Machine details panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectStatus {
    pub vm_id: String,
    pub connect_enabled: bool,
    /// Why other devices cannot reach the Machine although T3 Connect is on, as last checked.
    pub problem: Option<String>,
    pub agents: Vec<AgentLoginStatus>,
    pub login: Option<LoginView>,
}

/// The user cancelled an in-flight sign-in.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the sign-in was cancelled")
    }
}

impl std::error::Error for Cancelled {}

pub(in crate::connect) struct CancelToken {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CancelToken {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

struct ActiveLogin {
    view: LoginView,
    cancel: Arc<CancelToken>,
}

/// Tracks active sign-in / T3 Connect operations per Machine.
#[derive(Default)]
pub struct ConnectManager {
    active: Mutex<HashMap<String, ActiveLogin>>,
    agents: Mutex<HashMap<String, Vec<AgentLoginStatus>>>,
    problems: Mutex<HashMap<String, String>>,
}

impl ConnectManager {
    fn begin(&self, vm_id: &str, kind: LoginKind) -> Result<Arc<CancelToken>> {
        let mut active = self.active.lock().unwrap();
        if let Some(other) = active.get(vm_id) {
            bail!(
                "another {} operation is already running on this Machine; finish or cancel it first",
                kind_label(other.view.kind)
            );
        }
        let cancel = Arc::new(CancelToken::new());
        active.insert(
            vm_id.to_owned(),
            ActiveLogin {
                view: LoginView {
                    kind,
                    step: LoginStep::Waking,
                    approval_url: None,
                },
                cancel: cancel.clone(),
            },
        );
        Ok(cancel)
    }

    fn set_step(&self, vm_id: &str, step: LoginStep, approval_url: Option<String>) {
        if let Some(entry) = self.active.lock().unwrap().get_mut(vm_id) {
            entry.view.step = step;
            entry.view.approval_url = approval_url;
        }
    }

    fn finish(&self, vm_id: &str) {
        self.active.lock().unwrap().remove(vm_id);
    }

    fn login_view(&self, vm_id: &str) -> Option<LoginView> {
        self.active
            .lock()
            .unwrap()
            .get(vm_id)
            .map(|entry| entry.view.clone())
    }

    fn cached_agents(&self, vm_id: &str) -> Vec<AgentLoginStatus> {
        self.agents
            .lock()
            .unwrap()
            .get(vm_id)
            .cloned()
            .unwrap_or_else(agent_signin::unknown_agents)
    }

    fn set_agents(&self, vm_id: &str, statuses: Vec<AgentLoginStatus>) {
        self.agents
            .lock()
            .unwrap()
            .insert(vm_id.to_owned(), statuses);
    }

    fn problem(&self, vm_id: &str) -> Option<String> {
        self.problems.lock().unwrap().get(vm_id).cloned()
    }

    fn set_problem(&self, vm_id: &str, problem: Option<String>) {
        let mut problems = self.problems.lock().unwrap();
        match problem {
            Some(problem) => problems.insert(vm_id.to_owned(), problem),
            None => problems.remove(vm_id),
        };
    }

    /// Signals cancellation for the active sign-in on `vm_id`, if any.
    pub fn cancel(&self, vm_id: &str) -> bool {
        if let Some(entry) = self.active.lock().unwrap().get(vm_id) {
            entry.cancel.cancel();
            true
        } else {
            false
        }
    }

    /// Signals cancellation for every active sign-in (used on app exit).
    pub fn cancel_all(&self) {
        for entry in self.active.lock().unwrap().values() {
            entry.cancel.cancel();
        }
    }
}

fn kind_label(kind: LoginKind) -> &'static str {
    match kind {
        LoginKind::T3Connect => "T3 Connect",
        LoginKind::Claude => "Claude",
        LoginKind::Codex => "Codex",
    }
}

/// The hosts that a login sends the browser to.
fn approval_hosts(kind: LoginKind) -> &'static [&'static str] {
    match kind {
        // The device page of T3's Clerk, `clerk.t3.codes`.
        LoginKind::T3Connect => &["accounts.t3.codes"],
        // Of a Claude account, and of a Console one.
        LoginKind::Claude => &["claude.com", "platform.claude.com"],
        LoginKind::Codex => &["auth.openai.com"],
    }
}

/// Refuses any page but the login's own: a compromised Machine could print another one.
pub(super) fn check_approval_url(kind: LoginKind, url: &str) -> Result<String> {
    let url = Url::parse(url)?;
    let host = url.host_str().unwrap_or_default();
    ensure!(
        url.scheme() == "https" && approval_hosts(kind).contains(&host),
        "the {} login asked to open an unexpected page, on {host}, which was refused",
        kind_label(kind)
    );
    Ok(url.into())
}

fn has_approval_url(line: &str) -> bool {
    use LoginKind::{Claude, Codex, T3Connect};
    extract_url(line).is_some_and(|url| {
        let mut kinds = [T3Connect, Claude, Codex].into_iter();
        kinds.any(|kind| check_approval_url(kind, &url).is_ok())
    })
}

/// Ensures the active login slot is always released on return, error, or future drop.
struct LoginGuard<'a> {
    app: &'a App,
    vm_id: String,
}

impl Drop for LoginGuard<'_> {
    fn drop(&mut self) {
        self.app.connect.finish(&self.vm_id);
        self.app
            .emit("connect", &self.app.connect_snapshot(&self.vm_id));
    }
}

/// A spawned child process whose entire process group is terminated on drop.
pub(super) struct ManagedChild {
    child: Option<Child>,
    /// Answers what was printed, in case that is where the command said why it failed.
    stdout_task: JoinHandle<String>,
    stderr_task: JoinHandle<String>,
    pub(super) lines: mpsc::UnboundedReceiver<String>,
}

impl ManagedChild {
    pub(super) fn spawn(mut cmd: Command) -> Result<Self> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.spawn().context("could not start command")?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let (tx, rx) = mpsc::unbounded_channel();
        let stdout_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut said = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = process::redact(&line);
                if !has_approval_url(&line) {
                    said.push_str(&line);
                    said.push('\n');
                }
                let _ = tx.send(line);
            }
            said
        });
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut tail = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                let clean = process::redact(&line);
                if tail.len() > 2048 {
                    let cut = tail.len() - 1024;
                    let start = tail.ceil_char_boundary(cut);
                    tail.drain(..start);
                }
                if !tail.is_empty() {
                    tail.push('\n');
                }
                tail.push_str(&clean);
            }
            tail
        });
        Ok(Self {
            child: Some(child),
            stdout_task,
            stderr_task,
            lines: rx,
        })
    }

    pub(super) async fn wait(&mut self) -> Result<()> {
        let Some(child) = self.child.as_mut() else {
            return Ok(());
        };
        let status = child.wait().await?;
        self.child = None;
        let stdout = tokio::time::timeout(Duration::from_secs(1), &mut self.stdout_task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let stderr = tokio::time::timeout(Duration::from_secs(1), &mut self.stderr_task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        if status.success() {
            return Ok(());
        }
        let detail = last_non_empty_line(&stderr)
            .map(str::to_owned)
            .or_else(|| failure_reason(&stdout))
            .unwrap_or_else(|| status.to_string());
        Err(anyhow!("{detail}"))
    }

    pub(super) async fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_process_group(&mut child);
            let _ = child.wait().await;
        }
        self.stdout_task.abort();
        self.stderr_task.abort();
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_process_group(&mut child);
        }
        self.stdout_task.abort();
        self.stderr_task.abort();
    }
}

pub(super) fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: signals the process group `child` leads; it has not been reaped yet.
        unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    let _ = child.start_kill();
}

/// Runs `f` until it completes or `cancel` is triggered.
pub(in crate::connect) async fn cancellable<T>(
    cancel: &CancelToken,
    f: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Cancelled.into()),
        done = f => done,
    }
}

impl App {
    /// Snapshot of connect state using cached agent statuses (no I/O, never wakes).
    pub(super) fn connect_snapshot(&self, vm_id: &str) -> ConnectStatus {
        let connect_enabled = self
            .store
            .read(|state| state.machines.get(vm_id).is_some_and(|r| r.connect_enabled));
        ConnectStatus {
            vm_id: vm_id.to_owned(),
            connect_enabled,
            problem: self.connect.problem(vm_id).filter(|_| connect_enabled),
            agents: self.connect.cached_agents(vm_id),
            login: self.connect.login_view(vm_id),
        }
    }

    /// Returns T3 Connect status and agent login status for a T3-Managed Machine.
    /// Never wakes a Paused Machine; runs `--no-wake` detection only when running.
    pub async fn get_connect_status(&self, vm_id: &str) -> Result<ConnectStatus> {
        let record = self
            .store
            .read(|state| state.machines.get(vm_id).cloned())
            .context("T3 Code is not enabled on this Machine")?;
        if let (Some(client), Some(cli)) = (self.client().await, self.cli().await) {
            match client.get_vm(vm_id).await {
                Ok(vm) if vm.power_state() == PowerState::Running => {
                    match self.detect_agent_logins(&cli, &vm).await {
                        Ok(statuses) => self.connect.set_agents(vm_id, statuses),
                        Err(e) => {
                            tracing::warn!(
                                "could not detect agent logins on {}: {e:#}",
                                record.name
                            );
                        }
                    }
                    // Only one that is known: right after a wake, T3 is still connecting.
                    if self.connect_snapshot(vm_id).problem.is_some() {
                        let reach = self.check_connect(&cli, &vm).await;
                        let status = self.connect_snapshot(vm_id);
                        // It may not have been linked yet when T3 Connect was turned on.
                        if reach == Some(Reach::Settled)
                            && status.connect_enabled
                            && status.problem.is_none()
                            && let Some(token) = &record.proxy.upstream_token
                            && let Err(e) = self.configure_hold_webhooks(vm_id, token).await
                        {
                            // Kept as the problem, so that the next look tries again.
                            self.connect.set_problem(vm_id, Some(format!("{e:#}")));
                        }
                    }
                }
                Ok(_) => {
                    self.connect
                        .set_agents(vm_id, agent_signin::unknown_agents());
                }
                Err(e) => {
                    tracing::warn!("could not check power state of {}: {e:#}", record.name);
                }
            }
        }
        Ok(self.connect_snapshot(vm_id))
    }

    /// Cancels an in-flight T3 Connect or Claude/Codex OAuth login for `vm_id`.
    pub fn cancel_sign_in(&self, vm_id: &str) {
        self.connect.cancel(vm_id);
    }

    /// Enables T3 Connect on a T3-Managed Machine:
    /// 1. Wakes the Machine if Paused.
    /// 2. Runs `t3 connect login --headless` (cancellable until approved), opens approval URL.
    /// 3. Runs `t3 up --connect --headless --yes`.
    /// 4. Sets `holdWebhooksWhileOffline: true` via `/api/connect/*` over the tunnel.
    /// 5. Persists `connect_enabled = true` on `MachineRecord`.
    /// 6. Checks that other devices can reach the Machine, and says why not in `problem`.
    pub async fn enable_t3_connect(&self, vm_id: &str) -> Result<ConnectStatus> {
        let _record = self
            .store
            .read(|state| state.machines.get(vm_id).cloned())
            .context("T3 Code is not enabled on this Machine")?;
        let cancel = self.connect.begin(vm_id, LoginKind::T3Connect)?;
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
        self.ensure_no_active_turn(vm_id)?;

        // Phase 1: headless login (cancellable until approved).
        let session_id = next_login_session_id();
        let login_script = connect_login_script(&session_id);
        let login_cmd = cli.background_command("exec", [vm.name.as_str(), "--", &login_script]);
        let mut child = ManagedChild::spawn(login_cmd)?;
        let login_result = cancellable(&cancel, self.follow_connect_login(vm_id, &mut child)).await;
        if let Err(err) = login_result {
            child.stop().await;
            stop_remote_login(&cli, &vm, &session_id).await;
            return Err(err);
        }
        // Ensure child is fully reaped before running `t3 up`.
        child.stop().await;

        // Phase 2: apply `--connect` and `holdWebhooksWhileOffline: true` (not cancellable).
        self.set_login_step(vm_id, LoginStep::Finishing, None);
        self.ensure_no_active_turn(vm_id)?;

        // Persist `connect_enabled = true` before invoking `t3 up --connect`: T3 may turn the
        // route on even if its reachability check or webhook preference call subsequently fails.
        self.set_connect_enabled(vm_id, true)?;

        let up_cmd = cli.background_command("exec", [vm.name.as_str(), "--", CONNECT_UP_SCRIPT]);
        let mut reach = None;
        if let Err(err) = run_t3_up(up_cmd).await {
            // Reconcile if T3 explicitly reports Connect is still off; otherwise stay fail-safe true.
            if self.probe_connect_enabled(&cli, &vm).await == Some(false) {
                let _ = self.set_connect_enabled(vm_id, false);
                return Err(err).context("T3 Connect setup failed");
            }
            // It also fails when it is on but not reachable, which T3 explains when asked.
            reach = self.check_connect(&cli, &vm).await;
            if reach.is_none() {
                return Err(err).context("T3 Connect setup failed");
            }
        }

        if reach != Some(Reach::Settled) {
            for _ in 0..CHECKS_AFTER_ENABLE {
                if self.check_connect(&cli, &vm).await != Some(Reach::Unreachable) {
                    break;
                }
                tokio::time::sleep(CHECK_INTERVAL).await;
            }
        }

        // Read this late since waking the Machine may have renewed it.
        let token = self
            .store
            .read(|state| state.machines.get(vm_id)?.proxy.upstream_token.clone())
            .context("T3 Code is not set up on this Machine yet")?;
        self.configure_hold_webhooks(vm_id, &token).await?;

        drop(_guard);
        Ok(self.connect_snapshot(vm_id))
    }

    /// Disables T3 Connect on a running T3-Managed Machine: restarts T3 with `--no-connect`
    /// and clears `connect_enabled` on `MachineRecord`.
    pub async fn disable_t3_connect(&self, vm_id: &str) -> Result<ConnectStatus> {
        let _record = self
            .store
            .read(|state| state.machines.get(vm_id).cloned())
            .context("T3 Code is not enabled on this Machine")?;
        let _cancel = self.connect.begin(vm_id, LoginKind::T3Connect)?;
        let _guard = LoginGuard {
            app: self,
            vm_id: vm_id.to_owned(),
        };
        self.set_login_step(vm_id, LoginStep::Finishing, None);

        let client = self.signed_in().await?;
        let cli = self.cli().await.context("The bruny CLI is not installed")?;
        let vm = self.vm(&client, vm_id).await?;
        ensure!(
            vm.power_state() == PowerState::Running,
            "Wake {} first to disable T3 Connect",
            vm.name
        );
        self.ensure_no_active_turn(vm_id)?;

        let down_cmd =
            cli.background_command("exec", [vm.name.as_str(), "--", CONNECT_DOWN_SCRIPT]);
        run_t3_up(down_cmd)
            .await
            .context("failed to disable T3 Connect with --no-connect")?;

        self.set_connect_enabled(vm_id, false)?;
        drop(_guard);
        Ok(self.connect_snapshot(vm_id))
    }

    fn set_connect_enabled(&self, vm_id: &str, enabled: bool) -> Result<()> {
        self.store.update(|state| {
            let entry = state
                .machines
                .get_mut(vm_id)
                .context("the Machine was deleted")?;
            entry.connect_enabled = enabled;
            Ok(())
        })?;
        self.connect.set_problem(vm_id, None);
        self.emit("fleet", &self.fleet());
        Ok(())
    }

    /// Asks T3 whether other devices can reach the Machine and notes why not; `None` if it does not
    /// say.
    async fn check_connect(&self, cli: &crate::bruny::BrunyCli, vm: &Vm) -> Option<Reach> {
        let cmd = cli.background_command("exec", [vm.name.as_str(), "--", CONNECT_CHECK_SCRIPT]);
        let output = process::run(cmd, "", CHECK_TIMEOUT).await.ok()?;
        let (problem, reach) = connect_problem(&output)?;
        self.connect.set_problem(&vm.id, problem);
        Some(reach)
    }

    async fn probe_connect_enabled(&self, cli: &crate::bruny::BrunyCli, vm: &Vm) -> Option<bool> {
        let cmd = cli.background_command("exec", [vm.name.as_str(), "--", CONNECT_STATUS_SCRIPT]);
        let output = process::run(cmd, "", API_TIMEOUT).await.ok()?;
        let line = output
            .lines()
            .find_map(|l| l.trim().strip_prefix("t3bruny:t3="))?;
        let value: Value = serde_json::from_str(line).ok()?;
        value["connect"]["enabled"].as_bool()
    }

    pub(super) async fn ensure_vm_running_for_login(
        &self,
        client: &Arc<crate::bruny::BrunyRestClient>,
        vm_id: &str,
    ) -> Result<Vm> {
        let vm = self.vm(client, vm_id).await?;
        if vm.power_state() != PowerState::Running {
            // Wake runs to completion even if cancelled meanwhile: halfway leaves power state unsure.
            self.wake_machine(vm_id).await?;
            return self.vm(client, vm_id).await;
        }
        Ok(vm)
    }

    fn ensure_no_active_turn(&self, vm_id: &str) -> Result<()> {
        if self
            .proxies
            .machine(vm_id)
            .is_some_and(|p| p.sees_active_turn() == Some(true))
        {
            bail!("an agent is working; change T3 Connect once it finishes");
        }
        Ok(())
    }

    pub(super) fn set_login_step(
        &self,
        vm_id: &str,
        step: LoginStep,
        approval_url: Option<String>,
    ) {
        self.connect.set_step(vm_id, step, approval_url);
        self.emit("connect", &self.connect_snapshot(vm_id));
    }

    async fn follow_connect_login(&self, vm_id: &str, child: &mut ManagedChild) -> Result<()> {
        let url = tokio::time::timeout(URL_TIMEOUT, next_url(&mut child.lines))
            .await
            .map_err(|_| anyhow!("T3 Connect did not reach its sign-in"))?;
        if let Some(url) = url {
            let url = check_approval_url(LoginKind::T3Connect, &url)?;
            self.open_approval_url(vm_id, &url).await;
        }
        tokio::time::timeout(SIGN_IN_TIMEOUT, child.wait())
            .await
            .map_err(|_| anyhow!("the T3 Connect sign-in was not finished in the browser"))?
            .context("the T3 Connect sign-in failed")
    }

    pub(super) async fn open_approval_url(&self, vm_id: &str, url: &str) {
        self.set_login_step(vm_id, LoginStep::Browser, Some(url.to_owned()));
        if let Err(e) = self.launchers.runner().open_url(url).await {
            tracing::warn!("could not open sign-in URL for {vm_id}: {e}");
        }
    }

    /// Opens the page of the sign-in that is waiting for approval again.
    pub async fn open_approval_page(&self, vm_id: &str) -> Result<()> {
        let url = self
            .connect
            .login_view(vm_id)
            .and_then(|login| login.approval_url)
            .context("no sign-in is waiting for approval")?;
        Ok(self.launchers.runner().open_url(&url).await?)
    }

    /// Does nothing until the Machine is linked, because T3 refuses preferences before that.
    async fn configure_hold_webhooks(&self, vm_id: &str, token: &str) -> Result<()> {
        self.with_own_tunnel(vm_id, self.send_hold_webhooks(vm_id, token))
            .await
    }

    /// Does `work` of the app's own through the tunnel to a machine. It stays open meanwhile, and
    /// is closed after unless something else uses it: Idle Tunnel Teardown only closes one that
    /// T3 Code has used.
    pub(crate) async fn with_own_tunnel<T>(&self, vm_id: &str, work: impl Future<Output = T>) -> T {
        let hold = self.proxies.machine(vm_id).map(|proxy| proxy.hold());
        let was_open = self.tunnel_endpoint(vm_id).is_some();
        let done = work.await;
        drop(hold);
        match (self.proxies.machine(vm_id), self.lifecycle.transport()) {
            (Some(proxy), _) => proxy.close_unused_tunnel().await,
            (None, _) if was_open => {}
            (None, Some(transport)) => transport.close_tunnel(vm_id).await,
            (None, None) => self.transport.close_tunnel(vm_id).await,
        }
        done
    }

    async fn send_hold_webhooks(&self, vm_id: &str, token: &str) -> Result<()> {
        let endpoint = self
            .transport
            .ensure_tunnel(vm_id)
            .await
            .map_err(|e| anyhow!("could not reach T3 Code to configure T3 Connect: {e}"))?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(API_TIMEOUT)
            .build()?;
        let state = connect_api(
            &http,
            &endpoint.to_string(),
            token,
            Method::GET,
            "link-state",
            None,
        )
        .await
        .context("could not verify T3 Connect state")?;
        if state["linked"] == false {
            return Ok(());
        }
        let preferences = json!({
            "publishAgentActivity": state["publishAgentActivity"].as_bool().unwrap_or(false),
            "holdWebhooksWhileOffline": true,
        });
        connect_api(
            &http,
            &endpoint.to_string(),
            token,
            Method::POST,
            "preferences",
            Some(preferences),
        )
        .await
        .context("could not enable holdWebhooksWhileOffline")?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    /// Reachable, or refused for a reason that waiting does not change.
    Settled,
    /// Not reachable, which may still change.
    Unreachable,
}

/// What `CONNECT_CHECK_SCRIPT` printed, in words for the user.
fn connect_problem(output: &str) -> Option<(Option<String>, Reach)> {
    let mut lines = output.lines().map(str::trim);
    let status = lines
        .clone()
        .find_map(|l| l.strip_prefix("t3bruny:connect="))?;
    let status: Value = serde_json::from_str(status).ok()?;
    let reachability = &status["reachability"];
    if reachability["status"] == "reachable" {
        return Some((None, Reach::Settled));
    }
    if reachability["cause"] == "not_linked" && lines.any(|l| l == "t3bruny:limit") {
        let problem = "Your T3 account has no T3 Connect tunnel left. Unlink an environment you \
                       don't use in T3 Connect, then turn this off and on again.";
        return Some((Some(problem.to_owned()), Reach::Settled));
    }
    if status["desired"] != true {
        return None;
    }
    let reason = reachability["reason"]
        .as_str()
        .unwrap_or("T3 Code did not answer.");
    let problem = format!("Other devices can't reach this Machine. {reason}");
    Some((Some(problem), Reach::Unreachable))
}

async fn connect_api(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    method: Method,
    route: &str,
    body: Option<Value>,
) -> Result<Value> {
    let url = format!("{base_url}/api/connect/{route}");
    let mut req = http.request(method, url).bearer_auth(token);
    if let Some(body) = body {
        req = req.json(&body);
    }
    let res = req.send().await?;
    if !res.status().is_success() {
        bail!("T3 Connect {route}: HTTP {}", res.status());
    }
    let text = res.text().await?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_str(&text)?)
}

/// Reads stdout lines until a valid HTTP(S) URL is found or stdout closes.
pub(super) async fn next_url(lines: &mut mpsc::UnboundedReceiver<String>) -> Option<String> {
    while let Some(line) = lines.recv().await {
        if let Some(url) = extract_url(&line) {
            return Some(url);
        }
    }
    None
}

/// Extracts the first `http://` or `https://` URL from a terminal output line,
/// stripping ANSI escapes and trailing punctuation.
pub(super) fn extract_url(line: &str) -> Option<String> {
    let clean = strip_ansi(line);
    let start = clean.find("https://").or_else(|| clean.find("http://"))?;
    let candidate = clean[start..]
        .split_whitespace()
        .next()?
        .trim_end_matches([')', ']', '>', ',', '.', ';', '"', '\'']);
    let parsed = Url::parse(candidate).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| candidate.to_owned())
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for seq in chars.by_ref() {
                if ('@'..='~').contains(&seq) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Why a command failed, going by what it printed. T3 Code logs most errors as
/// `[time] ERROR (#1): <Name>: <message>` with a stack trace after it; anything else ends with the
/// reason.
fn failure_reason(said: &str) -> Option<String> {
    let said = strip_ansi(said);
    let lines: Vec<_> = said
        .lines()
        .map(str::trim)
        // T3 prints no pairing details here today. They must not be shown if it ever does.
        .filter(|l| !l.is_empty() && !l.contains("token=") && !l.starts_with("Token:"))
        .collect();
    let is_trace =
        |l: &str| l.starts_with("at ") || l.contains("[cause]:") || l.trim_matches('}').is_empty();
    let logged = lines.iter().enumerate().rev().find_map(|(at, line)| {
        let (_, rest) = line.split_once("ERROR (#")?;
        Some((at, rest.split_once(':')?.1))
    });
    let Some((at, first)) = logged else {
        let last = lines.iter().rev().find(|l| !is_trace(l));
        return last.map(|l| (*l).to_owned());
    };
    let more = lines[at + 1..].iter().copied().take_while(|l| !is_trace(l));
    let reason: Vec<_> = std::iter::once(first).chain(more).collect();
    let reason = reason.join("\n");
    let reason = match reason.trim().split_once(": ") {
        Some((name, message)) if name.ends_with("Error") && !name.contains(' ') => message,
        _ => reason.trim(),
    };
    (!reason.is_empty()).then(|| reason.to_owned())
}

/// Runs `t3 up`, whose script sends all it prints to stderr.
async fn run_t3_up(cmd: Command) -> Result<()> {
    match process::run(cmd, "", UP_TIMEOUT).await {
        Ok(_) => Ok(()),
        Err(ProcessError::Failed(said)) => {
            let reason = failure_reason(&said);
            Err(anyhow!(
                reason.unwrap_or_else(|| "T3 Code did not say why".into())
            ))
        }
        Err(e) => Err(e.into()),
    }
}

fn last_non_empty_line(text: &str) -> Option<&str> {
    text.lines().rev().map(str::trim).find(|l| !l.is_empty())
}

fn connect_login_script(session_id: &str) -> String {
    format!(
        r#"export XDG_RUNTIME_DIR="${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}"
t3="$HOME/.local/bin/t3"
[ -x "$t3" ] || t3="$(command -v t3 || echo "$t3")"
d="/tmp/t3bruny-login-{session_id}"
pid=""
umask 077
mkdir -p "$d"
trap '[ -n "$pid" ] && kill "$pid" 2>/dev/null || true; rm -rf "$d"' EXIT
trap 'exit 1' HUP INT TERM
[ ! -e "$d/stopped" ] || exit 1
timeout -k 5 660 "$t3" connect login --headless </dev/null 2>&1 &
pid=$!
echo "$pid" > "$d/pid"
[ ! -e "$d/stopped" ] || exit 1
wait "$pid""#
    )
}

pub(super) fn stop_login_script(session_id: &str) -> String {
    format!(
        r#"d="/tmp/t3bruny-login-{session_id}"
umask 077
mkdir -p "$d"
touch "$d/stopped"
pid="$(cat "$d/pid" 2>/dev/null || true)"
if [ -n "$pid" ]; then
  kill "$pid" 2>/dev/null || true
  for _ in $(seq 1 20); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
  done
  kill -9 "$pid" 2>/dev/null || true
fi
rm -rf "$d""#
    )
}

const CONNECT_UP_SCRIPT: &str = r#"export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
t3="$HOME/.local/bin/t3"
[ -x "$t3" ] || t3="$(command -v t3 || echo "$t3")"
"$t3" up --connect --headless --yes </dev/null >&2"#;

const CONNECT_DOWN_SCRIPT: &str = r#"export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
t3="$HOME/.local/bin/t3"
[ -x "$t3" ] || t3="$(command -v t3 || echo "$t3")"
"$t3" up --no-connect --headless --yes </dev/null >&2"#;

const CONNECT_STATUS_SCRIPT: &str = r#"export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
t3="$HOME/.local/bin/t3"
[ -x "$t3" ] || t3="$(command -v t3 || echo "$t3")"
printf 't3bruny:t3=%s\n' "$("$t3" status --json 2>/dev/null </dev/null | tr -d '\n' || true)""#;

const CONNECT_CHECK_SCRIPT: &str = r#"export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
t3="$HOME/.local/bin/t3"
[ -x "$t3" ] || t3="$(command -v t3 || echo "$t3")"
printf 't3bruny:connect=%s\n' "$("$t3" connect status --json 2>/dev/null </dev/null | tr -d '\n' || true)"
# T3 only logs that the account has no tunnel left. Since it last started:
awk '/Listening on http/ { limit = 0 }
  /managed tunnel limit reached/ { limit = 1 }
  END { if (limit) print "t3bruny:limit" }' "$HOME/.t3/userdata/logs/boot-service.log" 2>/dev/null || true"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_urls_from_terminal_output() {
        assert_eq!(
            extract_url("Open https://accounts.t3.codes/device?user_code=ABCD-1234."),
            Some("https://accounts.t3.codes/device?user_code=ABCD-1234".into())
        );
        assert_eq!(
            extract_url("\x1b[32mhttps://claude.com/cai/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A43327%2Fcallback\x1b[0m"),
            Some("https://claude.com/cai/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A43327%2Fcallback".into())
        );
        assert_eq!(extract_url("no link here"), None);
        assert_eq!(extract_url("file:///etc/passwd"), None);
    }

    #[test]
    fn a_failure_is_told_by_its_reason_alone() {
        for (said, reason) in [
            (
                "[23:11:23.006] \x1b[31mERROR\x1b[0m (#1): DeniedError: It was denied.\n    at a (b:1)",
                Some("It was denied."),
            ),
            // A message of two lines, and one that starts on the next line.
            (
                "[23:11:23.006] ERROR (#1): PendingError: Wait for it: now.\nThen retry.\n  at a",
                Some("Wait for it: now.\nThen retry."),
            ),
            (
                "[23:11:23.006] ERROR (#1):\n  DeniedError: It was denied.\n  at a",
                Some("It was denied."),
            ),
            (
                "Checking\n\nERROR\n  Unknown flag: --up\n",
                Some("Unknown flag: --up"),
            ),
            (
                "Failed.\nPair at http://x/pair#token=secret\nToken: secret",
                Some("Failed."),
            ),
            ("    at a (b:1)\n}\n", None),
        ] {
            assert_eq!(failure_reason(said).as_deref(), reason, "{said}");
        }
    }

    #[test]
    fn scripts_contain_no_bruny_credentials_and_disable_uses_no_connect() {
        assert!(CONNECT_DOWN_SCRIPT.contains("--no-connect"));
        for script in [
            connect_login_script("test-1"),
            stop_login_script("test-1"),
            CONNECT_UP_SCRIPT.to_owned(),
            CONNECT_DOWN_SCRIPT.to_owned(),
            CONNECT_STATUS_SCRIPT.to_owned(),
            CONNECT_CHECK_SCRIPT.to_owned(),
        ] {
            let lower = script.to_lowercase();
            assert!(!lower.contains("abx_"));
            assert!(!lower.contains("bruny_api_key"));
        }
    }

    #[test]
    fn a_link_t3_could_not_set_up_is_explained() {
        let check = |reachability: Value, rest: &str| {
            let status = json!({"desired": true, "reachability": reachability});
            connect_problem(&format!("t3bruny:connect={status}\n{rest}"))
        };
        let reachable = json!({"status": "reachable", "readyConnections": 4});
        assert_eq!(check(reachable, ""), Some((None, Reach::Settled)));
        let not_linked = json!({
            "status": "unreachable",
            "cause": "not_linked",
            "reason": "The server has not set up a T3 Connect tunnel.",
            "fix": "Run `t3 connect`, then restart T3 Code so it applies the link.",
        });
        let (problem, reach) = check(not_linked.clone(), "t3bruny:limit\n").unwrap();
        assert!(problem.unwrap().contains("Unlink an environment"));
        assert_eq!(reach, Reach::Settled);
        let (problem, reach) = check(not_linked, "").unwrap();
        assert!(
            problem
                .unwrap()
                .contains("has not set up a T3 Connect tunnel")
        );
        assert_eq!(reach, Reach::Unreachable);
        let (problem, _) = check(Value::Null, "").unwrap();
        assert!(problem.unwrap().contains("did not answer"));
        let off = r#"t3bruny:connect={"desired":false,"reachability":null}"#;
        assert_eq!(connect_problem(off), None);
        assert_eq!(connect_problem("t3bruny:connect=\n"), None);
    }
}
