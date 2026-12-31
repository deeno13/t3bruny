//! One T3-Managed Machine as its proxy sees it: how to reach it, and what is kept of it.

use super::auth::{self, Auth};
use super::cache::{CaptureManifest, Recordings};
use super::phase::{PhaseGate, ProxyPhase};
use super::queue::{Queue, UndeliveredMessage};
use super::turns::Turns;
use super::upstream::{Calls, Server};
use crate::bruny::{BrunyApiError, PowerState};
use crate::clock::SharedClock;
use crate::contracts::{ProxyRuntime, Transport, TransportError, TunnelEndpoint};
use crate::paths::AppPaths;
use crate::process::redact;
use crate::store::{MachineRecord, ProxyRecord, Store};
use anyhow::{Context, Result, ensure};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IDENTITY_TIMEOUT: Duration = Duration::from_secs(5);
/// How often and how far apart queued messages are tried on a machine just reached: its T3 server
/// may still be starting.
const DELIVERY_ATTEMPTS: u32 = 3;
const DELIVERY_RETRY: Duration = Duration::from_secs(1);

/// What every machine's proxy shares with the rest of the app.
#[derive(Clone)]
pub struct ProxyContext {
    pub transport: Arc<dyn Transport>,
    pub runtime: Arc<dyn ProxyRuntime>,
    pub store: Arc<Store>,
    pub clock: SharedClock,
    pub paths: AppPaths,
}

pub struct ProxyMachine {
    pub vm_id: String,
    pub auth: Auth,
    pub(super) http: reqwest::Client,
    pub(super) context: ProxyContext,
    pub(super) gate: PhaseGate,
    pub(super) recordings: Recordings,
    pub(super) queue: Queue,
    pub(super) turns: Mutex<Turns>,
    /// Held while the proxy goes live or stops being it, so that requests arriving together wake
    /// the machine once, and no tunnel closes under one that has just been reached.
    connecting: tokio::sync::Mutex<()>,
    /// Whether the machine is being woken, which can take a minute.
    waking: watch::Sender<bool>,
    /// How many wakes failed or were ruled out by a pause, and why the last one was. An attempt
    /// begun before that wakes nothing any more.
    failed_wakes: Mutex<(u64, String)>,
    /// Held during a Capture.
    pub(super) capturing: tokio::sync::Mutex<()>,
    stopped: watch::Sender<bool>,
}

/// How far to go to reach a machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Reach {
    /// Leaves a Paused machine asleep, and a tunnel closed on purpose closed.
    Look,
    /// Opens the tunnel again, but wakes nothing.
    Open,
    Wake,
}

/// Why a request did not get to the machine's T3 server.
#[derive(Debug)]
pub enum Unreachable {
    /// The machine does not run, and the request may not wake it.
    Asleep,
    WakeFailed(String),
    /// It may run, but its server was not reached.
    Failed(String),
}

impl ProxyMachine {
    pub fn new(vm_id: &str, context: ProxyContext) -> Result<Arc<Self>> {
        let http = reqwest::Client::builder()
            // The tunnel is on this computer: a proxy from the environment would be handed the
            // machine's token.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .build()?;
        Ok(Arc::new(Self {
            vm_id: vm_id.to_owned(),
            auth: Auth::new(context.clock.clone()),
            http,
            gate: PhaseGate::new(context.clock.clone(), context.runtime.power_state(vm_id)),
            recordings: Recordings::open(context.paths.recordings_dir(vm_id)),
            queue: Queue::load(context.paths.queue_file(vm_id)),
            turns: Mutex::default(),
            context,
            connecting: Default::default(),
            waking: watch::Sender::new(false),
            failed_wakes: Mutex::default(),
            capturing: Default::default(),
            stopped: watch::Sender::new(false),
        }))
    }

    pub fn clock(&self) -> &SharedClock {
        &self.context.clock
    }

    pub fn phase(&self) -> ProxyPhase {
        self.gate.phase()
    }

    /// What the last Capture holds.
    pub fn manifest(&self) -> Option<CaptureManifest> {
        let manifest = |capture: &super::cache::Capture| capture.manifest.clone();
        self.recordings.with(|r| r.capture.as_ref().map(manifest))
    }

    pub(super) fn has_capture(&self) -> bool {
        self.recordings.with(|r| r.capture.is_some())
    }

