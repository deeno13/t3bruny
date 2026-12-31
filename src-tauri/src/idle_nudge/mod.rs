//! Idle Nudge (ADR-0002): on Trial and unknown plans, asks whether to Pause a running Machine that
//! has been idle. It only ever asks: a Machine is paused when the user answers.

#[cfg(target_os = "macos")]
pub mod macos;

use crate::app::App;
use crate::bruny::{BrunyRestClient, PowerState, Vm, VmMetrics};
use crate::contracts::LeaseCheck;
use crate::idle_policy::PlanTier;
use crate::lifecycle::{PauseOptions, PauseOutcome};
use crate::provision::remote::{self, RemoteT3};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::future::join_all;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;

/// How often running Machines are looked at.
const EVERY: Duration = Duration::from_secs(5 * 60);
pub const DEFAULT_MINUTES: u32 = 15;
const SNOOZE: TimeDelta = TimeDelta::minutes(30);
/// Below this average CPU percentage a Machine is idle.
const IDLE_CPU: f64 = 5.0;
/// How far back one answer of Bruny's metrics reaches.
const METRICS_SPAN: TimeDelta = TimeDelta::minutes(15);
/// The first sample of a span comes up to this long after the span starts.
const SAMPLE_SLACK: TimeDelta = TimeDelta::minutes(1);
/// How long the `bruny exec` turn probe may take.
const PROBE_BUDGET: Duration = Duration::from_secs(45);
/// How long the turn probe over an open tunnel may take.
const TUNNEL_PROBE_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdleNudgeAction {
    PauseNow,
    Snooze30m,
    OpenApp,
    Dismissed,
    /// No answer to the nudge itself: notifications have been allowed or refused.
    PermissionChanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleNudgeEvent {
    pub vm_id: String,
    pub action: IdleNudgeAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationBackend {
    NativeMacOS,
    UnbundledFallback,
}

/// A question waiting for the user's answer.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleNudge {
    pub vm_id: String,
    pub vm_name: String,
    pub idle_minutes: i64,
}

impl IdleNudge {
    pub fn title(&self) -> String {
        let Self {
            vm_name,
            idle_minutes,
            ..
        } = self;
        format!("{vm_name} idle for {idle_minutes}m — Pause now?")
    }
}

/// Where Idle Nudges are delivered. No call may block.
pub trait IdleNudgeNotifier: Send + Sync {
    fn backend(&self) -> NotificationBackend;

    /// The user or the system refused notifications when one was last delivered.
    fn is_refused(&self) -> bool;

    /// Replaces the Machine's earlier nudge, if it is still there.
    fn deliver(&self, nudge: &IdleNudge);

    /// Says in the place of the Machine's nudge that the user's Pause failed, and offers it again.
    fn pause_failed(&self, vm_id: &str, title: &str, reason: &str);

    /// Takes back what was delivered about the Machine.
    fn clear(&self, vm_id: &str);
}

/// Asks a T3-Managed Machine whether an Active T3 Turn runs, without waking it. An error means
/// unknown.
#[async_trait]
pub trait TurnProbe: Send + Sync {
    async fn has_active_turn(&self, vm: &Vm) -> Result<bool>;
}

/// Runs on the main thread what it is given.
pub type MainThread = Box<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

/// The native notifier with **Pause** and **Snooze 30m**; `None` where there is none, such as in
/// an unbundled build or off macOS. To be called on the main thread.
pub fn install_native(
    main_thread: MainThread,
    events: mpsc::UnboundedSender<IdleNudgeEvent>,
) -> Option<Arc<dyn IdleNudgeNotifier>> {
    #[cfg(target_os = "macos")]
    {
        macos::install(main_thread, events)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (main_thread, events);
        None
    }
}

#[derive(Default)]
struct Idleness {
    /// Idle time before this does not count: a turn ran, or the Machine did not.
    since_at_least: Option<DateTime<Utc>>,
    /// Since when the CPU has been low, and when it was last seen to be.
    low: Option<(DateTime<Utc>, DateTime<Utc>)>,
    snoozed_until: Option<DateTime<Utc>>,
    nudge: Option<IdleNudge>,
    /// The user was told that their Pause failed.
    pause_failed: bool,
}

impl Idleness {
    /// Something delivered about the Machine may still be there.
    fn is_notified(&self) -> bool {
        self.nudge.is_some() || self.pause_failed
    }
}

#[derive(Default)]
pub struct IdleNudges {
    machines: Mutex<BTreeMap<String, Idleness>>,
    notifier: OnceLock<Arc<dyn IdleNudgeNotifier>>,
    probe: OnceLock<Arc<dyn TurnProbe>>,
}

impl IdleNudges {
    /// Once, at startup.
    pub fn set_notifier(&self, notifier: Arc<dyn IdleNudgeNotifier>) {
        let _ = self.notifier.set(notifier);
    }

    /// Once, at startup. Without it the machine itself is asked.
    pub fn set_probe(&self, probe: Arc<dyn TurnProbe>) {
        let _ = self.probe.set(probe);
    }

    pub(crate) fn notifications_refused(&self) -> bool {
        self.notifier.get().is_some_and(|n| n.is_refused())
    }

    fn take_back(&self, vm_id: &str) {
        if let Some(notifier) = self.notifier.get() {
            notifier.clear(vm_id);
        }
    }
}

impl App {
    pub async fn run_idle_nudges(&self) {
        loop {
            self.clock.sleep(EVERY).await;
            self.check_idle_machines().await;
        }
    }

    /// One look at every Machine an Idle Nudge could be about. With none running, asks Bruny
    /// nothing.
    pub async fn check_idle_machines(&self) {
        let running: Vec<Vm> = self
            .cached_vms()
            .into_iter()
            .filter(|vm| self.may_nudge(vm))
            .collect();
        if running.is_empty() {
            return;
        }
        let Some(client) = self.client().await else {
            return;
        };
        if self.effective_plan(&client).await != PlanTier::Trial {
            self.forget_idle_nudges();
            return;
        }
        let mut eligible = Vec::new();
        for vm in running {
            if self.leases.is_leased(&vm.name).await {
                // Leases that can't be read for a moment say nothing of a nudge already sent.
                if self.leases.check_pause_allowed(&vm.name).await != LeaseCheck::Unknown {
                    self.clear_idle_nudge(&vm.id);
                }
            } else {
                eligible.push(vm);
            }
        }
        join_all(eligible.iter().map(|vm| self.check_idle(&client, vm))).await;
    }

    /// Running, and neither under Stay Awake nor snoozed.
    fn may_nudge(&self, vm: &Vm) -> bool {
        let now = self.clock.now();
        let snoozed = self
            .idle_nudges
            .machines
            .lock()
            .unwrap()
            .get(&vm.id)
            .is_some_and(|m| m.snoozed_until.is_some_and(|until| now < until));
        let deleted = self
            .store
            .read(|state| state.pending_deletes.contains_key(&vm.id));
        vm.power_state() == PowerState::Running
            && !snoozed
            && !deleted
            && !self.is_stay_awake_active(&vm.id)
    }

    /// Whatever cannot be found out holds the nudge back until the next look.
    async fn check_idle(&self, client: &Arc<BrunyRestClient>, vm: &Vm) {
        let metrics = match client.get_vm_metrics(&vm.id).await {
            Ok(metrics) => metrics,
            Err(e) => {
                tracing::warn!("no Idle Nudge for {}: {e}", vm.name);
                self.reject_key(client, &e).await;
                return;
            }
        };
        let now = self.clock.now();
        let minutes = self.settings().idle_nudge_minutes.max(1);
        let window = TimeDelta::minutes(minutes.into());
        let Some((average, earliest)) = average_cpu(&metrics, now - window.min(METRICS_SPAN))
        else {
            return;
        };
        if average >= IDLE_CPU {
            self.restart_low(&vm.id);
            return;
        }
        let (since, nudged) = {
            let mut machines = self.idle_nudges.machines.lock().unwrap();
            let machine = machines.entry(vm.id.clone()).or_default();
            // Samples without a time count from now.
            let mut since = earliest.unwrap_or(now);
            // Low all along only if this look overlaps the last one.
            if let Some((before, seen)) = machine.low
                && now - seen <= METRICS_SPAN
            {
                since = since.min(before);
            }
            since = since.max(machine.since_at_least.unwrap_or(since));
            machine.low = Some((since, now));
            (since, machine.nudge.is_some())
        };
        // Also with a nudge out: its Pause would cut the turn off.
        if self
            .proxies
            .machine(&vm.id)
            .is_some_and(|p| p.sees_active_turn() == Some(true))
        {
            self.restart_idle_timer(&vm.id);
            return;
        }
        let idle = now - since;
        // Asked once for each stretch of idleness.
        if nudged || idle + SAMPLE_SLACK < window {
            return;
        }
        match client.get_vm(&vm.id).await {
            Ok(vm) if vm.power_state() == PowerState::Running => {}
            Ok(_) => return,
            Err(e) => {
                tracing::warn!("no Idle Nudge for {}: {e}", vm.name);
                self.reject_key(client, &e).await;
                return;
            }
        }
        if self.store.read(|state| state.machines.contains_key(&vm.id)) {
            match self.probe_turn(vm).await {
                Ok(false) => {}
                Ok(true) => {
                    self.restart_idle_timer(&vm.id);
                    return;
                }
                Err(e) => {
                    tracing::warn!("no Idle Nudge for {}: {e:#}", vm.name);
                    return;
                }
            }
        }
        // The probe takes a while, and the user may have acted since.
        let current = self
            .cached_vms()
            .into_iter()
            .find(|known| known.id == vm.id);
        if !current.is_some_and(|vm| self.may_nudge(&vm)) || self.leases.is_leased(&vm.name).await {
            return;
        }
        let nudge = IdleNudge {
            vm_id: vm.id.clone(),
            vm_name: vm.name.clone(),
            idle_minutes: idle.num_minutes().max(minutes.into()),
        };
        {
            let mut machines = self.idle_nudges.machines.lock().unwrap();
            let Some(machine) = machines.get_mut(&vm.id) else {
                return;
            };
            // Cleared since this look began.
            if machine.low.is_none() {
                return;
            }
            machine.nudge = Some(nudge.clone());
        }
        if let Some(notifier) = self.idle_nudges.notifier.get() {
            notifier.deliver(&nudge);
        }
        self.emit_idle_nudges();
    }

    async fn probe_turn(&self, vm: &Vm) -> Result<bool> {
        if let Some(probe) = self.idle_nudges.probe.get() {
            return probe.has_active_turn(vm).await;
        }
        if let Some(endpoint) = self.tunnel_endpoint(&vm.id) {
            let token = self
                .store
                .read(|state| state.machines.get(&vm.id)?.proxy.upstream_token.clone())
                .context("there is no token for the T3 server")?;
            let shell: Value = reqwest::Client::builder()
                // The token must not be handed to a proxy from the environment.
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?
                .get(format!("{endpoint}/api/orchestration/shell"))
                .bearer_auth(token)
                .header("x-t3-orchestration-protocol", "2")
                .timeout(TUNNEL_PROBE_TIMEOUT)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            return remote::active_turn(&shell).context("the T3 server did not list its threads");
        }
        let cli = self.cli().await.context("The bruny CLI is not installed")?;
        let remote = RemoteT3::new(&cli, vm);
        let probe = tokio::select! {
            biased;
            probe = remote.probe() => probe?,
            () = self.clock.sleep(PROBE_BUDGET) => bail!("the T3 turn probe took too long"),
        };
        probe
            .active_turn()
            .context("the T3 server did not list its threads")
    }

    pub fn pending_idle_nudges(&self) -> Vec<IdleNudge> {
        let machines = self.idle_nudges.machines.lock().unwrap();
        machines.values().filter_map(|m| m.nudge.clone()).collect()
    }

    fn emit_idle_nudges(&self) {
        self.emit("idleNudge", &self.pending_idle_nudges());
    }

    /// The user's answer to a nudge.
    pub async fn handle_idle_nudge_event(&self, event: IdleNudgeEvent) {
        match event.action {
            IdleNudgeAction::PauseNow => {
                if let Err(e) = self.pause_from_nudge(&event.vm_id).await {
                    tracing::warn!("could not pause {}: {e:#}", event.vm_id);
                    // A notification has room for the outermost reason only.
                    let reason = crate::process::redact(&e.to_string());
                    self.notify_pause_failed(&event.vm_id, &reason);
                }
            }
            IdleNudgeAction::Snooze30m => self.snooze_idle_nudge(&event.vm_id),
            // The shell opens the popover.
            IdleNudgeAction::OpenApp => {}
            IdleNudgeAction::PermissionChanged => self.emit_idle_policy(),
            IdleNudgeAction::Dismissed => tracing::debug!("Idle Nudge dismissed"),
        }
    }

    /// The notification is gone with the click, and the popover may be closed.
    fn notify_pause_failed(&self, vm_id: &str, reason: &str) {
        let Some(vm) = self.cached_vms().into_iter().find(|vm| vm.id == vm_id) else {
            return;
        };
        self.idle_nudges
            .machines
            .lock()
            .unwrap()
            .entry(vm_id.to_owned())
            .or_default()
            .pause_failed = true;
        if let Some(notifier) = self.idle_nudges.notifier.get() {
            notifier.pause_failed(vm_id, &format!("Couldn't pause {}", vm.name), reason);
        }
    }

    /// **Pause**, as the user chose on a nudge. A Machine another host leases, or may, stays
    /// running.
    pub async fn pause_from_nudge(&self, vm_id: &str) -> Result<()> {
        let outcome = self
            .pause_machine_pipeline(vm_id, PauseOptions::default())
            .await?;
        if let PauseOutcome::SkippedForeignLease(lease) = outcome {
            let Some(host) = lease.host else {
                // The nudge stays in the popover: the machine still runs, maybe unused.
                bail!("The Lease on {} could not be checked", lease.vm_name);
            };
            self.clear_idle_nudge(vm_id);
            bail!("{} is leased by {host}", lease.vm_name);
        }
        self.clear_idle_nudge(vm_id);
        Ok(())
    }

    /// **Snooze 30m**.
    pub fn snooze_idle_nudge(&self, vm_id: &str) {
        let until = self.clock.now() + SNOOZE;
        self.idle_nudges
            .machines
            .lock()
            .unwrap()
            .entry(vm_id.to_owned())
            .or_default()
            .snoozed_until = Some(until);
        self.clear_idle_nudge(vm_id);
    }

    /// Takes back the Machine's nudge, also one an earlier run of the app left behind.
    pub(crate) fn clear_idle_nudge(&self, vm_id: &str) {
        let had = self
            .idle_nudges
            .machines
            .lock()
            .unwrap()
            .get_mut(vm_id)
            .is_some_and(|m| {
                m.low = None;
                m.pause_failed = false;
                m.nudge.take().is_some()
            });
        self.idle_nudges.take_back(vm_id);
        if had {
            self.emit_idle_nudges();
        }
    }

    /// The idle time starts over from now.
    pub(crate) fn restart_idle_timer(&self, vm_id: &str) {
        let now = self.clock.now();
        self.idle_nudges
            .machines
            .lock()
            .unwrap()
            .entry(vm_id.to_owned())
            .or_default()
            .since_at_least = Some(now);
        self.clear_idle_nudge(vm_id);
    }

    /// The CPU is busy: whatever was idle before is over.
    fn restart_low(&self, vm_id: &str) {
        let tracked = self
            .idle_nudges
            .machines
            .lock()
            .unwrap()
            .get(vm_id)
            .is_some_and(|m| m.low.is_some() || m.is_notified());
        if tracked {
            self.clear_idle_nudge(vm_id);
        }
    }

    /// Drops what the fleet or the plan has made untrue.
    pub(crate) fn prune_idle_nudges(&self) {
        if self.idle_policy_state().effective_plan != PlanTier::Trial {
            self.forget_idle_nudges();
            return;
        }
        let now = self.clock.now();
        let vms = self.cached_vms();
        let mut gone = Vec::new();
        {
            let mut machines = self.idle_nudges.machines.lock().unwrap();
            for vm in &vms {
                let power = vm.power_state();
                if power == PowerState::Running {
                    continue;
                }
                // Kept while it does not run, so that it starts from here once it does.
                let machine = machines.entry(vm.id.clone()).or_default();
                machine.since_at_least = Some(now);
                machine.low = None;
                // A Machine stuck on its way to Paused is what the user was told of.
                let paused_after_all =
                    power == PowerState::Paused && std::mem::take(&mut machine.pause_failed);
                if machine.nudge.take().is_some() || paused_after_all {
                    gone.push(vm.id.clone());
                }
            }
            machines.retain(|id, machine| {
                let known = vms.iter().any(|vm| vm.id == *id);
                if !known && machine.is_notified() {
                    gone.push(id.clone());
                }
                known
            });
        }
        for vm_id in &gone {
            self.idle_nudges.take_back(vm_id);
        }
        if !gone.is_empty() {
            self.emit_idle_nudges();
        }
    }

    /// Drops everything, as when the account or the plan changes.
    pub(crate) fn forget_idle_nudges(&self) {
        let machines = std::mem::take(&mut *self.idle_nudges.machines.lock().unwrap());
        let mut had = false;
        for (vm_id, machine) in machines {
            if machine.is_notified() {
                had = true;
                self.idle_nudges.take_back(&vm_id);
            }
        }
        if had {
            self.emit_idle_nudges();
        }
    }
}

/// The average of the CPU samples from `from` on, and the time of the earliest of them. `None`
/// with no sample to go by.
fn average_cpu(metrics: &VmMetrics, from: DateTime<Utc>) -> Option<(f64, Option<DateTime<Utc>>)> {
    let samples: Vec<_> = metrics
        .cpu
        .iter()
        .filter(|p| p.timestamp.is_none_or(|at| at >= from))
        .collect();
    if samples.is_empty() {
        return None;
    }
    let average = samples.iter().map(|p| p.value).sum::<f64>() / samples.len() as f64;
    Some((average, samples.iter().filter_map(|p| p.timestamp).min()))
}
