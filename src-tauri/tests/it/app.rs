#![cfg(unix)]

use crate::support::{KEY, MockBruny, fake_cli, page, until, vm};
use chrono::DateTime;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::app::{App, AuthState};
use t3bruny_lib::bruny::AuthEnv;
use t3bruny_lib::clock::FakeClock;
use t3bruny_lib::contracts::NoPoolLeaseGuard;
use t3bruny_lib::idle_policy::PlanTierOverride;
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::store::State;
use tokio::net::TcpStream;

/// Saves the key it reads, as `bruny login` does; refuses any but `KEY`.
const LOGIN: &str = r#"
    [ "$1" = login ] || exit 9
    read -r key
    [ "$key" = abx_test ] || { echo "the key $key was not accepted" >&2; exit 1; }
    mkdir -p "$(dirname "$0")/../Application Support/bruny"
    printf '{ "url": "%s", "api_key": "%s" }' "$(cat "$0.url")" "$key" \
        > "$(dirname "$0")/../Application Support/bruny/config.json""#;

struct Desktop {
    bruny: MockBruny,
    root: tempfile::TempDir,
    clock: Arc<FakeClock>,
    app: Arc<App>,
    sent: Arc<Mutex<Vec<(&'static str, Value)>>>,
}

impl Desktop {
    async fn new() -> Self {
        let bruny = MockBruny::start().await;
        bruny.on(
            "/v1/vms",
            200,
            page(vec![vm("vm-1", "worker-01", "stopped")], None),
        );
        bruny.on("/v1/events", 200, page(vec![], None));
        let root = tempfile::tempdir().unwrap();
        let clock = FakeClock::new(DateTime::UNIX_EPOCH);
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        let app = App::new(
            AppPaths::under(root.path()),
            AuthEnv::default(),
            clock.clone(),
            Arc::new(NoPoolLeaseGuard),
            Box::new(move |topic, value| log.lock().unwrap().push((topic, value))),
        )
        .unwrap();
        Self {
            bruny,
            root,
            clock,
            app,
            sent,
        }
    }

    fn install_cli(&self) {
        let cli = fake_cli(&self.root.path().join("bin"), LOGIN);
        std::fs::write(cli.with_extension("url"), &self.bruny.url).unwrap();
    }

    fn save_key(&self, key: &str) {
        let file = self.app.paths.bruny_cli_config();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            file,
            json!({ "url": self.bruny.url, "api_key": key }).to_string(),
        )
        .unwrap();
    }
}

#[tokio::test]
async fn onboarding_goes_from_nothing_to_the_fleet() {
    let desktop = Desktop::new().await;
    let app = &desktop.app;
    let setup = app.setup().await;
    assert_eq!(
        (setup.cli_installed, setup.auth),
        (false, AuthState::Missing)
    );
    app.refresh_fleet().await;
    assert!(desktop.bruny.requests().is_empty());

    desktop.install_cli();
    let setup = app.recheck_setup().await;
    assert_eq!(
        (setup.cli_installed, setup.auth),
        (true, AuthState::Missing)
    );

    let refused = app.sign_in("abx_wrong").await.unwrap_err().to_string();
    assert_eq!(refused, "the key abx_[redacted] was not accepted");
    assert_eq!(app.sign_in(KEY).await.unwrap().auth, AuthState::SignedIn);
    assert_eq!(app.fleet().machines[0].name, "worker-01");
}

#[tokio::test]
async fn a_rejected_key_returns_to_onboarding_until_there_is_another() {
    let desktop = Desktop::new().await;
    let app = &desktop.app;
    desktop.install_cli();
    desktop.save_key("abx_revoked");
    app.refresh_fleet().await;
    assert_eq!(app.setup().await.auth, AuthState::Rejected);
    let last = desktop
        .sent
        .lock()
        .unwrap()
        .iter()
        .rfind(|(t, _)| *t == "setup")
        .cloned()
        .unwrap();
    assert_eq!(
        last.1,
        json!({ "cliInstalled": true, "auth": "rejected", "authSource": "cliConfig" })
    );

    app.refresh_fleet().await;
    assert_eq!(
        desktop.bruny.count("GET /v1/vms"),
        1,
        "a rejected key is not tried again by itself"
    );
    assert_eq!(app.recheck_setup().await.auth, AuthState::Rejected);
    assert_eq!(desktop.bruny.count("GET /v1/vms"), 2);

    desktop.save_key(KEY);
    app.refresh_fleet().await;
    assert_eq!(app.setup().await.auth, AuthState::SignedIn);
    assert_eq!(app.fleet().machines.len(), 1);
}

#[tokio::test]
async fn a_failed_refresh_keeps_the_fleet_and_says_so() {
    let desktop = Desktop::new().await;
    let app = &desktop.app;
    desktop.install_cli();
    desktop.save_key(KEY);
    app.store.add_machine("vm-1", "worker-01").unwrap();
    app.refresh_fleet().await;
    assert_eq!(app.fleet().machines[0].local_port, Some(42700));

    desktop.bruny.on("/v1/vms", 429, json!({}));
    assert_eq!(app.refresh_fleet().await, Some(Duration::from_secs(90)));
    let fleet = app.fleet();
    assert_eq!(fleet.machines.len(), 1);
    assert_eq!(fleet.error.as_deref(), Some("Bruny asked to slow down"));
    assert_eq!(app.setup().await.auth, AuthState::SignedIn);
}

