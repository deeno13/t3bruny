use crate::support::{KEY, MockBruny, page, vm};
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::app::{App, AuthState};
use t3bruny_lib::bruny::{AuthEnv, PowerState};
use t3bruny_lib::clock::{Clock, FakeClock, SharedClock};
use t3bruny_lib::contracts::{
    LeaseCheck, LeaseGuard, ProxyRuntime, Transport, TransportError, TunnelEndpoint,
};
use t3bruny_lib::lifecycle::{PauseOptions, PauseOutcome};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::store::MachineRecord;

/// Sleeps end at once, having moved time on, so backoffs can be read instead of waited for.
struct SkippingClock {
    now: Mutex<DateTime<Utc>>,
    slept: Mutex<Vec<u64>>,
}

#[async_trait]
impl Clock for SkippingClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }

    async fn sleep(&self, duration: Duration) {
        self.slept.lock().unwrap().push(duration.as_secs());
        *self.now.lock().unwrap() += duration;
    }
}

fn skipping() -> Arc<SkippingClock> {
    Arc::new(SkippingClock {
        now: Mutex::new(DateTime::UNIX_EPOCH),
        slept: Mutex::default(),
    })
}

/// `worker-01` is leased by another host.
struct Pool;

#[async_trait]
impl LeaseGuard for Pool {
    async fn check_pause_allowed(&self, vm_name: &str) -> LeaseCheck {
        if vm_name != "worker-01" {
            return LeaseCheck::Allowed;
        }
        LeaseCheck::LeasedElsewhere {
            host: "mac-mini".into(),
            label: "ci".into(),
            expires_at: DateTime::UNIX_EPOCH,
        }
    }

    async fn is_leased(&self, vm_name: &str) -> bool {
        vm_name == "worker-01"
    }
}

#[derive(Clone, Copy)]
enum Capture {
    Works,
    Fails,
    Hangs,
}

/// A proxy and its tunnel that write down what is asked of them, next to Bruny's requests.
struct Proxy {
    capture: Capture,
    tunnel_open: bool,
    bruny: Arc<MockBruny>,
    log: Mutex<Vec<String>>,
}

impl Proxy {
    fn note(&self, what: &str) {
        let requests = self.bruny.requests();
        let paused = requests.iter().any(|r| r.starts_with("POST"));
        let when = if paused { "after" } else { "before" };
        self.log.lock().unwrap().push(format!("{what} {when} POST"));
    }
}

#[async_trait]
impl ProxyRuntime for Proxy {
    fn record(&self, _: &str) -> Option<MachineRecord> {
        None
    }
    fn power_state(&self, _: &str) -> Option<PowerState> {
        None
    }
    fn has_active_turn(&self, _: &str) -> bool {
        false
    }
    async fn capture(&self, _: &str) -> anyhow::Result<()> {
        self.note("capture");
        match self.capture {
            Capture::Works => Ok(()),
            Capture::Fails => anyhow::bail!("the tunnel dropped"),
            Capture::Hangs => std::future::pending().await,
        }
    }
    async fn request_wake(&self, _: &str) -> anyhow::Result<()> {
        unreachable!("a pause never wakes")
    }
}

#[async_trait]
impl Transport for Proxy {
    async fn ensure_tunnel(&self, _: &str) -> Result<TunnelEndpoint, TransportError> {
        unreachable!("a pause never opens a tunnel")
    }
    async fn close_tunnel(&self, _: &str) {
        self.note("close");
    }
    fn tunnel_endpoint(&self, _: &str) -> Option<TunnelEndpoint> {
        self.tunnel_open.then_some(TunnelEndpoint { port: 42700 })
    }
}

pub struct Desktop {
    pub bruny: Arc<MockBruny>,
    pub root: tempfile::TempDir,
    pub app: Arc<App>,
}

/// Signed in as the CLI's config file says, which also has the mock's address.
fn open(root: &tempfile::TempDir, clock: SharedClock) -> Arc<App> {
    App::new(
        AppPaths::under(root.path()),
        AuthEnv::default(),
        clock,
        Arc::new(Pool),
        Box::new(|_, _| {}),
    )
    .unwrap()
}

impl Desktop {
    pub async fn new(clock: SharedClock) -> Self {
        let bruny = Arc::new(MockBruny::start().await);
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(root.path());
        std::fs::create_dir_all(paths.bruny_cli_config().parent().unwrap()).unwrap();
        std::fs::write(
            paths.bruny_cli_config(),
            json!({ "url": bruny.url, "api_key": KEY }).to_string(),
        )
        .unwrap();
        // Only has to be there for the app to count the CLI as installed.
        crate::support::fake_cli(&root.path().join("bin"), "exit 0");
        let app = open(&root, clock);
        assert_eq!(app.setup().await.auth, AuthState::SignedIn);
        Self { bruny, root, app }
    }