    /// The chat last active when the machine was captured, leaving out those of subagents.
    pub fn latest_thread(&self) -> Option<String> {
        self.recordings.with(|recorded| {
            let threads = recorded.capture.as_ref()?.shell["threads"].as_array()?;
            threads
                .iter()
                .filter(|thread| thread["lineage"]["relationshipToParent"] != "subagent")
                .filter_map(|thread| Some((thread["updatedAt"].as_str()?, thread["id"].as_str()?)))
                .max()
                .map(|(_, id)| id.to_owned())
        })
    }

    pub fn power_state(&self) -> Option<PowerState> {
        self.context.runtime.power_state(&self.vm_id)
    }

    /// `None` once the machine is deleted.
    pub fn record(&self) -> Option<MachineRecord> {
        let read = |state: &crate::store::State| state.machines.get(&self.vm_id).cloned();
        self.context.store.read(read)
    }

    /// Changes what the proxy keeps, saving it only if that made a difference.
    pub fn update(&self, change: impl Fn(&mut ProxyRecord)) -> Result<()> {
        let kept = self.record().context("the machine was deleted")?.proxy;
        let mut changed = kept.clone();
        change(&mut changed);
        if changed == kept {
            return Ok(());
        }
        self.context.store.update(|state| {
            let record = state.machines.get_mut(&self.vm_id);
            change(&mut record.context("the machine was deleted")?.proxy);
            Ok(())
        })
    }

    /// Whether the request carries a token this proxy issued.
    pub fn is_client(&self, headers: &HeaderMap) -> bool {
        auth::bearer(headers).is_some_and(|token| {
            self.context.store.read(|state| {
                let record = state.machines.get(&self.vm_id);
                record.is_some_and(|r| r.proxy.client_tokens.iter().any(|t| t == token))
            })
        })
    }

    /// The machine's T3 server, with a tunnel open to it. Unless `wake`, for what a person or an
    /// agent asked for, a Paused machine is not woken and a tunnel closed on purpose stays closed.
    /// Every message queued for the machine is there before this answers.
    pub async fn server(&self, wake: bool) -> Result<Server, Unreachable> {
        let reach = if wake { Reach::Wake } else { Reach::Look };
        self.reach(reach, self.failed_wakes()).await
    }

    /// `server` in a task of its own, for a request that may be given up: that must not end a wake
    /// halfway.
    pub(super) async fn server_apart(self: &Arc<Self>, wake: bool) -> Result<Server, Unreachable> {
        let m = self.clone();
        let reached = tokio::spawn(async move { m.server(wake).await }).await;
        reached.unwrap_or_else(|e| Err(Unreachable::Failed(e.to_string())))
    }

    /// `server` for a request that came when `failed_before` wakes had failed: once more did, it
    /// starts none.
    pub(super) async fn reach(
        &self,
        reach: Reach,
        failed_before: u64,
    ) -> Result<Server, Unreachable> {
        self.observe_power().await;
        if self.gate.is_live() {
            match self.tunnel().await {
                Ok(server) => return Ok(server),
                Err(Unreachable::Asleep) => self.gate.found_asleep(),
                Err(e) => {
                    self.gate.lost();
                    return Err(e);
                }
            }
        }
        // T3 Code retries its streams for as long as they are on screen: Bruny need not be asked
        // each time.
        let rests = reach == Reach::Look && self.gate.is_resting();
        if rests || reach != Reach::Wake && self.is_known_asleep() {
            return Err(Unreachable::Asleep);
        }
        self.reconnect(reach == Reach::Wake, failed_before).await
    }

    /// The tunnel to the machine's T3 server, opened if need be. Never wakes the machine.
    async fn tunnel(&self) -> Result<Server, Unreachable> {
        let token = self.upstream_token()?;
        let reached = self.context.transport.ensure_tunnel(&self.vm_id).await;
        let answered = match &reached {
            Ok(_) => true,
            // `wake` is up to its caller.
            Err(TransportError::NotRunning) => false,
            Err(TransportError::Failed(e)) => !is_unanswered(e),
        };
        if answered {
            // Bruny said that it runs: if it is Paused from here on, someone chose that.
            self.gate.wake_answered();
        }
        match reached {
            Ok(endpoint) => Ok(Server { endpoint, token }),
            Err(TransportError::NotRunning) => Err(Unreachable::Asleep),
            Err(TransportError::Failed(e)) => Err(Unreachable::Failed(redact(&e.to_string()))),
        }
    }

