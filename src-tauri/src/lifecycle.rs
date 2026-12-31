//! Wake, Pause, Pause All, Delete Lock and Delete. Every pause goes through
//! `App::pause_machine_pipeline`, whoever asks for it (ADR-0006).

use crate::app::App;
use crate::bruny::{BrunyApiError, BrunyRestClient, Operation, PowerState, Vm, VmAction};
use crate::contracts::{LeaseCheck, ProxyRuntime, Transport, TunnelEndpoint};
use crate::store::PendingDelete;
use anyhow::{Context, Result, anyhow, bail};
use futures_util::future::join_all;
use reqwest::StatusCode;
use serde::Serialize;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Notify;

/// How long a pause waits for the machine's T3 state to be recorded.
const CAPTURE_BUDGET: Duration = Duration::from_secs(12);
/// How long one Wake or Pause operation is followed.
const OPERATION_DEADLINE: Duration = Duration::from_secs(300);
/// Tries of one request, or failed polls in a row, before giving up.
const ATTEMPTS: u32 = 6;
/// Looks at the machine after its operation, about 40 seconds in all.
const CHECKS: u32 = 8;

/// The parts of the app the lifecycle uses that other features provide.
#[derive(Default)]
pub struct Lifecycle {
    transport: OnceLock<Arc<dyn Transport>>,
    proxy: OnceLock<Arc<dyn ProxyRuntime>>,
    /// Makes the reaper run at once.
    pub(crate) reap: Notify,
}

impl Lifecycle {
    /// Once, at startup.
    pub fn set_transport(&self, transport: Arc<dyn Transport>) {
        let _ = self.transport.set(transport);
    }

    /// Once, at startup.
    pub fn set_proxy(&self, proxy: Arc<dyn ProxyRuntime>) {
        let _ = self.proxy.set(proxy);
    }