    fn proxy(&self, capture: Capture, tunnel_open: bool) -> Arc<Proxy> {
        let proxy = Arc::new(Proxy {
            capture,
            tunnel_open,
            bruny: self.bruny.clone(),
            log: Mutex::default(),
        });
        self.app.lifecycle.set_proxy(proxy.clone());
        self.app.lifecycle.set_transport(proxy.clone());
        proxy
    }

    pub fn record(&self, vm_id: &str) -> MachineRecord {
        self.app.store.read(|s| s.machines[vm_id].clone())
    }

    /// A machine that runs until it is paused.
    pub fn pausable(&self, id: &str, name: &str) {
        let path = format!("/v1/vms/{id}");
        self.bruny.then(&path, 200, vm(id, name, "running"));
        self.bruny.on(&path, 200, vm(id, name, "stopped"));
        self.bruny.on(
            &format!("/v1/vms/{id}/actions"),
            200,
            json!({ "vm": vm(id, name, "running"), "operation": operation("op-1", "pause", "running") }),
        );
        self.bruny.on(
            "/v1/operations/op-1?wait=20",
            200,
            operation("op-1", "pause", "succeeded"),
        );
    }
}

fn operation(id: &str, kind: &str, status: &str) -> Value {
    json!({ "id": id, "kind": kind, "status": status, "vm_id": "vm-1", "error": null })
}

pub const PAUSE: PauseOptions = PauseOptions {
    include_foreign_leased: false,
    include_unchecked: false,
};

fn paused(name: &str) -> PauseOutcome {
    PauseOutcome::Paused {
        vm_name: name.into(),
    }
}

#[tokio::test]
async fn wake_resumes_and_long_polls_to_the_end() {
    let clock = skipping();
    let desktop = Desktop::new(clock.clone()).await;
    let bruny = &desktop.bruny;
    let mut off = vm("vm-1", "calm-otter", "running");
    off["auto_wake"] = json!(false);
    bruny.on("/v1/vms/vm-1", 200, off);
    bruny.on(
        "/v1/vms/vm-1/actions",
        200,
        json!({ "operation": operation("op-9", "resume", "pending") }),
    );
    let poll = "/v1/operations/op-9?wait=20";
    bruny.then(poll, 429, json!({}));
    bruny.then(poll, 503, json!({}));
    bruny.then(poll, 200, operation("op-9", "resume", "running"));
    bruny.on(poll, 200, operation("op-9", "resume", "succeeded"));

    desktop.app.wake_machine("vm-1").await.unwrap();

    assert_eq!(
        bruny.bodies("POST /v1/vms/vm-1/actions"),
        [json!({ "action": "resume" }).to_string()]
    );
    assert_eq!(bruny.count(&format!("GET {poll}")), 4);
    assert!(bruny.requests().iter().all(|r| !r.contains("/wake")));
    // Retry-After capped at a minute, then doubling, then the pause between answers.
    assert_eq!(*clock.slept.lock().unwrap(), [60, 2, 1]);
}

#[tokio::test]
async fn a_failed_operation_is_reported_and_a_401_leads_to_onboarding() {
    let desktop = Desktop::new(skipping()).await;
    let bruny = &desktop.bruny;
    let mut failed = operation("op-9", "resume", "failed");
    failed["error"] = json!({ "code": "no_capacity", "message": "The region is full." });
    bruny.on("/v1/vms/vm-1/actions", 200, json!({ "operation": failed }));
    let error = desktop.app.wake_machine("vm-1").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Bruny could not resume the Machine: The region is full."
    );

    bruny.on("/v1/vms/vm-1/actions", 401, json!({}));
    assert!(desktop.app.wake_machine("vm-1").await.is_err());
    assert_eq!(desktop.app.setup().await.auth, AuthState::Rejected);
}

#[tokio::test]
async fn pause_captures_closes_pauses_and_verifies() {
    let desktop = Desktop::new(skipping()).await;
    desktop.pausable("vm-1", "calm-otter");
    desktop.app.store.add_machine("vm-1", "calm-otter").unwrap();
    let proxy = desktop.proxy(Capture::Works, true);

    let outcome = desktop.app.pause_machine_pipeline("vm-1", PAUSE).await;

    assert_eq!(outcome.unwrap(), paused("calm-otter"));
    assert_eq!(
        *proxy.log.lock().unwrap(),
        ["capture before POST", "close before POST"]
    );
    assert_eq!(
        desktop.bruny.requests(),
        [
            "GET /v1/vms/vm-1",
            "POST /v1/vms/vm-1/actions",
            "GET /v1/operations/op-1?wait=20",
            "GET /v1/vms/vm-1",
        ]
    );
    let record = desktop.record("vm-1");
    assert_eq!(record.pause_op_id.as_deref(), Some("op-1"));
    assert_eq!(record.paused_at, Some(DateTime::UNIX_EPOCH));
    assert!(!record.cache_stale);
}