    pub(super) fn upstream_token(&self) -> Result<String, Unreachable> {
        let token = self.record().and_then(|r| r.proxy.upstream_token);
        token.ok_or_else(|| Unreachable::Failed("T3 Code is not set up on this machine yet".into()))
    }

    pub(super) fn failed_wakes(&self) -> u64 {
        self.failed_wakes.lock().unwrap().0
    }

    fn wake_failed(&self, why: &str) {
        let mut failed = self.failed_wakes.lock().unwrap();
        *failed = (failed.0 + 1, why.to_owned());
    }

    /// Reaches the machine and goes live, waking it first if `wake`, unless more than
    /// `failed_before` wakes failed by then.
    async fn reconnect(&self, wake: bool, failed_before: u64) -> Result<Server, Unreachable> {
        let mut waking = self.waking.subscribe();
        let connecting = tokio::select! {
            connecting = self.connecting.lock() => connecting,
            // What may not wake the machine does not wait for a wake either.
            _ = waking.wait_for(|waking| *waking), if !wake => return Err(Unreachable::Asleep),
        };
        self.reach_alone(connecting, wake, failed_before).await
    }

    /// Tries again to deliver the queued messages, waking the machine if one is still owed that.
    pub(super) async fn retry_queue(&self) -> Result<(), Unreachable> {
        // An attempt under way delivers them too, and may be the one Bruny refuses.
        let Ok(connecting) = self.connecting.try_lock() else {
            return Ok(());
        };
        let failed_before = self.failed_wakes();
        let wake = self.wake_asked_at().is_some();
        let reached = self.reach_alone(connecting, wake, failed_before).await;
        reached.map(|_| ())
    }

    /// `reconnect` for a caller that holds `connecting`.
    async fn reach_alone(
        &self,
        connecting: tokio::sync::MutexGuard<'_, ()>,
        wake: bool,
        failed_before: u64,
    ) -> Result<Server, Unreachable> {
        let reached = self.tunnel_or_wake(wake, failed_before).await;
        drop(connecting);
        if matches!(reached, Err(Unreachable::WakeFailed(_))) {
            // Only now do its messages count as waiting.
            self.context.runtime.queue_changed();
        }
        reached
    }

    async fn tunnel_or_wake(&self, wake: bool, failed_before: u64) -> Result<Server, Unreachable> {
        if self.gate.is_live() {
            return self.tunnel().await;
        }
        if self.is_known_asleep() {
            // A tunnel left from before a pause made elsewhere would pass for a running machine.
            self.close_tunnel().await;
        }
        let server = match self.tunnel().await {
            Err(Unreachable::Asleep) if wake => self.wake(failed_before).await?,
            Err(Unreachable::Asleep) => {
                self.gate.found_asleep();
                return Err(Unreachable::Asleep);
            }
            reached => reached?,
        };
        self.go_live(&server).await?;
        Ok(server)
    }

