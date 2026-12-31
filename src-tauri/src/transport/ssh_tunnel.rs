//! Private SSH Tunnel: OpenSSH's `ssh -N -L` over `bruny ssh --stdio`, with t3bruny's own identity.

use super::BrunyAccess;
use super::ssh_identity::{SshIdentity, host_key_alias};
use crate::bruny::{BrunyCli, PowerState, Vm};
use crate::contracts::{Transport, TransportError, TunnelEndpoint};
use crate::process;
use anyhow::{Context, Result, anyhow, ensure};
use async_trait::async_trait;
use std::collections::HashMap;
use std::ffi::OsString;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStderr, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// Where T3 Code's server listens inside a machine.
const T3_PORT: u16 = 3773;
/// The user of every Bruny machine.
const SSH_USER: &str = "user";
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const OPEN_POLL: Duration = Duration::from_millis(50);
/// Another program can take the port picked for a tunnel before `ssh` does.
const PORT_ATTEMPTS: usize = 3;
const PORT_TAKEN: &str = "cannot listen to port";
/// What `ssh` prints once it listens on the local port.
pub(crate) const FORWARDING: &str = "forwarding";
const CLOSED: &str = "the tunnel was closed while it was opening";

pub struct PrivateSshTunnel {
    pub identity: SshIdentity,
    ssh: Mutex<OsString>,
    bruny: Box<dyn BrunyAccess>,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
}

impl PrivateSshTunnel {
    pub fn new(
        ssh: impl Into<OsString>,
        identity: SshIdentity,
        bruny: impl BrunyAccess + 'static,
    ) -> Self {
        Self {
            identity,
            ssh: Mutex::new(ssh.into()),
            bruny: Box::new(bruny),
            slots: Mutex::default(),
        }
    }

    /// Replaces the `ssh` binary invoked for tunnels and OAuth callback forwards.
    pub fn set_ssh_program(&self, ssh: impl Into<OsString>) {
        *self.ssh.lock().unwrap() = ssh.into();
    }

    /// Ends every tunnel without waiting, for when the app quits.
    pub fn close_all(&self) {
        for slot in self.slots.lock().unwrap().values() {
            slot.close();
        }
    }

    fn slot(&self, vm_id: &str) -> Arc<Slot> {
        let mut slots = self.slots.lock().unwrap();
        slots.entry(vm_id.to_owned()).or_default().clone()
    }

    /// Builds a hardened app-owned `ssh -N -L` command forwarding `local_port` on loopback
    /// to `remote_port` on the VM's loopback. Reuses every ADR-0003 hardening option. It prints
    /// `FORWARDING` once it listens; a port that merely answers may be another program's.
    pub(crate) fn forward_command(
        &self,
        cli: &BrunyCli,
        vm: &Vm,
        local_port: u16,
        remote_port: u16,
    ) -> Command {
        let ssh = self.ssh.lock().unwrap().clone();
        let mut cmd = process::command(ssh);
        // Without the user's config, which could forward more or send `BRUNY_API_KEY` along.
        cmd.args(["-N", "-F", "/dev/null", "-L"])
            .arg(format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}"))
            .arg("-i")
            .arg(self.identity.key_file());
        for option in [
            "BatchMode=yes".to_owned(),
            "ExitOnForwardFailure=yes".to_owned(),
            "IdentitiesOnly=yes".to_owned(),
            format!("HostKeyAlias={}", host_key_alias(&vm.id)),
            // Quoted, as OpenSSH takes a list of files separated by spaces.
            format!(
                "UserKnownHostsFile=\"{}\"",
                self.identity.known_hosts_file().display()
            ),
            "StrictHostKeyChecking=yes".to_owned(),
            "ControlMaster=no".to_owned(),
            "ControlPath=none".to_owned(),
            // Run only after it is let into the machine and, given `ExitOnForwardFailure`, has
            // the local port.
            "PermitLocalCommand=yes".to_owned(),
            format!("LocalCommand=echo {FORWARDING}"),
            format!("ProxyCommand={}", proxy_command(cli, &vm.name)),
        ] {
            cmd.arg("-o").arg(option);
        }
        cmd.arg(format!("{SSH_USER}@{}", vm.name));
        #[cfg(unix)]
        {
            // The shell `ssh` runs the `ProxyCommand` with, which is quoted for this one.
            cmd.env("SHELL", "/bin/sh");
            // Its own process group, so that `bruny` can be ended together with `ssh`.
            cmd.process_group(0);
        }
        cmd
    }