#[tokio::test]
async fn pause_goes_ahead_and_marks_the_cache_stale_without_a_capture() {
    for (capture, tunnel_open, captured) in [
        (Capture::Fails, true, true),
        (Capture::Hangs, true, true),
        (Capture::Works, false, false),
    ] {
        let clock = skipping();
        let desktop = Desktop::new(clock.clone()).await;
        desktop.pausable("vm-1", "calm-otter");
        desktop.app.store.add_machine("vm-1", "calm-otter").unwrap();
        let proxy = desktop.proxy(capture, tunnel_open);

        let outcome = desktop.app.pause_machine_pipeline("vm-1", PAUSE).await;

        assert_eq!(outcome.unwrap(), paused("calm-otter"));
        assert!(desktop.record("vm-1").cache_stale);
        assert_eq!(proxy.log.lock().unwrap().len(), 1 + usize::from(captured));
        if matches!(capture, Capture::Hangs) {
            assert_eq!(clock.slept.lock().unwrap().first(), Some(&12));
        }
    }
}

#[tokio::test]
async fn a_capture_gets_the_whole_12_seconds() {
    let clock = FakeClock::new(DateTime::UNIX_EPOCH);
    let desktop = Desktop::new(clock.clone()).await;
    desktop.pausable("vm-1", "calm-otter");
    desktop.app.store.add_machine("vm-1", "calm-otter").unwrap();
    let proxy = desktop.proxy(Capture::Hangs, true);
    let app = desktop.app.clone();
    let pause = tokio::spawn(async move { app.pause_machine_pipeline("vm-1", PAUSE).await });
    crate::support::until("the capture", || !proxy.log.lock().unwrap().is_empty()).await;

    clock.advance(Duration::from_secs(11));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-1/actions"), 0);
    clock.advance(Duration::from_secs(1));
    assert_eq!(pause.await.unwrap().unwrap(), paused("calm-otter"));
}

#[tokio::test]
async fn a_foreign_lease_is_skipped_unless_overridden() {
    let desktop = Desktop::new(skipping()).await;
    desktop.pausable("vm-1", "worker-01");

    let outcome = desktop
        .app
        .pause_machine_pipeline("vm-1", PAUSE)
        .await
        .unwrap();
    // As `src/types/lifecycle.ts` reads it.
    assert_eq!(
        serde_json::to_value(outcome).unwrap(),
        json!({
            "kind": "skippedForeignLease",
            "vmId": "vm-1",
            "vmName": "worker-01",
            "host": "mac-mini",
            "label": "ci"
        })
    );
    assert_eq!(desktop.bruny.requests(), ["GET /v1/vms/vm-1"]);

    desktop.pausable("vm-1", "worker-01");
    let options = PauseOptions {
        include_foreign_leased: true,
        ..PauseOptions::default()
    };
    let outcome = desktop.app.pause_machine_pipeline("vm-1", options).await;
    assert_eq!(outcome.unwrap(), paused("worker-01"));
}

#[tokio::test]
async fn a_pause_is_only_done_once_the_machine_is_stopped() {
    let desktop = Desktop::new(skipping()).await;
    desktop.pausable("vm-1", "calm-otter");
    desktop
        .bruny
        .on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "running"));
    let error = desktop
        .app
        .pause_machine_pipeline("vm-1", PAUSE)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "calm-otter is still not Paused");
}

#[tokio::test]
async fn pause_all_covers_the_running_machines_and_sums_up() {
    let desktop = Desktop::new(skipping()).await;
    let bruny = &desktop.bruny;
    bruny.on(
        "/v1/vms",
        200,
        page(
            vec![
                vm("vm-1", "calm-otter", "running"),
                vm("vm-2", "worker-01", "running"),
                vm("vm-3", "brave-heron", "stopped"),
                vm("vm-4", "zesty-lynx", "running"),
            ],
            None,
        ),
    );
    desktop.app.refresh_fleet().await;
    desktop.pausable("vm-1", "calm-otter");
    bruny.on("/v1/vms/vm-2", 200, vm("vm-2", "worker-01", "running"));
    bruny.on("/v1/vms/vm-4", 200, vm("vm-4", "zesty-lynx", "running"));
    bruny.on(
        "/v1/vms/vm-4/actions",
        409,
        json!({ "error": { "code": "invalid_state", "message": "It is busy." } }),
    );
    let leases = desktop.app.foreign_leases().await;
    assert_eq!(leases.len(), 1);

    let summary = desktop.app.pause_all(false).await.unwrap();

    assert_eq!(summary.paused, ["calm-otter"]);
    assert_eq!(summary.skipped_foreign, leases);
    assert_eq!(summary.failed.len(), 1);
    assert_eq!(summary.failed[0].vm_name, "zesty-lynx");
    assert!(summary.failed[0].error.starts_with("It is busy."));
    assert!(bruny.requests().iter().all(|r| !r.contains("vm-3")));
}