    pub(crate) fn transport(&self) -> Option<Arc<dyn Transport>> {
        self.transport.get().cloned()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PauseOptions {
    /// Pause even a machine another host holds a Lease on.
    pub include_foreign_leased: bool,
    /// Pause even a machine whose Lease could not be checked.
    pub include_unchecked: bool,
}

/// A machine left running because another host holds its Lease, or may.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignLease {
    pub vm_id: String,
    pub vm_name: String,
    /// `None`, with an empty `label`, when the Lease could not be checked.
    pub host: Option<String>,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PauseOutcome {
    #[serde(rename_all = "camelCase")]
    Paused {
        vm_name: String,
    },
    SkippedForeignLease(ForeignLease),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PauseAllSummary {
    /// Names of the machines now Paused.
    pub paused: Vec<String>,
    pub skipped_foreign: Vec<ForeignLease>,
    pub failed: Vec<PauseFailure>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PauseFailure {
    pub vm_name: String,
    pub error: String,
}

impl App {
    /// Wakes a machine on the user's or an agent's demand; returns once it runs and its T3 server
    /// is brought up to date.
    pub async fn wake_machine(&self, vm_id: &str) -> Result<()> {
        self.wake_until_running(vm_id).await?;
        self.sync_t3_version_on_wake(vm_id).await;
        Ok(())
    }

    /// `wake_machine` for what does not use T3 Code: its update goes on in the background.
    pub(crate) async fn wake_without_t3(self: &Arc<Self>, vm_id: &str) -> Result<()> {
        self.wake_until_running(vm_id).await?;
        let (app, vm_id) = (self.clone(), vm_id.to_owned());
        tokio::spawn(async move { app.sync_t3_version_on_wake(&vm_id).await });
        Ok(())
    }

    async fn wake_until_running(&self, vm_id: &str) -> Result<()> {
        let client = self.signed_in().await?;
        match self
            .retrying(&client, false, || client.vm_action(vm_id, VmAction::Resume))
            .await
        {
            Ok(operation) => {
                self.update_vm(vm_id, |vm| vm.desired_state = "running".into());
                self.follow(&client, operation).await?;
            }
            // Already running or on its way there.
            Err(e) if e.status() == Some(StatusCode::CONFLICT) => {
                if self.vm(&client, vm_id).await?.desired_state != "running" {
                    return Err(explain(e));
                }
            }
            Err(e) => return Err(explain(e)),
        }
        self.wait_for(&client, vm_id, PowerState::Running).await?;
        self.restart_idle_timer(vm_id);
        Ok(())
    }

    /// The one way a machine is paused: Lease check, Capture, close the tunnel, pause, verify.
    pub async fn pause_machine_pipeline(
        &self,
        vm_id: &str,
        options: PauseOptions,
    ) -> Result<PauseOutcome> {
        let client = self.signed_in().await?;
        let vm = self.vm(&client, vm_id).await?;
        let vm_name = vm.name.clone();
        if !options.include_foreign_leased
            && let Some(lease) = self.foreign_lease(&vm).await
            && !(options.include_unchecked && lease.host.is_none())
        {
            return Ok(PauseOutcome::SkippedForeignLease(lease));
        }
        self.clear_idle_nudge(vm_id);
        if let Some(proxy) = self.proxies.machine(vm_id) {
            proxy.forget_wake();
        }
        // Nothing to record or ask of a machine that is already frozen.
        if vm.power_state() != PowerState::Paused {
            self.capture_before_pause(vm_id).await;
            if let Some(transport) = self.lifecycle.transport.get() {
                transport.close_tunnel(vm_id).await;
            } else {
                self.transport.close_tunnel(vm_id).await;
            }
            match self
                .retrying(&client, false, || client.vm_action(vm_id, VmAction::Pause))
                .await
            {
                Ok(operation) => {
                    self.record_pause(vm_id, operation.as_ref());
                    self.update_vm(vm_id, |vm| vm.desired_state = "stopped".into());
                    self.follow(&client, operation).await?;
                }
                Err(e) => {
                    // Already pausing or paused, which the check below settles.
                    let pauses = e.status() == Some(StatusCode::CONFLICT)
                        && (self.vm(&client, vm_id).await)
                            .is_ok_and(|vm| vm.desired_state == "stopped");
                    if !pauses {
                        if let Some(proxy) = self.proxies.machine(vm_id) {
                            proxy.pause_failed();
                        }
                        return Err(explain(e));
                    }
                }
            }
        }
        self.wait_for(&client, vm_id, PowerState::Paused).await?;
        Ok(PauseOutcome::Paused { vm_name })
    }

    /// Pauses every running or waking machine.
    pub async fn pause_all(&self, include_foreign_leased: bool) -> Result<PauseAllSummary> {
        let client = self.signed_in().await?;
        let vms = self
            .retrying(&client, true, || client.list_vms())
            .await
            .map_err(explain)?;
        let options = PauseOptions {
            include_foreign_leased,
            ..PauseOptions::default()
        };
        let pauses = self.awake(vms).into_iter().map(|vm| async move {
            let outcome = self.pause_machine_pipeline(&vm.id, options).await;
            (vm.name, outcome)
        });
        let mut summary = PauseAllSummary::default();
        for (vm_name, outcome) in join_all(pauses).await {
            match outcome {
                Ok(PauseOutcome::Paused { vm_name }) => summary.paused.push(vm_name),
                Ok(PauseOutcome::SkippedForeignLease(lease)) => summary.skipped_foreign.push(lease),
                Err(e) => summary.failed.push(PauseFailure {
                    vm_name,
                    error: format!("{e:#}"),
                }),
            }
        }
        Ok(summary)
    }

    /// The running machines Pause All would leave alone, to warn of before it is confirmed.
    pub async fn foreign_leases(&self) -> Vec<ForeignLease> {
        let vms = self.awake(self.cached_vms());
        let leases = vms.iter().map(|vm| self.foreign_lease(vm));
        join_all(leases).await.into_iter().flatten().collect()
    }

    /// Locking is free; unlocking needs the user's confirmation.
    pub async fn set_delete_lock(&self, vm_id: &str, locked: bool, confirmed: bool) -> Result<()> {
        if !locked && !confirmed {
            bail!("Unlocking the Delete Lock needs confirmation");
        }
        let client = self.signed_in().await?;
        self.retrying(&client, true, || client.set_locked(vm_id, locked))
            .await
            .map_err(explain)?;
        self.update_vm(vm_id, |vm| vm.locked = locked);
        Ok(())
    }

    /// Takes the machine out of the fleet and leaves the reaper to see it deleted.
    pub async fn delete_machine(&self, vm_id: &str, confirmed: bool) -> Result<()> {
        if !confirmed {
            bail!("Deleting a Machine needs confirmation");
        }
        let client = self.signed_in().await?;
        // Asked afresh: the lock may have been set elsewhere since the last poll.
        let vm = self.vm(&client, vm_id).await?;
        if vm.locked {
            bail!("{} has Delete Lock on; unlock it first", vm.name);
        }
        let requested_at = self.clock.now();
        self.store.update(|state| {
            // T3 Code can't be told to drop its entry, so the user is.
            if let Some(record) = state.machines.get(vm_id)
                && !record.proxy.client_tokens.is_empty()
            {
                state.t3_removals.insert(record.name.clone());
            }
            state.forget_machine(vm_id);
            state
                .pending_deletes
                .entry(vm_id.to_owned())
                .or_insert(PendingDelete {
                    vm_id: vm_id.to_owned(),
                    vm_name: vm.name,
                    requested_at,
                    warned_15m: false,
                });
            Ok(())
        })?;
        self.emit("fleet", &self.fleet());
        if let Some(transport) = self.lifecycle.transport.get() {
            transport.close_tunnel(vm_id).await;
        }
        self.proxies.stop(vm_id).await;
        self.clear_idle_nudge(vm_id);
        self.forget_pulls(|id, _| id == vm_id);
        self.lifecycle.reap.notify_one();
        Ok(())
    }

    /// The open tunnel to the machine, if there is one. Opens none.
    pub(crate) fn tunnel_endpoint(&self, vm_id: &str) -> Option<TunnelEndpoint> {
        match self.lifecycle.transport.get() {
            Some(transport) => transport.tunnel_endpoint(vm_id),
            None => Transport::tunnel_endpoint(&*self.transport, vm_id),
        }
    }

    fn awake(&self, vms: Vec<Vm>) -> Vec<Vm> {
        self.store.read(|state| {
            vms.into_iter()
                .filter(|vm| {
                    matches!(vm.power_state(), PowerState::Running | PowerState::Waking)
                        && !state.pending_deletes.contains_key(&vm.id)
                })
                .collect()
        })
    }

    async fn foreign_lease(&self, vm: &Vm) -> Option<ForeignLease> {
        let (host, label) = match self.leases.check_pause_allowed(&vm.name).await {
            LeaseCheck::Allowed => return None,
            LeaseCheck::LeasedElsewhere { host, label, .. } => (Some(host), label),
            LeaseCheck::Unknown => (None, String::new()),
        };
        Some(ForeignLease {
            vm_id: vm.id.clone(),
            vm_name: vm.name.clone(),
            host,
            label,
        })
    }

    /// Records a T3-Managed Machine's state while it can, and never holds up the pause.
    async fn capture_before_pause(&self, vm_id: &str) {
        if !self.store.read(|state| state.machines.contains_key(vm_id)) {
            return;
        }
        let tunnel_closed = self
            .lifecycle
            .transport
            .get()
            .is_some_and(|t| t.tunnel_endpoint(vm_id).is_none());
        let captured = match self.lifecycle.proxy.get() {
            _ if tunnel_closed => Err(anyhow!("no tunnel is open")),
            None => Err(anyhow!("there is no proxy to capture through")),
            Some(proxy) => tokio::select! {
                biased;
                captured = proxy.capture(vm_id) => captured,
                () = self.clock.sleep(CAPTURE_BUDGET) => Err(anyhow!("it took too long")),
            },
        };
        if let Err(e) = &captured {
            tracing::warn!("pausing {vm_id} without a Capture: {e:#}");
        }
        self.update_record(vm_id, |record| record.cache_stale = captured.is_err());
    }

    fn record_pause(&self, vm_id: &str, operation: Option<&Operation>) {
        let now = self.clock.now();
        self.update_record(vm_id, |record| {
            record.pause_op_id = operation.map(|o| o.id.clone());
            record.paused_at = Some(now);
        });
    }

    /// Bookkeeping that must not stop a pause when it cannot be saved.
    fn update_record(&self, vm_id: &str, change: impl FnOnce(&mut crate::store::MachineRecord)) {
        if !self.store.read(|state| state.machines.contains_key(vm_id)) {
            return;
        }
        let saved = self.store.update(|state| {
            if let Some(record) = state.machines.get_mut(vm_id) {
                change(record);
            }
            Ok(())
        });
        if let Err(e) = saved {
            tracing::warn!("could not save the record of {vm_id}: {e:#}");
        }
    }

    pub(crate) async fn signed_in(&self) -> Result<Arc<BrunyRestClient>> {
        self.client().await.context("Not signed in to Bruny")
    }

    pub(crate) async fn vm(&self, client: &Arc<BrunyRestClient>, vm_id: &str) -> Result<Vm> {
        self.retrying(client, true, || client.vm(vm_id))
            .await
            .map_err(explain)
    }

    /// Makes a request again when Bruny asks to slow down and, if `repeatable`, after other
    /// passing failures too. A rejected key leads back to onboarding.
    async fn retrying<T, F>(
        &self,
        client: &Arc<BrunyRestClient>,
        repeatable: bool,
        mut request: impl FnMut() -> F,
    ) -> Result<T, BrunyApiError>
    where
        F: Future<Output = Result<T, BrunyApiError>>,
    {
        let mut failures = 0;
        loop {
            let error = match request().await {
                Ok(answer) => return Ok(answer),
                Err(e) => e,
            };
            failures += 1;
            let again = matches!(error, BrunyApiError::RateLimited { .. })
                || (repeatable && error.is_transient());
            if !again || failures >= ATTEMPTS {
                self.reject_key(client, &error).await;
                return Err(error);
            }
            self.clock.sleep(backoff(failures, &error)).await;
        }
    }

    /// Long-polls an operation to its end. Fails only when Bruny says it failed: if it cannot be
    /// followed, the look at the machine afterwards decides.
    async fn follow(
        &self,
        client: &Arc<BrunyRestClient>,
        operation: Option<Operation>,
    ) -> Result<()> {
        let Some(mut operation) = operation else {
            return Ok(());
        };
        let deadline = self.clock.now() + OPERATION_DEADLINE;
        while !operation.is_finished() && self.clock.now() < deadline {
            operation = match self
                .retrying(client, true, || client.operation(&operation.id))
                .await
            {
                Ok(next) => next,
                Err(e) => {
                    tracing::warn!("could not follow {}: {e}", operation.kind);
                    return Ok(());
                }
            };
            if !operation.is_finished() {
                // In case the answer came at once rather than being held.
                self.clock.sleep(Duration::from_secs(1)).await;
            }
        }
        if operation.status == "failed" {
            let why = operation.error.and_then(|e| e.message.or(e.code));
            bail!(
                "Bruny could not {} the Machine: {}",
                operation.kind,
                why.as_deref().unwrap_or("no reason given")
            );
        }
        Ok(())
    }

    /// Looks at the machine until Bruny reports the state asked for.
    async fn wait_for(
        &self,
        client: &Arc<BrunyRestClient>,
        vm_id: &str,
        wanted: PowerState,
    ) -> Result<()> {
        let mut checks = 1;
        loop {
            let vm = self.vm(client, vm_id).await?;
            let (name, state) = (vm.name.clone(), vm.power_state());
            self.update_vm(vm_id, |known| *known = vm);
            if state == wanted {
                return Ok(());
            }
            if checks >= CHECKS {
                let wanted = if wanted == PowerState::Paused {
                    "Paused"
                } else {
                    "running"
                };
                bail!("{name} is still not {wanted}");
            }
            self.clock
                .sleep(Duration::from_secs(1 << (checks - 1).min(3)))
                .await;
            checks += 1;
        }
    }
}

/// 1s, 2s, 4s and so on, or as long as Bruny asked, a minute at most.
fn backoff(failures: u32, error: &BrunyApiError) -> Duration {
    error
        .retry_after()
        .unwrap_or_else(|| Duration::from_secs(1 << (failures - 1).min(5)))
        .min(Duration::from_secs(60))
}

/// Bruny's own explanation, where it gave one.
pub(crate) fn explain(error: BrunyApiError) -> anyhow::Error {
    match error.message() {
        Some(message) => anyhow::Error::from(error).context(message),
        None => error.into(),
    }
}