    fn command(&self, cli: &BrunyCli, vm: &Vm, port: u16) -> Command {
        self.forward_command(cli, vm, port, T3_PORT)
    }
}

#[async_trait]
impl Transport for PrivateSshTunnel {
    async fn ensure_tunnel(&self, vm_id: &str) -> Result<TunnelEndpoint, TransportError> {
        let slot = self.slot(vm_id);
        let _opening = slot.opening.lock().await;
        if let Some(endpoint) = slot.endpoint() {
            return Ok(endpoint);
        }
        let closes = slot.state().closes;
        let bruny = self.bruny.bruny().await;
        let (client, cli) = bruny.context("t3bruny is not signed in to Bruny")?;
        let vm = client.get_vm(vm_id).await.map_err(anyhow::Error::from)?;
        if vm.power_state() != PowerState::Running {
            return Err(TransportError::NotRunning);
        }
        for _ in 0..PORT_ATTEMPTS {
            let port = free_port().context("no local port is free")?;
            let cmd = self.command(&cli, &vm, port);
            match slot.open(cmd, port, closes).await? {
                Ok(endpoint) => return Ok(endpoint),
                Err(stderr) if stderr.contains(PORT_TAKEN) => continue,
                Err(stderr) => return Err(anyhow!(explain(&stderr)).into()),
            }
        }
        Err(anyhow!("other programs keep taking the tunnel's local port").into())
    }

    async fn close_tunnel(&self, vm_id: &str) {
        if let Some(mut tunnel) = self.slot(vm_id).close() {
            tunnel.kill();
            let _ = tunnel.child.wait().await;
        }
    }

    fn tunnel_endpoint(&self, vm_id: &str) -> Option<TunnelEndpoint> {
        self.slot(vm_id).endpoint()
    }
}

/// The place for a machine's one tunnel.
#[derive(Default)]
struct Slot {
    /// Held while a tunnel is opened, so that happens once at a time.
    opening: tokio::sync::Mutex<()>,
    state: Mutex<SlotState>,
}

#[derive(Default)]
struct SlotState {
    tunnel: Option<Tunnel>,
    /// How often it was closed, so a tunnel is not opened after a close it should have heeded.
    closes: u64,
}

impl Slot {
    fn state(&self) -> MutexGuard<'_, SlotState> {
        self.state.lock().unwrap()
    }

    fn endpoint(&self) -> Option<TunnelEndpoint> {
        let mut state = self.state();
        let tunnel = state.tunnel.as_mut()?;
        (tunnel.ready && tunnel.is_alive()).then_some(TunnelEndpoint { port: tunnel.port })
    }

    fn close(&self) -> Option<Tunnel> {
        let mut state = self.state();
        state.closes += 1;
        state.tunnel.take()
    }

    /// Starts `ssh` and waits until it forwards `port`, which it does only once it is let into
    /// the machine. The inner error is what `ssh` said if it exits instead.
    async fn open(
        &self,
        cmd: Command,
        port: u16,
        closes: u64,
    ) -> Result<Result<TunnelEndpoint, String>> {
        let _abandoned = CloseUnlessReady(self);
        {
            let mut state = self.state();
            ensure!(state.closes == closes, CLOSED);
            state.tunnel = Some(Tunnel::start(cmd, port)?);
        }
        let deadline = Instant::now() + OPEN_TIMEOUT;
        loop {
            let exited = {
                let mut state = self.state();
                let tunnel = state.tunnel.as_mut().context(CLOSED)?;
                if !tunnel.is_alive() {
                    state.tunnel.take()
                } else if tunnel.forwarding.try_recv().is_ok() {
                    tunnel.ready = true;
                    return Ok(Ok(TunnelEndpoint { port }));
                } else {
                    None
                }
            };
            if let Some(mut tunnel) = exited {
                return Ok(Err(tunnel.last_words().await));
            }
            ensure!(
                Instant::now() < deadline,
                "the tunnel did not open within {}s",
                OPEN_TIMEOUT.as_secs()
            );
            tokio::time::sleep(OPEN_POLL).await;
        }
    }
}

