//! Enable T3 Code: sets up T3 Code's server in a running machine and pairs it with a proxy port.
//! The machine is neither recreated nor woken, and its Bruny settings are never touched. All that
//! runs in it is `provision.sh`, sent along each time so that nothing of t3bruny stays behind.

mod create;
mod fork_hygiene;
pub(crate) mod remote;
mod version;

pub(crate) use create::forked_machines;
pub use create::{CreatedMachine, NewMachine};

use crate::app::App;
use crate::bruny::PowerState;
use crate::process;
use crate::store::Secret;
use anyhow::{Context, Result, bail, ensure};
use remote::{RemoteT3, Server};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::sync::Mutex;
use std::time::Duration;
use version::Target;

const DESKTOP_TIMEOUT: Duration = Duration::from_secs(20);
const SETUP_POLL: Duration = Duration::from_millis(250);

/// What a machine being set up is at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Step {
    /// Waiting for a new machine to run.
    Starting,
    Connecting,
    Installing,
    Finishing,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub vm_id: String,
    pub step: Step,
    /// Why it stopped at this step.
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvisioningView {
    /// The version of T3 Code Desktop on this computer, if it is there.
    pub desktop_version: Option<String>,
    /// Machines being set up, and those where that failed.
    pub machines: Vec<Progress>,
}

#[derive(Default)]
pub struct Provisioning {
    desktop_version: Mutex<Option<String>>,
    /// By VM id.
    machines: Mutex<BTreeMap<String, Progress>>,
    /// Held from looking for a T3 identity's double until the identity is saved.
    identity: tokio::sync::Mutex<()>,
}

fn is_under_way(machines: &BTreeMap<String, Progress>, vm_id: &str) -> bool {
    machines.get(vm_id).is_some_and(|p| p.error.is_none())
}

/// Ends a setup that was given up before it finished, such as when T3 Code closes the connection
/// that woke the machine.
struct SetupGuard<'a> {
    app: &'a App,
    vm_id: &'a str,
}

impl Drop for SetupGuard<'_> {
    fn drop(&mut self) {
        let mut machines = self.app.provisioning.machines.lock().unwrap();
        if let Some(progress) = machines.get_mut(self.vm_id) {
            progress.error = Some("T3 Code setup was interrupted. Try again.".into());
        }
        drop(machines);
        self.app
            .emit("provisioning", &self.app.known_provisioning());
    }
}

impl App {
    /// Makes a running Plain VM a T3-Managed Machine, or sets a T3-Managed one up again. A T3
    /// server already there is upgraded to T3 Code Desktop's version unless an agent works on it,
    /// and only `switch_version`, which the user asks for, replaces it with an older one.
    pub async fn enable_t3_code(&self, vm_id: &str, switch_version: bool) -> Result<()> {
        self.provisioning(vm_id, Step::Connecting, self.adopt(vm_id, switch_version))
            .await
    }

    /// Brings a T3-Managed Machine that just woke to T3 Code Desktop's version. It is awake
    /// whether or not that works, so a failure is only shown.
    pub(crate) async fn sync_t3_version_on_wake(&self, vm_id: &str) {
        let Some(record) = self.store.read(|state| state.machines.get(vm_id).cloned()) else {
            return;
        };
        let desktop = self.desktop_t3_version().await;
        let target = version::target(
            desktop.as_deref(),
            record.t3_server_version.as_deref(),
            false,
        );
        // No version is recorded after a restore: everything is then checked again.
        if record.t3_server_version.is_some() && (desktop.is_none() || target == Target::Keep) {
            return;
        }
        if let Err(e) = self.enable_t3_code(vm_id, false).await {
            tracing::warn!("could not update T3 Code on {}: {e:#}", record.name);
        }
    }

    /// Asks the desktop app for its version again.
    pub async fn provisioning_view(&self) -> ProvisioningView {
        self.desktop_t3_version().await;
        self.known_provisioning()
    }

    fn known_provisioning(&self) -> ProvisioningView {
        ProvisioningView {
            desktop_version: self.provisioning.desktop_version.lock().unwrap().clone(),
            machines: self
                .provisioning
                .machines
                .lock()
                .unwrap()
                .values()
                .cloned()
                .collect(),
        }
    }

    async fn desktop_t3_version(&self) -> Option<String> {
        let mut cmd = process::command(self.paths.t3_desktop_cli());
        cmd.arg("--version");
        let printed = process::run(cmd, "", DESKTOP_TIMEOUT).await.ok();
        let version = printed.as_deref().and_then(version::parse_cli);
        *self.provisioning.desktop_version.lock().unwrap() = version.clone();
        version
    }

