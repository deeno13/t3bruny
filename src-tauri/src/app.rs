//! The app itself, free of Tauri so tests can run it: what it is connected to, what it knows, and
//! the polling that keeps that current.

use crate::bruny::{
    AuthEnv, AuthSource, BrunyApiError, BrunyCli, BrunyRestClient, Credentials, PowerState, Vm,
    auth,
};
use crate::catalog::CatalogCache;
use crate::clock::SharedClock;
use crate::connect::ConnectManager;
use crate::contracts::{LeaseGuard, ProxyRuntime};
use crate::cost::{self, BillingSummary};
use crate::events::EventsHub;
use crate::fleet::{Fleet, FleetView};
use crate::idle_nudge::IdleNudges;
use crate::idle_policy::{IdlePolicy, PlanTier};
use crate::launchers::LauncherHost;
use crate::lifecycle::Lifecycle;
use crate::paths::AppPaths;
use crate::poller::{self, Cadence};
use crate::process;
use crate::provision::Provisioning;
use crate::proxy::{ProxyContext, ProxyManager};
use crate::store::{MachineRecord, Settings, Store};
use crate::sync::Pulls;
use crate::telemetry::{self, ActivityItem, MetricsSnapshot, Telemetry};
use crate::transport::{BrunyAccess, PrivateSshTunnel, SshIdentity};
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::Serialize;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::watch;

const FLEET: Cadence = Cadence {
    open: Duration::from_secs(30),
    hidden: Duration::from_secs(60),
};
const EVENTS: Cadence = Cadence {
    open: Duration::from_secs(60),
    hidden: Duration::from_secs(120),
};
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(30);