#[tokio::test]
async fn unlocking_needs_confirmation() {
    let desktop = Desktop::new(skipping()).await;
    let bruny = &desktop.bruny;
    bruny.on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "stopped"));

    assert!(
        desktop
            .app
            .set_delete_lock("vm-1", false, false)
            .await
            .is_err()
    );
    assert!(bruny.requests().is_empty());

    desktop
        .app
        .set_delete_lock("vm-1", true, false)
        .await
        .unwrap();
    desktop
        .app
        .set_delete_lock("vm-1", false, true)
        .await
        .unwrap();
    assert_eq!(
        bruny.bodies("PATCH /v1/vms/vm-1"),
        [
            json!({ "locked": true }).to_string(),
            json!({ "locked": false }).to_string()
        ]
    );
}

#[tokio::test]
async fn delete_needs_confirmation_and_no_lock() {
    let desktop = Desktop::new(skipping()).await;
    let bruny = &desktop.bruny;
    let mut locked = vm("vm-1", "calm-otter", "stopped");
    locked["locked"] = json!(true);
    bruny.on("/v1/vms/vm-1", 200, locked);
    desktop.app.store.add_machine("vm-1", "calm-otter").unwrap();

    assert!(desktop.app.delete_machine("vm-1", false).await.is_err());
    let error = desktop.app.delete_machine("vm-1", true).await.unwrap_err();
    assert!(error.to_string().contains("Delete Lock"));
    assert_eq!(bruny.requests(), ["GET /v1/vms/vm-1"]);
    assert_eq!(desktop.record("vm-1").local_port, 42700);
}

#[tokio::test]
async fn the_reaper_retries_across_restarts_and_warns_after_15_minutes() {
    let clock = skipping();
    let desktop = Desktop::new(clock.clone()).await;
    let bruny = &desktop.bruny;
    let listed = page(vec![vm("vm-1", "calm-otter", "stopped")], None);
    bruny.on("/v1/vms", 200, listed.clone());
    bruny.on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "stopped"));
    desktop.app.store.add_machine("vm-1", "calm-otter").unwrap();
    desktop.app.refresh_fleet().await;

    desktop.app.delete_machine("vm-1", true).await.unwrap();
    assert!(desktop.app.fleet().machines.is_empty());
    desktop.app.store.read(|state| {
        assert!(state.machines.is_empty());
        assert!(state.retired_ports.contains(&42700));
    });

    // Restart: Bruny fails the delete and the list, so nothing may be forgotten.
    let app = open(&desktop.root, clock.clone());
    bruny.on("/v1/vms/vm-1", 503, json!({}));
    bruny.on("/v1/vms", 503, json!({}));
    app.reap_deletes().await;
    assert!(app.store.read(|s| s.pending_deletes.contains_key("vm-1")));
    assert!(app.fleet().cleanup_warnings.is_empty());

    bruny.on("/v1/vms", 200, listed);
    *clock.now.lock().unwrap() += TimeDelta::minutes(15);
    app.reap_deletes().await;
    assert_eq!(app.fleet().cleanup_warnings, ["calm-otter"]);
    assert!(app.fleet().machines.is_empty());

    // Already gone counts as deleted, once the list agrees.
    bruny.on("/v1/vms/vm-1", 404, json!({}));
    bruny.on("/v1/vms", 200, page(vec![], None));
    app.reap_deletes().await;
    assert!(app.store.read(|s| s.pending_deletes.is_empty()));
    assert!(app.fleet().cleanup_warnings.is_empty());
    assert_eq!(bruny.count("DELETE /v1/vms/vm-1"), 3);
}

#[tokio::test]
async fn the_reaper_runs_on_launch_and_every_minute() {
    let clock = FakeClock::new(DateTime::UNIX_EPOCH);
    let desktop = Desktop::new(clock.clone()).await;
    let bruny = &desktop.bruny;
    bruny.on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "stopped"));
    bruny.on(
        "/v1/vms",
        200,
        page(vec![vm("vm-1", "calm-otter", "stopped")], None),
    );
    desktop.app.delete_machine("vm-1", true).await.unwrap();
    let app = open(&desktop.root, clock.clone());
    tokio::spawn(async move { app.run_reaper().await });
    let deletes = |n| move || bruny.count("DELETE /v1/vms/vm-1") == n;
    crate::support::until("the delete on launch", deletes(1)).await;
    crate::support::until("the list", || bruny.count("GET /v1/vms") == 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    clock.advance(Duration::from_secs(60));
    crate::support::until("the next delete", deletes(2)).await;
}
