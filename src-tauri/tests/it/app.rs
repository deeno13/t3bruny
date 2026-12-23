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
use t3bruny_lib::paths::AppPaths;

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
    assert!(
        bruny
            .requests()
            .iter()
            .all(|r| r == "GET /v1/vms" || r == "GET /v1/events")
    );
}