/// Sends the UI a topic's new value; the topics are in `src/api/ipc.ts`.
pub type UiEmitter = Box<dyn Fn(&'static str, serde_json::Value) + Send + Sync>;

/// What is still missing before the fleet can be shown.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupView {
    pub cli_installed: bool,
    pub auth: AuthState,
    /// Where the API key came from, if there is one.
    pub auth_source: Option<AuthSource>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AuthState {
    #[default]
    Missing,
    /// Bruny did not accept the API key.
    Rejected,
    SignedIn,
}

#[derive(Default)]
struct Connection {
    cli: Option<BrunyCli>,
    client: Option<Arc<BrunyRestClient>>,
    auth: AuthState,
}

impl Connection {
    fn is_ready(&self) -> bool {
        self.cli.is_some() && self.auth == AuthState::SignedIn
    }

    fn view(&self) -> SetupView {
        SetupView {
            cli_installed: self.cli.is_some(),
            auth: self.auth,
            auth_source: self.client.as_ref().map(|c| c.credentials().source),
        }
    }
}

pub struct App {
    pub paths: AppPaths,
    pub clock: SharedClock,
    pub store: Arc<Store>,
    pub events: EventsHub,
    pub telemetry: Telemetry,
    pub leases: Arc<dyn LeaseGuard>,
    pub transport: Arc<PrivateSshTunnel>,
    pub proxies: ProxyManager,
    /// What the lifecycle actions use beyond Bruny itself.
    pub lifecycle: Lifecycle,
    pub catalog: CatalogCache,
    pub connect: ConnectManager,
    pub(crate) provisioning: Provisioning,
    /// Process/URL launcher hooks for developer launchers.
    pub launchers: LauncherHost,
    pub(crate) idle_policy: IdlePolicy,
    /// Trial Idle Nudges and what they are delivered through.
    pub idle_nudges: IdleNudges,
    pub(crate) env: AuthEnv,
    /// Held while looking for the CLI and credentials, so that happens once at a time.
    connection: tokio::sync::Mutex<Connection>,
    fleet: Mutex<Fleet>,
    pub(crate) pulls: Pulls,
    /// Held during a refresh, so an older answer never replaces a newer one.
    pub(crate) refreshing: tokio::sync::Mutex<()>,
    popover_open: watch::Sender<bool>,
    emit: UiEmitter,
}

impl App {
    pub fn new(
        paths: AppPaths,
        env: AuthEnv,
        clock: SharedClock,
        leases: Arc<dyn LeaseGuard>,
        emit: UiEmitter,
    ) -> Result<Arc<Self>> {
        let store = Arc::new(Store::open(paths.state_file())?);
        let identity = SshIdentity::new(&paths);
        let catalog = CatalogCache::new(&paths, clock.clone());
        Ok(Arc::new_cyclic(|app: &Weak<Self>| {
            let transport = Arc::new(PrivateSshTunnel::new("ssh", identity, app.clone()));
            let proxies = ProxyManager::new(ProxyContext {
                transport: transport.clone(),
                runtime: Arc::new(app.clone()),
                store: store.clone(),
                clock: clock.clone(),
                paths: paths.clone(),
            });
            Self {
                paths,
                clock,
                store,
                events: EventsHub::default(),
                telemetry: Telemetry::default(),
                leases,
                transport,
                proxies,
                lifecycle: Lifecycle::default(),
                catalog,
                connect: ConnectManager::default(),
                provisioning: Provisioning::default(),
                launchers: LauncherHost::default(),
                idle_policy: IdlePolicy::default(),
                idle_nudges: IdleNudges::default(),
                env,
                connection: Default::default(),
                fleet: Default::default(),
                pulls: Pulls::default(),
                refreshing: Default::default(),
                popover_open: watch::Sender::new(false),
                emit,
            }
        }))
    }

    /// Serves the proxies and polls for as long as the app runs.
    pub async fn run(self: Arc<Self>) {
        self.lifecycle.set_proxy(Arc::new(Arc::downgrade(&self)));
        self.proxies.start_all().await;
        let open = || self.popover_open.subscribe();
        let fleet = poller::run(self.clock.clone(), FLEET, open(), || self.refresh_fleet());
        let events = poller::run(self.clock.clone(), EVENTS, open(), || self.refresh_events());
        let metrics = telemetry::run_poller(
            self.clock.clone(),
            open(),
            self.telemetry.subscribe_selected(),
            |vm_id| self.telemetry.snapshot(vm_id).map(|s| s.fetched_at),
            |vm_id| self.refresh_metrics(vm_id),
        );
        tokio::join!(
            fleet,
            events,
            metrics,
            self.run_reaper(),
            self.run_stay_awake(),
            self.run_idle_nudges()
        );
    }

    pub fn set_popover_open(&self, open: bool) {
        self.popover_open
            .send_if_modified(|was| std::mem::replace(was, open) != open);
    }

    pub async fn setup(&self) -> SetupView {
        let mut connection = self.connection.lock().await;
        self.connect(&mut connection).await;
        connection.view()
    }

    /// Looks for the CLI and credentials again, trying even a key that was rejected before.
    pub async fn recheck_setup(&self) -> SetupView {
        {
            let mut connection = self.connection.lock().await;
            connection.cli = None;
            if connection.auth == AuthState::Rejected {
                connection.client = None;
            }
        }
        self.refresh_fleet().await;
        self.setup().await
    }

    /// Has the `bruny` CLI check and save the key. t3bruny itself never stores it.
    pub async fn sign_in(&self, api_key: &str) -> Result<SetupView> {
        let cli = self.cli().await.context("The bruny CLI is not installed")?;
        let login = cli.background_command("login", [""; 0]);
        process::run(login, api_key, SIGN_IN_TIMEOUT).await?;
        Ok(self.recheck_setup().await)
    }

    pub async fn cli(&self) -> Option<BrunyCli> {
        let mut connection = self.connection.lock().await;
        self.connect(&mut connection).await;
        connection.cli.clone()
    }

    /// The REST client, once the CLI and an accepted key are there.
    pub async fn client(&self) -> Option<Arc<BrunyRestClient>> {
        let mut connection = self.connection.lock().await;
        self.connect(&mut connection).await;
        connection.client.clone().filter(|_| connection.is_ready())
    }

    /// Picks up a CLI or key that has appeared since; nothing to do once both are there.
    async fn connect(&self, connection: &mut Connection) {
        if connection.is_ready() {
            return;
        }
        let before = connection.view();
        connection.cli = auth::locate_cli(&self.env, &self.paths).await;
        let found = auth::discover(&self.env, &self.paths, connection.cli.as_ref()).await;
        let current = connection.client.as_ref().map(|c| c.credentials());
        if found.as_ref() != current {
            self.sign_in_with(connection, found);
        }
        if connection.view() != before {
            self.emit("setup", &connection.view());
        }
    }

    /// Takes up a key `bruny login` has saved since the last one, as the CLI's own commands use it
    /// at once. No key found leaves things as they are: the config may be half written.
    async fn follow_cli_key(&self) {
        let mut connection = self.connection.lock().await;
        // Reading the config inside WSL would start a process on every poll.
        if !connection.is_ready() || matches!(connection.cli, Some(BrunyCli::Wsl { .. })) {
            return;
        }
        let current = connection.client.as_ref().map(|c| c.credentials());
        // The CLI uses `BRUNY_API_KEY` too, whatever its config says.
        if current.is_some_and(|c| c.source == AuthSource::Environment) {
            return;
        }
        let found = auth::discover(&self.env, &self.paths, connection.cli.as_ref()).await;
        if found.is_some() && found.as_ref() != current {
            self.sign_in_with(&mut connection, found);
            self.emit("setup", &connection.view());
        }
    }

    /// Replaces the key in use, and forgets what belonged to its account.
    fn sign_in_with(&self, connection: &mut Connection, found: Option<Credentials>) {
        connection.client = found
            .and_then(|c| BrunyRestClient::new(c).ok())
            .map(Arc::new);
        connection.auth = if connection.client.is_some() {
            AuthState::SignedIn
        } else {
            AuthState::Missing
        };
        *self.fleet.lock().unwrap() = Fleet::default();
        self.events.clear();
        self.telemetry.clear();
        self.idle_policy.clear();
        self.forget_idle_nudges();
        self.forget_pulls(|_, _| true);
    }

    pub fn fleet(&self) -> FleetView {
        let mut view = {
            let fleet = self.fleet.lock().unwrap();
            self.store.read(|state| fleet.view(state))
        };
        for machine in &mut view.machines {
            if let Some(proxy) = self.proxies.machine(&machine.id) {
                machine.cache_stale = proxy.shows_stale();
                machine.latest_thread = proxy.latest_thread();
                machine.undelivered = proxy.undelivered();
            }
        }
        view
    }

    /// Changes what is known of one machine until the next refresh, and tells the UI.
    pub(crate) fn update_vm(&self, vm_id: &str, change: impl FnOnce(&mut Vm)) {
        if let Some(vm) = self
            .fleet
            .lock()
            .unwrap()
            .vms
            .iter_mut()
            .find(|vm| vm.id == vm_id)
        {
            change(vm);
        }
        self.emit("fleet", &self.fleet());
        self.prune_idle_nudges();
    }

    /// Takes a list just fetched as the fleet. The caller holds `refreshing`.
    pub(crate) fn set_fleet(&self, vms: Vec<Vm>) {
        *self.fleet.lock().unwrap() = Fleet {
            vms,
            refreshed_at: Some(self.clock.now()),
            error: None,
        };
        self.prune_idle_nudges();
    }

    pub(crate) fn cached_vms(&self) -> Vec<Vm> {
        self.fleet.lock().unwrap().vms.clone()
    }

    /// Asks Bruny for the fleet, which wakes nothing. Answers how long to leave Bruny alone, if
    /// it said so.
    pub async fn refresh_fleet(&self) -> Option<Duration> {
        let _refreshing = self.refreshing.lock().await;
        self.follow_cli_key().await;
        let client = self.client().await?;
        let answer = client.list_vms().await;
        let listed = answer.is_ok();
        let retry_after = match answer {
            Ok(vms) => {
                self.set_fleet(vms);
                None
            }
            Err(e) => {
                tracing::warn!("could not refresh the fleet: {e}");
                let why = e.message().unwrap_or_else(|| e.to_string());
                self.fleet.lock().unwrap().error = Some(process::redact(&why));
                self.reject_key(&client, &e).await;
                e.retry_after()
            }
        };
        self.emit("fleet", &self.fleet());
        if listed {
            // The quota gauge needs the plan, which is asked for at most daily.
            self.effective_plan(&client).await;
        }
        self.emit("billing", &self.billing_summary());
        self.emit_idle_policy();
        retry_after
    }

    async fn refresh_events(&self) -> Option<Duration> {
        let client = self.client().await?;
        let since = self.proxies.oldest_capture();
        if let Some(error) = self.events.poll(&client, since).await.err() {
            tracing::warn!("could not refresh events: {error}");
            self.reject_key(&client, &error).await;
            return error.retry_after();
        }
        if self.proxies.check_events(&self.events.recent()) {
            self.emit("fleet", &self.fleet());
        }
        self.emit("billing", &self.billing_summary());
        None
    }

    async fn refresh_metrics(&self, vm_id: String) -> Option<Duration> {
        let Some(client) = self.client().await else {
            return Some(Duration::from_secs(5));
        };
        let (snapshot, retry_after) = match client.get_vm_metrics(&vm_id).await {
            Ok(metrics) => (
                MetricsSnapshot {
                    vm_id: vm_id.clone(),
                    metrics,
                    fetched_at: self.clock.now(),
                    error: None,
                },
                None,
            ),
            Err(e) => {
                tracing::warn!("could not refresh metrics for {vm_id}: {e}");
                self.reject_key(&client, &e).await;
                let previous = self
                    .telemetry
                    .snapshot(&vm_id)
                    .map(|s| s.metrics)
                    .unwrap_or_default();
                (
                    MetricsSnapshot {
                        vm_id: vm_id.clone(),
                        metrics: previous,
                        fetched_at: self.clock.now(),
                        error: Some(e.to_string()),
                    },
                    e.retry_after(),
                )
            }
        };
        self.telemetry.record(snapshot.clone());
        self.emit("telemetry", &snapshot);
        retry_after
    }

    pub fn get_vm_metrics(&self, vm_id: &str) -> Option<MetricsSnapshot> {
        self.telemetry.snapshot(vm_id)
    }

    pub fn watch_vm_metrics(&self, vm_id: Option<String>) -> Option<MetricsSnapshot> {
        let cached = vm_id.as_deref().and_then(|id| self.telemetry.snapshot(id));
        self.telemetry.set_selected_vm(vm_id);
        cached
    }

    pub fn activity(&self, vm_id: Option<&str>, limit: usize) -> Vec<ActivityItem> {
        telemetry::activity_from_events(&self.events.recent(), vm_id, limit)
    }

    pub fn billing_summary(&self) -> BillingSummary {
        let events = self.events.recent();
        let vms = self.fleet.lock().unwrap().vms.clone();
        let billing = self.settings().billing;
        let mut summary =
            cost::billing_summary(&events, &vms, &billing, self.clock.now(), &chrono::Local);
        // The gauge is of the Trial's quota; an unknown plan counts as Trial.
        summary.quota.show &= self.idle_policy_state().effective_plan == PlanTier::Trial;
        summary
    }

    /// After a 401, back to onboarding, unless another key has been picked up meanwhile.
    pub(crate) async fn reject_key(&self, client: &Arc<BrunyRestClient>, error: &BrunyApiError) {
        let mut connection = self.connection.lock().await;
        let current = connection
            .client
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(c, client));
        if matches!(error, BrunyApiError::Unauthorized) && current {
            connection.auth = AuthState::Rejected;
            self.emit("setup", &connection.view());
        }
    }

    pub fn settings(&self) -> Settings {
        self.store.read(|state| state.settings.clone())
    }

    pub fn save_settings(&self, settings: Settings) -> Result<()> {
        self.store.update(|state| {
            state.settings = settings;
            Ok(())
        })?;
        self.emit("settings", &self.settings());
        self.emit("billing", &self.billing_summary());
        self.emit_idle_policy();
        self.prune_idle_nudges();
        Ok(())
    }

    /// Tells the UI a topic's new value.
    pub fn emit<T: Serialize>(&self, topic: &'static str, value: &T) {
        match serde_json::to_value(value) {
            Ok(value) => (self.emit)(topic, value),
            Err(e) => tracing::error!("could not send {topic} to the UI: {e}"),
        }
    }
}

