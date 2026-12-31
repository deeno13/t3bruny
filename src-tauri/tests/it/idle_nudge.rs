use crate::connect::tcp_forward_ssh_script;
use crate::support::{KEY, MockBruny, page, until, vm};
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::app::App;
use t3bruny_lib::bruny::{AuthEnv, Vm};
use t3bruny_lib::clock::{Clock, FakeClock};
use t3bruny_lib::contracts::{LeaseCheck, LeaseGuard, Transport, TransportError, TunnelEndpoint};
use t3bruny_lib::idle_nudge::{
    IdleNudge, IdleNudgeAction, IdleNudgeEvent, IdleNudgeNotifier, NotificationBackend, TurnProbe,
};
use t3bruny_lib::idle_policy::PlanTierOverride;
use t3bruny_lib::paths::AppPaths;

const PLAIN: &str = "vm-1";
const MANAGED: &str = "vm-2";
const MINUTE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Pool {
    leased: AtomicBool,
    /// Its Leases cannot be read.
    unchecked: AtomicBool,
}

#[async_trait]
impl LeaseGuard for Pool {
    async fn check_pause_allowed(&self, _: &str) -> LeaseCheck {
        if self.unchecked.load(Ordering::SeqCst) {
            LeaseCheck::Unknown
        } else {
            LeaseCheck::Allowed
        }
    }