/// Ends a tunnel that did not open in time, or whose caller stopped waiting for it.
struct CloseUnlessReady<'a>(&'a Slot);

impl Drop for CloseUnlessReady<'_> {
    fn drop(&mut self) {
        self.0.state().tunnel.take_if(|tunnel| !tunnel.ready);
    }
}

/// A running `ssh`; dropping it ends it.
struct Tunnel {
    child: Child,
    port: u16,
    /// Told once `ssh` says it forwards the port.
    forwarding: oneshot::Receiver<()>,
    ready: bool,
    stderr: JoinHandle<String>,
}

impl Tunnel {
    fn start(mut cmd: Command, port: u16) -> Result<Self> {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().context("could not start ssh")?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let (tell, forwarding) = oneshot::channel();
        tokio::spawn(async move {
            let mut tell = Some(tell);
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line == FORWARDING
                    && let Some(tell) = tell.take()
                {
                    let _ = tell.send(());
                }
            }
        });
        Ok(Self {
            child,
            port,
            forwarding,
            ready: false,
            stderr: tokio::spawn(read_stderr(stderr)),
        })
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// What an `ssh` that has exited said about it.
    async fn last_words(&mut self) -> String {
        let said = tokio::time::timeout(Duration::from_secs(1), &mut self.stderr).await;
        said.ok().and_then(Result::ok).unwrap_or_default()
    }

    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            // SAFETY: signals the group `ssh` leads; it has not been reaped, so the id is its own.
            unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
        }
        #[cfg(not(unix))]
        let _ = self.child.start_kill();
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Reads all of it, so `ssh` never blocks on a full pipe, and keeps the start.
async fn read_stderr(stderr: ChildStderr) -> String {
    let mut lines = BufReader::new(stderr).lines();
    let mut said = String::new();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = process::redact(&line);
        tracing::debug!("ssh: {line}");
        if said.len() < 4096 {
            said.push_str(&line);
            said.push('\n');
        }
    }
    said
}

fn explain(stderr: &str) -> String {
    if stderr.contains("Host key verification failed") {
        return "the machine's SSH host key is not the one pinned for it; if it was restored \
                outside t3bruny, restore it again from t3bruny"
            .into();
    }
    if stderr.contains("Permission denied") {
        return "the machine does not accept t3bruny's SSH key; if it was restored outside \
                t3bruny, restore it again from t3bruny"
            .into();
    }
    match stderr.trim() {
        "" => "ssh exited without saying why".into(),
        said => format!("ssh could not open the tunnel: {said}"),
    }
}

fn free_port() -> std::io::Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

/// `bruny ssh` as the one line OpenSSH wants.
fn proxy_command(cli: &BrunyCli, vm_name: &str) -> String {
    let argv = cli.background_argv("ssh", [vm_name, "--stdio", "--path", "auto"]);
    let words: Vec<_> = argv.iter().map(|a| quote(&a.to_string_lossy())).collect();
    words.join(" ")
}

/// Quotes a word of a `ProxyCommand` for `sh`, or on Windows for the program itself.
fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./".contains(c);
    if word.chars().all(plain) {
        return word.to_owned();
    }
    let mut quoted = String::from('"');
    for c in word.chars() {
        match c {
            // OpenSSH replaces `%h` and the like.
            '%' => quoted.push('%'),
            '"' | '$' | '`' | '\\' if cfg!(unix) => quoted.push('\\'),
            _ => {}
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}
