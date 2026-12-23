//! One T3-Managed Machine as its proxy sees it: how to reach it, and what is kept of it.

use super::auth::{self, Auth};
use super::upstream::Server;
use crate::bruny::PowerState;
use crate::clock::SharedClock;
use crate::contracts::{ProxyRuntime, Transport, TransportError, TunnelEndpoint};
use crate::process::redact;
use crate::store::{MachineRecord, ProxyRecord, Store};
use anyhow::{Context, Result, ensure};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IDENTITY_TIMEOUT: Duration = Duration::from_secs(5);

/// What every machine's proxy shares with the rest of the app.
#[derive(Clone)]
pub struct ProxyContext {
    pub transport: Arc<dyn Transport>,
    pub runtime: Arc<dyn ProxyRuntime>,
    pub store: Arc<Store>,
    pub clock: SharedClock,
}

pub struct ProxyMachine {
    pub vm_id: String,
    pub auth: Auth,
    pub(super) http: reqwest::Client,
    context: ProxyContext,
    /// Held while waking the machine, so that requests arriving together wake it once.
    waking: tokio::sync::Mutex<()>,
    stopped: watch::Sender<bool>,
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
            context,
            waking: Default::default(),
            stopped: watch::Sender::new(false),
        }))
    }

    pub fn clock(&self) -> &SharedClock {
        &self.context.clock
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

    /// The machine's T3 server, with a tunnel open to it. A Paused machine is woken only if
    /// `wake`: for what a person or an agent asked for.
    pub async fn server(&self, wake: bool) -> Result<Server, Unreachable> {
        let token = self.record().and_then(|r| r.proxy.upstream_token);
        let token = token.ok_or_else(|| {
            Unreachable::Failed("T3 Code is not set up on this machine yet".into())
        })?;
        let endpoint = if wake {
            self.wake().await
        } else if self.is_known_asleep() {
            // T3 Code retries its streams for as long as they are on screen: Bruny need not be
            // asked each time.
            Err(Unreachable::Asleep)
        } else {
            self.tunnel().await
        }?;
        Ok(Server { endpoint, token })
    }

    async fn tunnel(&self) -> Result<TunnelEndpoint, Unreachable> {
        let tunnel = self.context.transport.ensure_tunnel(&self.vm_id).await;
        tunnel.map_err(|e| match e {
            TransportError::NotRunning => Unreachable::Asleep,
            TransportError::Failed(e) => Unreachable::Failed(redact(&e.to_string())),
        })
    }

    async fn wake(&self) -> Result<TunnelEndpoint, Unreachable> {
        let _waking = self.waking.lock().await;
        if self.is_known_asleep() {
            // A tunnel left from before a pause made elsewhere would pass for a running machine.
            self.context.transport.close_tunnel(&self.vm_id).await;
        }
        match self.tunnel().await {
            Err(Unreachable::Asleep) => {}
            reached => return reached,
        }
        tracing::info!("waking {} for T3 Code", self.vm_id);
        let woken = self.context.runtime.request_wake(&self.vm_id).await;
        woken.map_err(|e| Unreachable::WakeFailed(redact(&format!("{e:#}"))))?;
        self.tunnel().await.map_err(|e| match e {
            Unreachable::Asleep => Unreachable::WakeFailed("it stopped again".into()),
            e => e,
        })
    }

    /// Whether Bruny last reported it as anything but running.
    fn is_known_asleep(&self) -> bool {
        self.power_state().is_some_and(|p| p != PowerState::Running)
    }

    /// Closes the tunnel a server fell silent on, so the next request looks at the machine anew
    /// instead of finding the same tunnel. Leaves one opened since alone.
    pub(super) async fn drop_silent_tunnel(&self, endpoint: TunnelEndpoint) {
        let transport = &self.context.transport;
        if transport.tunnel_endpoint(&self.vm_id) == Some(endpoint) {
            tracing::warn!("{} fell silent; closing its tunnel", self.vm_id);
            transport.close_tunnel(&self.vm_id).await;
        }
    }

    /// Asks the T3 server who it is and what the proxy's token may do there, and keeps the
    /// answers for while it cannot be asked. Never wakes the machine.
    pub(super) async fn refresh_identity(&self) -> Result<()> {
        let server = match self.server(false).await {
            Ok(server) => server,
            Err(Unreachable::Asleep) => return Ok(()),
            Err(e) => anyhow::bail!("{e}"),
        };
        let (descriptor, session) = tokio::try_join!(
            self.get_json(&server, "/.well-known/t3/environment"),
            self.get_json(&server, "/api/auth/session"),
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
        })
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