#[tokio::test]
async fn polls_politely_and_only_ever_reads() {
    let desktop = Desktop::new().await;
    let (app, bruny) = (&desktop.app, &desktop.bruny);
    desktop.install_cli();
    desktop.save_key(KEY);
    let fleet_polls = |n| move || bruny.count("GET /v1/vms") == n;
    let settle = || tokio::time::sleep(Duration::from_millis(100));
    tokio::spawn(app.clone().run());
    until("the first poll", fleet_polls(1)).await;
    settle().await;

    desktop.clock.advance(Duration::from_secs(59));
    settle().await;
    assert!(fleet_polls(1)(), "hidden: not before 60s");
    app.set_popover_open(true);
    until("the poll on opening a stale popover", fleet_polls(2)).await;
    settle().await;

    desktop.clock.advance(Duration::from_secs(29));
    settle().await;
    assert!(fleet_polls(2)(), "open: not before 30s");
    desktop.clock.advance(Duration::from_secs(1));
    until("the poll after 30s", fleet_polls(3)).await;

    assert!(bruny.count("GET /v1/events") >= 1);
    assert_eq!(bruny.count("GET /v1/me"), 1, "the plan is asked for daily");
    assert!(
        bruny
            .requests()
            .iter()
            .all(|r| r == "GET /v1/vms" || r == "GET /v1/events" || r == "GET /v1/me")
    );
}

#[tokio::test]
async fn metrics_poll_stops_when_hidden_and_activity_shares_events_poller() {
    let desktop = Desktop::new().await;
    let (app, bruny) = (&desktop.app, &desktop.bruny);
    desktop.install_cli();
    desktop.save_key(KEY);
    // A Trial plan's Idle Nudge polls metrics in the background, which is not what is timed here.
    let mut settings = app.settings();
    settings.plan_tier = PlanTierOverride::WorkAndCompany;
    app.save_settings(settings).unwrap();
    bruny.on(
        "/v1/vms",
        200,
        page(vec![vm("vm-1", "worker-01", "running")], None),
    );
    bruny.on(
        "/v1/events",
        200,
        page(
            vec![json!({
                "id": "ev-1",
                "action": "vm.start.succeeded",
                "actor_type": "user",
                "target_type": "vm",
                "target_id": "vm-1",
                "created_at": "1969-12-31T23:00:00Z",
                "metadata": { "name": "worker-01" }
            })],
            None,
        ),
    );
    bruny.on(
        "/v1/vms/vm-1/metrics",
        200,
        json!({
            "cpu": [{ "v": 20.0 }],
            "ram": [{ "v": 50.0 }],
            "disk": [{ "v": 30.0 }]
        }),
    );

    let metrics_polls = |n| move || bruny.count("GET /v1/vms/vm-1/metrics") == n;
    let settle = || tokio::time::sleep(Duration::from_millis(100));
    tokio::spawn(app.clone().run());
    until("initial fleet poll", || bruny.count("GET /v1/vms") >= 1).await;
    until("initial events poll", || bruny.count("GET /v1/events") >= 1).await;

    // Selecting a VM while popover is hidden must NOT poll metrics.
    app.watch_vm_metrics(Some("vm-1".into()));
    desktop.clock.advance(Duration::from_secs(120));
    settle().await;
    assert_eq!(bruny.count("GET /v1/vms/vm-1/metrics"), 0);

    // Opening the popover triggers an immediate metrics poll, then every 60s.
    app.set_popover_open(true);
    until("first metrics poll", metrics_polls(1)).await;
    assert_eq!(
        app.get_vm_metrics("vm-1").unwrap().metrics.cpu[0].value,
        20.0
    );

    desktop.clock.advance(Duration::from_secs(59));
    settle().await;
    assert!(metrics_polls(1)(), "not before 60s");
    desktop.clock.advance(Duration::from_secs(1));
    until("second metrics poll", metrics_polls(2)).await;

    // Hiding the popover immediately stops metrics polling.
    app.set_popover_open(false);
    settle().await;
    desktop.clock.advance(Duration::from_secs(300));
    settle().await;
    assert!(metrics_polls(2)(), "must not poll metrics while hidden");

    // Activity Feed and billing reuse the shared EventsHub without extra /v1/events requests.
    let events_before = bruny.count("GET /v1/events");
    let activity = app.activity(Some("vm-1"), 10);
    assert_eq!(activity.len(), 1);
    assert_eq!(activity[0].summary, "vm.start.succeeded · worker-01");
    let summary = app.billing_summary();
    assert_eq!(summary.quota.active_vms, 1);
    assert_eq!(summary.quota.running_ram_gb, 8);
    assert!(summary.estimate.month_usd > 0.0);
    assert_eq!(bruny.count("GET /v1/events"), events_before);
}