#[async_trait]
impl BrunyAccess for Weak<App> {
    async fn bruny(&self) -> Option<(Arc<BrunyRestClient>, BrunyCli)> {
        let app = self.upgrade()?;
        Some((app.client().await?, app.cli().await?))
    }
}

#[async_trait]
impl ProxyRuntime for Weak<App> {
    fn record(&self, vm_id: &str) -> Option<MachineRecord> {
        let app = self.upgrade()?;
        app.store.read(|state| state.machines.get(vm_id).cloned())
    }

    fn power_state(&self, vm_id: &str) -> Option<PowerState> {
        let app = self.upgrade()?;
        let fleet = app.fleet.lock().unwrap();
        let vm = fleet.vms.iter().find(|vm| vm.id == vm_id);
        vm.map(Vm::power_state)
    }

    fn has_active_turn(&self, vm_id: &str) -> bool {
        self.upgrade()
            .is_some_and(|app| app.proxies.has_active_turn(vm_id))
    }

    async fn capture(&self, vm_id: &str) -> Result<()> {
        let app = self.upgrade().context("t3bruny is quitting")?;
        app.proxies.capture(vm_id).await
    }

    async fn request_wake(&self, vm_id: &str) -> Result<()> {
        let app = self.upgrade().context("t3bruny is quitting")?;
        app.wake_machine(vm_id).await
    }

    fn queue_changed(&self) {
        if let Some(app) = self.upgrade() {
            app.emit("fleet", &app.fleet());
        }
    }
}