    async fn wake(&self, failed_before: u64) -> Result<Server, Unreachable> {
        /// Resets the flag even if the request that wakes the machine is given up.
        struct Waking<'a>(&'a watch::Sender<bool>);
        impl Drop for Waking<'_> {
            fn drop(&mut self) {
                self.0.send_replace(false);
            }
        }
        let (failed, why) = self.failed_wakes.lock().unwrap().clone();
        if failed != failed_before {
            return Err(Unreachable::WakeFailed(why));
        }
        let fail = |why: String| {
            self.wake_failed(&why);
            Unreachable::WakeFailed(why)
        };
        self.waking.send_replace(true);
        let _waking = Waking(&self.waking);
        tracing::info!("waking {} for T3 Code", self.vm_id);
        let woken = self.context.runtime.request_wake(&self.vm_id).await;
        if !woken.as_ref().is_err_and(is_unanswered) {
            self.gate.wake_answered();
        }
        woken.map_err(|e| fail(redact(&format!("{e:#}"))))?;
        self.tunnel().await.map_err(|e| match e {
            Unreachable::Asleep => fail("it stopped again".into()),
            e => e,
        })
    }

    /// Goes live once the machine has every queued message.
    async fn go_live(&self, server: &Server) -> Result<(), Unreachable> {
        let mut attempt = 1;
        loop {
            match self.deliver_queue(server).await {
                Ok(()) => {
                    // It may have changed while nothing was recorded of it.
                    self.changed();
                    let live = || self.gate.go_live(self.power_state());
                    if self.queue.go_live_if_empty(live) {
                        return Ok(());
                    }
                }
                Err(e) if attempt == DELIVERY_ATTEMPTS => {
                    self.close_tunnel().await;
                    let why = redact(&format!("queued messages were not delivered: {e:#}"));
                    return Err(Unreachable::Failed(why));
                }
                Err(_) => {
                    attempt += 1;
                    tokio::time::sleep(DELIVERY_RETRY).await;
                }
            }
        }
    }

    /// Hands the machine the queued commands, each once the one before was answered. One sent
    /// again because its answer was lost is still carried out once: T3 knows it by its
    /// `commandId`.
    async fn deliver_queue(&self, server: &Server) -> Result<()> {
        let Some(mut next) = self.queue.first() else {
            return Ok(());
        };
        let mut calls = Calls::one_by_one(server).await?;
        loop {
            let answer = calls.call("orchestration.dispatchCommand", next).await?;
            let refusal = answer.err().map(|refusal| redact(&refusal));
            if let Some(refusal) = &refusal {
                tracing::warn!("{} refused a queued command: {refusal}", self.vm_id);
            }
            self.queue.answered(refusal)?;
            self.context.runtime.queue_changed();
            match self.queue.first() {
                Some(command) => next = command,
                None => return Ok(()),
            }
        }
    }

    /// The messages the machine refused, and those that wait with nothing under way to deliver them.
    pub fn undelivered(&self) -> Vec<UndeliveredMessage> {
        let waiting = !self.gate.is_live()
            && self.wake_asked_at().is_none()
            && self.connecting.try_lock().is_ok();
        self.queue.undelivered(waiting)
    }

    /// The machine is being paused on purpose: no message sent and no attempt begun before
    /// that wakes it any more.
    pub fn forget_wake(&self) {
        self.gate.wake_answered();
        self.wake_failed("it was paused meanwhile");
    }

    pub fn dismiss_message(&self, id: &str) -> Result<()> {
        self.queue.dismiss(id)
    }

    /// Whether Bruny last reported it as anything but running.
    pub(super) fn is_known_asleep(&self) -> bool {
        self.power_state().is_some_and(|p| p != PowerState::Running)
    }

    /// Whether it does not run, as far as is known. One being woken still counts.
    pub(super) fn is_asleep(&self) -> bool {
        let paused = self.phase() == ProxyPhase::CachedWhilePaused;
        paused || !self.gate.is_live() && (self.is_known_asleep() || *self.waking.borrow())
    }

    /// Whether it is live or about to be, whoever asked for it.
    pub(super) fn is_within_reach(&self) -> bool {
        self.gate.is_live() || self.connecting.try_lock().is_err()
    }

    /// Takes in what Bruny reports by now.
    pub(super) async fn observe_power(&self) {
        if self.gate.report(self.power_state()) {
            let _connecting = self.connecting.lock().await;
            if !self.gate.is_live() {
                self.close_tunnel().await;
            }
        }
    }

    pub(super) async fn close_tunnel(&self) {
        self.context.transport.close_tunnel(&self.vm_id).await;
    }

    /// Leaves the machine alone and closes its tunnel, unless it was used since `idle_since`.
    pub(super) async fn tear_down(&self, idle_since: DateTime<Utc>) -> bool {
        let _connecting = self.connecting.lock().await;
        let rests = self.gate.rest_if_idle(idle_since);
        if rests {
            self.close_tunnel().await;
        }
        rests
    }

    /// Closes a tunnel the app opened for itself, unless T3 Code or more of the app's own work
    /// uses it by now.
    pub(crate) async fn close_unused_tunnel(&self) {
        let _connecting = self.connecting.lock().await;
        if self.gate.is_unused() {
            self.close_tunnel().await;
        }
    }

    /// Answers recorded so far may no longer describe the machine.
    pub(super) fn changed(&self) {
        self.recordings.with(|recorded| recorded.cache.epoch += 1);
    }

    /// Counts something a person or an agent does on the live machine, until the answer is
    /// dropped. `None`: it is not live, so the machine has to be reached first.
    pub(super) fn begin_action(self: &Arc<Self>) -> Option<Action> {
        self.gate.begin_action().then(|| {
            self.changed();
            Action(self.clone())
        })
    }

    /// The connection to the server at `endpoint` broke: the machine is not live any more, unless
    /// it was reached through another tunnel since.
    pub(super) fn lost_through(&self, endpoint: TunnelEndpoint) {
        let current = self.context.transport.tunnel_endpoint(&self.vm_id);
        if current.is_none_or(|current| current == endpoint) {
            self.gate.lost();
        }
    }

    /// Keeps the tunnel open for work of the app's own, live or not, until the answer is dropped.
    pub(crate) fn hold(self: &Arc<Self>) -> Action {
        self.gate.hold();
        Action(self.clone())
    }

    /// Closes the tunnel a server fell silent on, so the next request looks at the machine anew
    /// instead of finding the same tunnel. Leaves one opened since alone.
    pub(super) async fn drop_silent_tunnel(&self, endpoint: TunnelEndpoint) {
        let transport = &self.context.transport;
        if transport.tunnel_endpoint(&self.vm_id) == Some(endpoint) {
            tracing::warn!("{} fell silent; closing its tunnel", self.vm_id);
            self.close_tunnel().await;
        }
    }

    /// Asks the T3 server who it is and what the proxy's token may do there, and keeps the
    /// answers for while it cannot be asked. Never wakes the machine.
    pub(crate) async fn refresh_identity(&self) -> Result<()> {
        let server = match self.server(false).await {
            Ok(server) => server,
            Err(Unreachable::Asleep) => return Ok(()),
            Err(e) => anyhow::bail!("{e}"),
        };
        self.identify(&server).await.map(|_| ())
    }

    /// The descriptor of the T3 server, kept along with its session.
    pub(super) async fn identify(&self, server: &Server) -> Result<Value> {
        let (descriptor, session) = tokio::try_join!(
            self.get_json(server, "/.well-known/t3/environment"),
            self.get_json(server, "/api/auth/session"),
        )?;
        let id = descriptor["environmentId"].as_str();
        ensure!(id.is_some(), "the T3 server did not say which one it is");
        ensure!(
            session["authenticated"] == true,
            "the T3 server does not accept the proxy's token"
        );
        // T3 Code pinned the id it paired with, and refuses the machine under any other.
        let kept = self.record().and_then(|r| r.proxy.descriptor);
        ensure!(
            kept.is_none_or(|kept| kept["environmentId"].as_str() == id),
            "the T3 server is not the one T3 Code was paired with"
        );
        self.update(|proxy| {
            proxy.descriptor = Some(descriptor.clone());
            proxy.auth_session = Some(session.clone());
        })?;
        Ok(descriptor)
    }

    async fn get_json(&self, server: &Server, target: &str) -> Result<Value> {
        let request = self
            .http
            .get(server.url(target))
            .header(header::AUTHORIZATION, server.bearer()?)
            .timeout(IDENTITY_TIMEOUT);
        Ok(request.send().await?.error_for_status()?.json().await?)
    }

    /// Ends every socket and stream of the proxy, and its server.
    pub(super) fn stop(&self) {
        self.stopped.send_replace(true);
    }

    pub(super) fn stopped(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut stopped = self.stopped.subscribe();
        async move {
            let _ = stopped.wait_for(|stopped| *stopped).await;
        }
    }
}

/// Whether the connection to Bruny failed, rather than what was asked of it.
fn is_unanswered(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref(), Some(BrunyApiError::Http(_)))
}

/// Something under way on the machine that its tunnel stays open for.
pub(crate) struct Action(Arc<ProxyMachine>);

impl Drop for Action {
    fn drop(&mut self) {
        self.0.changed();
        self.0.gate.end_action();
    }
}

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Asleep => write!(f, "The machine is asleep"),
            Self::WakeFailed(why) => write!(f, "The machine could not wake: {why}"),
            Self::Failed(why) => write!(f, "The machine could not be reached: {why}"),
        }
    }
}

/// Always 503: T3 Code retries after it, and gives up after a 401, 403 or 404.
impl IntoResponse for Unreachable {
    fn into_response(self) -> Response {
        (StatusCode::SERVICE_UNAVAILABLE, self.to_string()).into_response()
    }
}