#[tokio::test]
async fn serves_a_managed_machine_until_it_is_deleted() {
    let desktop = Desktop::new().await;
    let app = &desktop.app;
    desktop.install_cli();
    desktop.save_key(KEY);
    desktop
        .bruny
        .on("/v1/vms/vm-1", 200, vm("vm-1", "worker-01", "stopped"));
    app.store.add_machine("vm-1", "worker-01").unwrap();
    let port = {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        free.local_addr().unwrap().port()
    };
    let set_port = |state: &mut State| {
        state.machines.get_mut("vm-1").unwrap().local_port = port;
        Ok(())
    };
    app.store.update(set_port).unwrap();

    tokio::spawn(app.clone().run());
    until("the proxy", || app.proxies.machine("vm-1").is_some()).await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_ok());
    app.delete_machine("vm-1", true).await.unwrap();
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn the_quota_gauge_is_for_a_trial_only() {
    let desktop = Desktop::new().await;
    let app = &desktop.app;
    desktop.install_cli();
    desktop.save_key(KEY);
    desktop.bruny.on("/v1/me", 200, json!({ "plan": "work" }));
    // The Machine list alone: nothing opens Settings or a Machine's details.
    app.refresh_fleet().await;
    assert!(!app.billing_summary().quota.show);
    let sent = desktop.sent.lock().unwrap();
    let (_, billing) = sent.iter().rfind(|(t, _)| *t == "billing").unwrap();
    assert_eq!(billing["quota"]["show"], false);
}

#[tokio::test]
async fn signing_the_cli_in_to_another_account_switches_to_it() {
    let desktop = Desktop::new().await;
    let app = &desktop.app;
    desktop.install_cli();
    desktop.save_key(KEY);
    desktop.bruny.on(
        "/v1/events",
        200,
        page(
            vec![json!({
                "id": "ev-1",
                "action": "vm.stop.succeeded",
                "actor_type": "user",
                "target_type": "vm",
                "target_id": "vm-1",
                "created_at": "1969-12-31T23:00:00Z"
            })],
            None,
        ),
    );
    tokio::spawn(app.clone().run());
    until("the first account", || {
        !app.fleet().machines.is_empty() && !app.activity(None, 10).is_empty()
    })
    .await;

    // A config caught half written changes nothing.
    std::fs::write(app.paths.bruny_cli_config(), "{").unwrap();
    app.refresh_fleet().await;
    assert_eq!(app.setup().await.auth, AuthState::SignedIn);
    assert_eq!(app.fleet().machines[0].name, "worker-01");

    let other = MockBruny::start().await;
    other.on(
        "/v1/vms",
        200,
        page(vec![vm("vm-2", "calm-otter", "stopped")], None),
    );
    std::fs::write(
        app.paths.bruny_cli_config(),
        json!({ "url": other.url, "api_key": KEY }).to_string(),
    )
    .unwrap();
    desktop.sent.lock().unwrap().clear();
    app.refresh_fleet().await;

    let names: Vec<_> = app.fleet().machines.into_iter().map(|m| m.name).collect();
    assert_eq!(names, ["calm-otter"]);
    assert!(app.activity(None, 10).is_empty());
    assert!(
        desktop
            .sent
            .lock()
            .unwrap()
            .iter()
            .any(|(t, _)| *t == "setup")
    );
}

#[tokio::test]
async fn an_environment_key_does_not_follow_the_cli_config() {
    let desktop = Desktop::new().await;
    desktop.install_cli();
    desktop.save_key(KEY);
    let env = AuthEnv {
        api_key: Some(KEY.into()),
        ..AuthEnv::default()
    };
    let app = App::new(
        AppPaths::under(desktop.root.path()),
        env,
        desktop.clock.clone(),
        Arc::new(NoPoolLeaseGuard),
        Box::new(|_, _| {}),
    )
    .unwrap();
    app.refresh_fleet().await;

    // Another host stands in for the default one, which a half-written config falls back to.
    let other = MockBruny::start().await;
    std::fs::write(
        app.paths.bruny_cli_config(),
        json!({ "url": other.url }).to_string(),
    )
    .unwrap();
    app.refresh_fleet().await;

    assert!(other.requests().is_empty());
    assert_eq!(app.fleet().machines[0].name, "worker-01");
}

#[tokio::test]
async fn brunys_own_reason_is_shown_when_it_refuses() {
    let desktop = Desktop::new().await;
    let app = &desktop.app;
    desktop.install_cli();
    desktop.save_key(KEY);
    let refusal = json!({ "error": { "message": "Account suspended (abx_123)." } });
    desktop.bruny.on("/v1/vms", 403, refusal.clone());
    app.refresh_fleet().await;
    assert_eq!(
        app.fleet().error.as_deref(),
        Some("Account suspended (abx_[redacted]).")
    );

    // Asked at once, so whichever answers first is the error.
    for path in ["/v1/regions", "/v1/plans", "/v1/images"] {
        desktop.bruny.on(path, 403, refusal.clone());
    }
    let error = app.catalog().await.unwrap_err();
    assert!(error.to_string().starts_with("Account suspended"));
}