    /// Runs `work` on a machine, once at a time, and tells the UI how it goes.
    async fn provisioning(
        &self,
        vm_id: &str,
        first: Step,
        work: impl Future<Output = Result<()>>,
    ) -> Result<()> {
        {
            let mut machines = self.provisioning.machines.lock().unwrap();
            if is_under_way(&machines, vm_id) {
                bail!("T3 Code is already being set up on this Machine");
            }
            let progress = Progress {
                vm_id: vm_id.to_owned(),
                step: first,
                error: None,
            };
            machines.insert(vm_id.to_owned(), progress);
        }
        let guard = SetupGuard { app: self, vm_id };
        self.emit("provisioning", &self.known_provisioning());
        let result = work.await;
        std::mem::forget(guard);
        {
            let mut machines = self.provisioning.machines.lock().unwrap();
            match &result {
                Ok(()) => drop(machines.remove(vm_id)),
                Err(e) => {
                    if let Some(progress) = machines.get_mut(vm_id) {
                        progress.error = Some(process::redact(&format!("{e:#}")));
                    }
                }
            }
        }
        self.emit("provisioning", &self.known_provisioning());
        result
    }

    /// Returns once T3 Code is not being set up on a machine, whether or not that worked.
    pub(crate) async fn wait_for_t3_setup(&self, vm_id: &str) {
        while is_under_way(&self.provisioning.machines.lock().unwrap(), vm_id) {
            tokio::time::sleep(SETUP_POLL).await;
        }
    }

    fn at_step(&self, vm_id: &str, step: Step) {
        if let Some(progress) = self.provisioning.machines.lock().unwrap().get_mut(vm_id) {
            progress.step = step;
        }
        self.emit("provisioning", &self.known_provisioning());
    }

    async fn adopt(&self, vm_id: &str, switch_version: bool) -> Result<()> {
        self.at_step(vm_id, Step::Connecting);
        let client = self.signed_in().await?;
        let cli = self.cli().await.context("The bruny CLI is not installed")?;
        let vm = self.vm(&client, vm_id).await?;
        ensure!(
            vm.power_state() == PowerState::Running,
            "{} is not running",
            vm.name
        );
        self.transport.identity.install_key(&cli, &vm).await?;
        let remote = RemoteT3::new(&cli, &vm);
        let mut found = remote.probe().await?;
        let desktop = self.desktop_t3_version().await;
        let mut target = version::target(desktop.as_deref(), found.version(), switch_version);

        self.at_step(vm_id, Step::Installing);
        if let Target::Exactly(version) = &target
            && found.server.is_some()
            && !found.is_working()
        {
            // The download is long enough for an agent to start working meanwhile.
            remote.stage(version).await?;
            found = remote.probe().await?;
        }
        // The turns a fork copied are cut off anyway.
        let may_restart = self.is_pending_fork(vm_id) || !found.is_working();
        if !may_restart && target != Target::Keep {
            ensure!(
                !switch_version,
                "An agent is working on {}. Try again once it finishes.",
                vm.name
            );
            tracing::info!("{} is busy: its T3 server is updated later", vm.name);
            target = Target::Keep;
        }
        remote.install(&target, may_restart, switch_version).await?;

        self.at_step(vm_id, Step::Finishing);
        self.ensure_unique_t3_identity(&vm, false).await?;
        if let Err(e) = self.proxies.start(vm_id).await {
            // T3 Code is set up all the same; opening it tries again and says why.
            tracing::error!("could not start the proxy of {}: {e:#}", vm.name);
        }
        self.emit("fleet", &self.fleet());
        Ok(())
    }

    /// Saves what a T3-Managed Machine's server is now, making the machine one if need be. What
    /// was recorded from another version or identity is dropped.
    fn save_t3_server(
        &self,
        vm_id: &str,
        name: &str,
        server: &Server,
        token: Secret,
    ) -> Result<()> {
        ensure!(
            !self
                .store
                .read(|state| state.pending_deletes.contains_key(vm_id)),
            "{name} is being deleted"
        );
        let before = self.store.add_machine(vm_id, name)?;
        let same = before.t3_server_version.as_ref() == Some(&server.server_version)
            && before.environment_id.as_ref() == Some(&server.environment_id);
        if !same {
            // Before the record changes: if this fails, the next try still sees the difference.
            match std::fs::remove_dir_all(self.paths.recordings_dir(vm_id)) {
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    return Err(e).context("could not drop the Machine's cached T3 state");
                }
                _ => {}
            }
        }
        self.store.update(|state| {
            let record = state
                .machines
                .get_mut(vm_id)
                .context("the Machine was deleted")?;
            record.cache_stale |= !same && before.environment_id.is_some();
            // What the proxy kept of another server would get this one refused.
            if before.environment_id.as_ref() != Some(&server.environment_id) {
                record.proxy.descriptor = None;
                record.proxy.auth_session = None;
                record.proxy.link_tokens.clear();
            }
            record.environment_id = Some(server.environment_id.clone());
            record.t3_server_version = Some(server.server_version.clone());
            record.proxy.upstream_token = Some(token.0.clone());
            record.upstream_token = Some(token);
            Ok(())
        })
    }
}