    async fn is_leased(&self, _: &str) -> bool {
        self.leased.load(Ordering::SeqCst) || self.unchecked.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct Notifier {
    delivered: Mutex<Vec<IdleNudge>>,
    /// Titles and reasons.
    failed: Mutex<Vec<(String, String)>>,
    cleared: Mutex<Vec<String>>,
    refused: AtomicBool,
}

impl IdleNudgeNotifier for Notifier {
    fn backend(&self) -> NotificationBackend {
        NotificationBackend::UnbundledFallback
    }

    fn is_refused(&self) -> bool {
        self.refused.load(Ordering::SeqCst)
    }

    fn deliver(&self, nudge: &IdleNudge) {
        self.delivered.lock().unwrap().push(nudge.clone());
    }

    fn pause_failed(&self, _: &str, title: &str, reason: &str) {
        let told = (title.to_owned(), reason.to_owned());
        self.failed.lock().unwrap().push(told);
    }

    fn clear(&self, vm_id: &str) {
        self.cleared.lock().unwrap().push(vm_id.to_owned());
    }
}

/// `None` fails.
struct Probe {
    answer: Mutex<Option<bool>>,
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl TurnProbe for Probe {
    async fn has_active_turn(&self, vm: &Vm) -> anyhow::Result<bool> {
        self.asked.lock().unwrap().push(vm.id.clone());
        let answer = *self.answer.lock().unwrap();
        answer.ok_or_else(|| anyhow::anyhow!("timed out"))
    }
}

struct Desktop {
    bruny: MockBruny,
    _root: tempfile::TempDir,
    clock: Arc<FakeClock>,
    pool: Arc<Pool>,
    notifier: Arc<Notifier>,
    app: Arc<App>,
    /// What the UI was told, by topic.
    told: Arc<Mutex<Vec<(&'static str, Value)>>>,
}

impl Desktop {
    /// On `plan`, with the `(id, name, status)` machines, of which `MANAGED` has T3 Code, and
    /// metrics that say all have been idle. `cli` is what the fake `bruny` runs.
    async fn new(plan: &str, machines: &[(&str, &str, &str)], cli: &str) -> Self {
        let bruny = MockBruny::start().await;
        bruny.on("/v1/me", 200, json!({ "plan": plan }));
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(root.path());
        std::fs::create_dir_all(paths.bruny_cli_config().parent().unwrap()).unwrap();
        std::fs::write(
            paths.bruny_cli_config(),
            json!({ "url": bruny.url, "api_key": KEY }).to_string(),
        )
        .unwrap();
        crate::support::fake_cli(&root.path().join("bin"), cli);
        let clock = FakeClock::new(DateTime::UNIX_EPOCH + TimeDelta::days(1));
        let pool = Arc::new(Pool::default());
        let told: Arc<Mutex<Vec<_>>> = Arc::default();
        let ui = told.clone();
        let app = App::new(
            paths,
            AuthEnv::default(),
            clock.clone(),
            pool.clone(),
            Box::new(move |topic, value| ui.lock().unwrap().push((topic, value))),
        )
        .unwrap();
        let notifier = Arc::new(Notifier::default());
        app.idle_nudges.set_notifier(notifier.clone());
        if machines.iter().any(|m| m.0 == MANAGED) {
            app.store.add_machine(MANAGED, "calm-otter").unwrap();
        }
        let desktop = Self {
            bruny,
            _root: root,
            clock,
            pool,
            notifier,
            app,
            told,
        };
        desktop.fleet(machines).await;
        desktop.cpu(2.0);
        desktop
    }

    /// Both machines running on a Trial plan.
    async fn trial() -> Self {
        Self::new(
            "trial",
            &[
                (PLAIN, "worker-01", "running"),
                (MANAGED, "calm-otter", "running"),
            ],
            "exit 0",
        )
        .await
    }

    fn probe(&self, answer: Option<bool>) -> Arc<Probe> {
        let probe = Arc::new(Probe {
            answer: Mutex::new(answer),
            asked: Mutex::default(),
        });
        self.app.idle_nudges.set_probe(probe.clone());
        probe
    }

    /// What Bruny lists from now on, and the app has heard.
    async fn fleet(&self, machines: &[(&str, &str, &str)]) {
        let vms: Vec<Value> = machines.iter().map(|m| vm(m.0, m.1, m.2)).collect();
        for (machine, listed) in machines.iter().zip(&vms) {
            self.bruny
                .on(&format!("/v1/vms/{}", machine.0), 200, listed.clone());
        }
        self.bruny.on("/v1/vms", 200, page(vms, None));
        self.app.refresh_fleet().await;
    }

    /// The last 15 minutes of both machines, a sample a minute.
    fn cpu(&self, percent: f64) {
        let now = self.clock.now();
        let samples: Vec<Value> = (0..15)
            .map(|ago| {
                json!({ "timestamp": (now - TimeDelta::minutes(ago)).to_rfc3339(), "value": percent })
            })
            .collect();
        for id in [PLAIN, MANAGED] {
            let path = format!("/v1/vms/{id}/metrics");
            self.bruny.on(&path, 200, json!({ "cpu": samples }));
        }
    }

    /// Time passes with the CPU at `percent`, and the machines are looked at.
    async fn later(&self, minutes: u32, percent: f64) {
        self.clock.advance(minutes * MINUTE);
        self.cpu(percent);
        self.app.check_idle_machines().await;
    }

    /// Where the T3 server of `MANAGED` answers too.
    fn bruny_port(&self) -> u16 {
        self.bruny.url.rsplit(':').next().unwrap().parse().unwrap()
    }

    fn metrics_requests(&self) -> usize {
        let requests = self.bruny.requests();
        requests.iter().filter(|r| r.ends_with("/metrics")).count()
    }

    fn posts(&self) -> usize {
        let requests = self.bruny.requests();
        requests.iter().filter(|r| r.starts_with("POST")).count()
    }

    fn pending(&self) -> Vec<String> {
        let pending = self.app.pending_idle_nudges();
        pending.into_iter().map(|n| n.vm_id).collect()
    }

    fn delivered(&self) -> usize {
        self.notifier.delivered.lock().unwrap().len()
    }
}

#[tokio::test]
async fn nothing_is_asked_while_every_machine_is_paused_or_on_a_work_plan() {
    let paused = [
        (PLAIN, "worker-01", "stopped"),
        (MANAGED, "calm-otter", "stopped"),
    ];
    let desktop = Desktop::new("trial", &paused, "exit 0").await;
    let before = desktop.bruny.requests();
    desktop.app.check_idle_machines().await;
    assert_eq!(desktop.bruny.requests(), before);

    let desktop = Desktop::new("work", &[(PLAIN, "worker-01", "running")], "exit 0").await;
    desktop.app.check_idle_machines().await;
    assert_eq!(desktop.metrics_requests(), 0);
    assert_eq!(desktop.delivered(), 0);
}

#[tokio::test]
async fn a_plain_vm_and_a_managed_machine_are_nudged_once_and_never_paused() {
    let desktop = Desktop::trial().await;
    let probe = desktop.probe(Some(false));
    desktop.app.check_idle_machines().await;

    assert_eq!(desktop.pending(), [PLAIN, MANAGED]);
    let nudge = desktop.app.pending_idle_nudges()[0].clone();
    assert_eq!(nudge.title(), "worker-01 idle for 15m — Pause now?");
    assert_eq!(*probe.asked.lock().unwrap(), [MANAGED]);
    desktop.later(5, 2.0).await;
    assert_eq!(desktop.delivered(), 2);
    assert_eq!(desktop.posts(), 0);

    // Busy again: the question no longer stands.
    desktop.later(5, 50.0).await;
    assert!(desktop.pending().is_empty());
}

#[tokio::test]
async fn a_longer_threshold_takes_as_many_overlapping_looks() {
    let desktop = Desktop::new("trial", &[(PLAIN, "worker-01", "running")], "exit 0").await;
    let mut settings = desktop.app.settings();
    settings.idle_nudge_minutes = 30;
    desktop.app.save_settings(settings).unwrap();
    desktop.app.check_idle_machines().await;
    desktop.later(5, 2.0).await;
    desktop.later(5, 2.0).await;
    assert_eq!(desktop.delivered(), 0);
    desktop.later(5, 2.0).await;
    assert_eq!(desktop.delivered(), 1);
}

#[tokio::test]
async fn a_lease_or_stay_awake_holds_the_nudge_back() {
    let desktop = Desktop::trial().await;
    desktop.probe(Some(false));
    desktop.pool.leased.store(true, Ordering::SeqCst);
    desktop.app.check_idle_machines().await;
    assert_eq!(desktop.metrics_requests(), 0);
    desktop.pool.leased.store(false, Ordering::SeqCst);

    desktop.app.start_stay_awake(PLAIN, 30).await.unwrap();
    desktop.app.check_idle_machines().await;
    assert_eq!(desktop.pending(), [MANAGED]);
    desktop.app.start_stay_awake(MANAGED, 30).await.unwrap();
    assert!(desktop.pending().is_empty());
    assert!(
        desktop
            .notifier
            .cleared
            .lock()
            .unwrap()
            .contains(&MANAGED.to_owned())
    );
}

#[tokio::test]
async fn a_nudge_outlasts_leases_that_cannot_be_read() {
    let desktop = Desktop::new("trial", &[(PLAIN, "worker-01", "running")], "exit 0").await;
    desktop.app.check_idle_machines().await;
    assert_eq!(desktop.delivered(), 1);
    desktop.pool.unchecked.store(true, Ordering::SeqCst);
    desktop.later(5, 2.0).await;
    let refused = desktop.app.pause_from_nudge(PLAIN).await.unwrap_err();
    assert!(refused.to_string().contains("could not be checked"));
    assert_eq!(desktop.posts(), 0);
    assert_eq!(desktop.pending(), [PLAIN]);

    desktop.pool.unchecked.store(false, Ordering::SeqCst);
    desktop.later(5, 2.0).await;
    assert_eq!(desktop.delivered(), 1, "asked once");
}

#[tokio::test]
async fn unknown_signals_and_active_turns_hold_the_nudge_back() {
    let desktop = Desktop::trial().await;
    let probe = desktop.probe(None);
    for id in [PLAIN, MANAGED] {
        let path = format!("/v1/vms/{id}/metrics");
        desktop.bruny.then(&path, 503, json!({}));
    }
    desktop.app.check_idle_machines().await;
    assert_eq!(desktop.delivered(), 0);

    // Metrics answer now, the probe does not.
    desktop.later(5, 2.0).await;
    assert_eq!(desktop.pending(), [PLAIN]);

    *probe.answer.lock().unwrap() = Some(true);
    desktop.later(5, 2.0).await;
    assert_eq!(desktop.pending(), [PLAIN]);
    // The idle time started over with the turn.
    *probe.answer.lock().unwrap() = Some(false);
    desktop.later(10, 2.0).await;
    assert_eq!(desktop.pending(), [PLAIN]);
    desktop.later(5, 2.0).await;
    assert_eq!(desktop.pending(), [PLAIN, MANAGED]);
}

#[tokio::test]
async fn pause_goes_through_the_pipeline_only_when_clicked() {
    let desktop = Desktop::new("trial", &[(PLAIN, "worker-01", "running")], "exit 0").await;
    desktop.app.check_idle_machines().await;
    assert_eq!(desktop.pending(), [PLAIN]);
    assert_eq!(desktop.posts(), 0);

    desktop.bruny.on("/v1/vms/vm-1/actions", 200, json!({}));
    desktop
        .bruny
        .then("/v1/vms/vm-1", 200, vm(PLAIN, "worker-01", "running"));
    desktop
        .bruny
        .on("/v1/vms/vm-1", 200, vm(PLAIN, "worker-01", "stopped"));
    let event = IdleNudgeEvent {
        vm_id: PLAIN.into(),
        action: IdleNudgeAction::PauseNow,
    };
    desktop.app.handle_idle_nudge_event(event).await;

    assert_eq!(
        desktop.bruny.bodies("POST /v1/vms/vm-1/actions"),
        [json!({ "action": "pause" }).to_string()]
    );
    assert!(desktop.pending().is_empty());
    assert!(
        desktop
            .notifier
            .cleared
            .lock()
            .unwrap()
            .contains(&PLAIN.to_owned())
    );
}

#[tokio::test]
async fn a_failed_pause_is_told_and_never_tried_again() {
    let desktop = Desktop::new("trial", &[(PLAIN, "worker-01", "running")], "exit 0").await;
    let pause = || {
        desktop.app.handle_idle_nudge_event(IdleNudgeEvent {
            vm_id: PLAIN.into(),
            action: IdleNudgeAction::PauseNow,
        })
    };
    let cleared = || desktop.notifier.cleared.lock().unwrap().len();
    desktop.app.check_idle_machines().await;

    // Before the pipeline takes the nudge back: it stays in the popover.
    desktop.pool.unchecked.store(true, Ordering::SeqCst);
    pause().await;
    let told = (
        "Couldn't pause worker-01".to_owned(),
        "The Lease on worker-01 could not be checked".to_owned(),
    );
    assert_eq!(*desktop.notifier.failed.lock().unwrap(), [told]);
    assert_eq!(desktop.pending(), [PLAIN]);
    assert_eq!(cleared(), 0);
    desktop.pool.unchecked.store(false, Ordering::SeqCst);

    // After it: only the notification is left, until the Machine is busy or Paused after all.
    desktop.bruny.on("/v1/vms/vm-1/actions", 500, json!({}));
    pause().await;
    assert_eq!(desktop.notifier.failed.lock().unwrap().len(), 2);
    assert!(desktop.pending().is_empty());
    let before = cleared();
    desktop.later(5, 50.0).await;
    assert_eq!(cleared(), before + 1);
    pause().await;
    let before = cleared();
    desktop.fleet(&[(PLAIN, "worker-01", "stopped")]).await;
    assert_eq!(cleared(), before + 1);
    assert_eq!(desktop.posts(), 2);
}

#[tokio::test]
async fn the_ui_hears_that_notifications_are_refused() {
    let desktop = Desktop::new("trial", &[(PLAIN, "worker-01", "running")], "exit 0").await;
    assert!(!desktop.app.idle_policy_state().notifications_refused);
    desktop.notifier.refused.store(true, Ordering::SeqCst);
    let event = IdleNudgeEvent {
        vm_id: PLAIN.into(),
        action: IdleNudgeAction::PermissionChanged,
    };
    desktop.app.handle_idle_nudge_event(event).await;
    let (topic, policy) = desktop.told.lock().unwrap().pop().unwrap();
    assert_eq!(topic, "idlePolicy");
    assert_eq!(policy["notificationsRefused"], true);
}

#[tokio::test]
async fn snooze_holds_nudges_back_for_thirty_minutes() {
    let desktop = Desktop::new("trial", &[(PLAIN, "worker-01", "running")], "exit 0").await;
    desktop.app.check_idle_machines().await;
    let event = IdleNudgeEvent {
        vm_id: PLAIN.into(),
        action: IdleNudgeAction::Snooze30m,
    };
    desktop.app.handle_idle_nudge_event(event).await;
    assert!(desktop.pending().is_empty());

    let asked = desktop.metrics_requests();
    desktop.later(29, 2.0).await;
    assert_eq!(desktop.metrics_requests(), asked);
    desktop.later(1, 2.0).await;
    assert_eq!(desktop.pending(), [PLAIN]);
    assert_eq!(desktop.delivered(), 2);
}

#[tokio::test]
async fn a_pause_wake_or_work_plan_takes_the_nudge_back() {
    let running = [(PLAIN, "worker-01", "running")];
    let desktop = Desktop::new("trial", &running, "exit 0").await;
    desktop.app.check_idle_machines().await;
    // Paused from elsewhere, and woken again: the idle time starts over.
    desktop.fleet(&[(PLAIN, "worker-01", "stopped")]).await;
    assert!(desktop.pending().is_empty());
    desktop.fleet(&running).await;
    desktop.later(5, 2.0).await;
    assert!(desktop.pending().is_empty());
    desktop.later(10, 2.0).await;
    assert_eq!(desktop.pending(), [PLAIN]);

    let mut settings = desktop.app.settings();
    settings.plan_tier = PlanTierOverride::WorkAndCompany;
    desktop.app.save_settings(settings).unwrap();
    assert!(desktop.pending().is_empty());
}

#[tokio::test]
async fn the_loop_looks_every_five_minutes() {
    let desktop = Desktop::new("trial", &[(PLAIN, "worker-01", "running")], "exit 0").await;
    let app = desktop.app.clone();
    let looping = tokio::spawn(async move { app.run_idle_nudges().await });
    tokio::task::yield_now().await;
    assert_eq!(desktop.metrics_requests(), 0);
    desktop.clock.advance(5 * MINUTE);
    until("the first look", || desktop.metrics_requests() == 1).await;
    looping.abort();
}

/// What `provision.sh probe` prints for a server with one thread in `status`.
fn printed(status: &str) -> String {
    let descriptor = json!({ "environmentId": "env-1", "serverVersion": "0.1.17" });
    let shell = json!({ "threads": [{ "status": status }] });
    format!(
        r#"echo "$@" >> "$0.log"; cat > /dev/null
echo 't3bruny:descriptor={descriptor}'
echo 't3bruny:shell={shell}'"#
    )
}

#[tokio::test]
async fn the_machine_is_probed_with_exec_that_never_wakes_it() {
    let machines = [(MANAGED, "calm-otter", "running")];
    for (status, nudges) in [("running", 0), ("idle", 1)] {
        let desktop = Desktop::new("trial", &machines, &printed(status)).await;
        desktop.app.check_idle_machines().await;
        assert_eq!(desktop.delivered(), nudges, "{status}");
        let log = std::fs::read_to_string(desktop._root.path().join("bin/bruny.log")).unwrap();
        assert!(log.contains("exec --no-wake calm-otter"), "{log}");
    }
    let desktop = Desktop::new("trial", &machines, "exit 1").await;
    desktop.app.check_idle_machines().await;
    assert_eq!(desktop.delivered(), 0);
}

struct Tunnel(u16);

#[async_trait]
impl Transport for Tunnel {
    async fn ensure_tunnel(&self, _: &str) -> Result<TunnelEndpoint, TransportError> {
        unreachable!("a probe opens no tunnel")
    }
    async fn close_tunnel(&self, _: &str) {}
    fn tunnel_endpoint(&self, _: &str) -> Option<TunnelEndpoint> {
        Some(TunnelEndpoint { port: self.0 })
    }
}

#[tokio::test]
async fn an_open_tunnel_is_probed_instead() {
    let machines = [(MANAGED, "calm-otter", "running")];
    let desktop = Desktop::new("trial", &machines, "exit 1").await;
    // The mock accepts one token only.
    desktop
        .app
        .store
        .update(|state| {
            let record = state.machines.get_mut(MANAGED).unwrap();
            record.proxy.upstream_token = Some(KEY.into());
            Ok(())
        })
        .unwrap();
    let tunnel = Tunnel(desktop.bruny_port());
    desktop.app.lifecycle.set_transport(Arc::new(tunnel));
    let shell = "/api/orchestration/shell";
    desktop.bruny.on(
        shell,
        200,
        json!({ "threads": [{ "activeRunId": "run-1" }] }),
    );
    desktop.app.check_idle_machines().await;
    assert_eq!(desktop.delivered(), 0);
    desktop.bruny.on(shell, 200, json!({ "threads": [] }));
    desktop.later(15, 2.0).await;
    assert_eq!(desktop.delivered(), 1);
}

#[tokio::test]
async fn a_turn_the_proxy_sees_takes_a_standing_nudge_back() {
    let machines = [(MANAGED, "calm-otter", "running")];
    let desktop = Desktop::new("trial", &machines, "exit 0").await;
    let probe = desktop.probe(Some(false));
    let app = &desktop.app;
    app.check_idle_machines().await;
    assert_eq!(desktop.pending(), [MANAGED]);

    // T3 Code is used through the real proxy and tunnel, and an agent waits on its model.
    let ssh = tcp_forward_ssh_script(desktop.bruny_port());
    let ssh = crate::support::fake_executable(&desktop._root.path().join("ssh"), &ssh);
    app.transport.set_ssh_program(ssh);
    app.store
        .update(|state| {
            let record = state.machines.get_mut(MANAGED).unwrap();
            record.local_port = 0;
            record.proxy.upstream_token = Some(KEY.into());
            Ok(())
        })
        .unwrap();
    let environment = json!({ "environmentId": "env-1" });
    let shell = |run: Value| {
        let threads = json!([{ "id": "t", "activeRunId": run }]);
        let shell = json!({ "snapshotSequence": 1, "threads": threads });
        desktop.bruny.on("/api/orchestration/shell", 200, shell);
    };
    desktop
        .bruny
        .on("/.well-known/t3/environment", 200, environment);
    desktop
        .bruny
        .on("/api/auth/session", 200, json!({ "authenticated": true }));
    shell(json!("run-1"));
    let proxy = app.proxies.start(MANAGED).await.unwrap();
    proxy.refresh().await.unwrap();
    desktop.later(5, 2.0).await;
    assert!(desktop.pending().is_empty());
    assert_eq!(probe.asked.lock().unwrap().len(), 1, "known without asking");

    // The idle time starts over once the turn ends.
    shell(Value::Null);
    proxy.refresh().await.unwrap();
    desktop.later(10, 2.0).await;
    assert!(desktop.pending().is_empty());
    desktop.later(5, 2.0).await;
    assert_eq!(desktop.pending(), [MANAGED]);
}
