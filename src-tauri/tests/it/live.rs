//! Checks against the real Bruny account of whoever runs them.
//! `cargo test --test it live -- --ignored`
//!
//! They wake nothing, except for the tunnel test and the T3 test: these wake the Paused machine that
//! `T3BRUNY_LIVE_VM` names, and pause it again. Lease that machine first if it is in a pool. The T3
//! test leaves T3 Code set up there with one more chat, and needs an agent signed in on it.

use async_trait::async_trait;
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};
use t3bruny_lib::app::App;
use t3bruny_lib::bruny::{AuthEnv, BrunyCli, BrunyRestClient, PowerState, Vm, auth};
use t3bruny_lib::clock::SystemClock;
use t3bruny_lib::contracts::{NoPoolLeaseGuard, Transport, TransportError};
use t3bruny_lib::lifecycle::PauseOptions;
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::process::{self, ProcessError};
use t3bruny_lib::proxy::ProxyPhase;
use t3bruny_lib::transport::{BrunyAccess, PrivateSshTunnel, SshIdentity};

/// The account of whoever runs the test.
#[derive(Clone)]
struct Account(Arc<BrunyRestClient>, BrunyCli);

#[async_trait]
impl BrunyAccess for Account {
    async fn bruny(&self) -> Option<(Arc<BrunyRestClient>, BrunyCli)> {
        Some((self.0.clone(), self.1.clone()))
    }
}

impl Account {
    async fn signed_in() -> Self {
        let (env, paths) = (AuthEnv::from_process(), AppPaths::for_user().unwrap());
        let cli = auth::locate_cli(&env, &paths)
            .await
            .expect("bruny is installed");
        let credentials = auth::discover(&env, &paths, Some(&cli))
            .await
            .expect("bruny is signed in");
        Self(Arc::new(BrunyRestClient::new(credentials).unwrap()), cli)
    }

    async fn run(&self, subcommand: &str, args: &[&str]) -> Result<String, ProcessError> {
        let cmd = self.1.background_command(subcommand, args);
        process::run(cmd, "", Duration::from_secs(180)).await
    }

    async fn exec(&self, vm: &Vm, script: &str) -> String {
        let out = self.run("exec", &[&vm.name, "--", script]).await.unwrap();
        out.trim().to_owned()
    }

    async fn state(&self, vm: &Vm) -> (String, String) {
        let vm = self.0.get_vm(&vm.id).await.unwrap();
        (vm.status, vm.desired_state)
    }
}

#[tokio::test]
#[ignore = "needs a signed-in bruny CLI"]
async fn real_answers_decode() {
    let Account(client, _) = Account::signed_in().await;
    client.list_vms().await.unwrap();
    let newest = client.events(None).await.unwrap();
    let Some(cursor) = newest.next_cursor else {
        return;
    };
    let older = client.events(Some(&cursor)).await.unwrap();
    assert!(
        older
            .items
            .iter()
            .all(|event| !newest.items.contains(event))
    );
}

/// What the test must leave as it was.
const SSH_FILES: &str = "ls -lAd ~/.ssh ~/.ssh/* 2>&1 | cut -d' ' -f1,3-5; sha256sum ~/.ssh/* 2>&1";
const SSH_SESSIONS: &str = "ss -Htn state established '( sport = :22 )' | wc -l";
const SERVE: &str = r#"set -e
[ -z "$(ss -Hltn '( sport = :3773 )')" ]
mkdir /tmp/t3bruny-live && cd /tmp/t3bruny-live
echo through-the-tunnel > page
nohup python3 -m http.server 3773 --bind 127.0.0.1 > /dev/null 2>&1 < /dev/null &
echo $! > pid
sleep 1"#;

#[tokio::test]
#[ignore = "live Bruny test; wakes the machine named by T3BRUNY_LIVE_VM"]
async fn a_tunnel_reaches_a_real_machine_and_leaves_no_trace() {
    let name = std::env::var("T3BRUNY_LIVE_VM").expect("T3BRUNY_LIVE_VM names a Paused machine");
    let account = Account::signed_in().await;
    let vms = account.0.list_vms().await.unwrap();
    let vm = vms.into_iter().find(|vm| vm.name == name).unwrap();
    assert_eq!(vm.power_state(), PowerState::Paused, "{name} is in use");
    let root = tempfile::tempdir().unwrap();
    let identity = SshIdentity::new(&AppPaths::under(root.path()));
    let tunnel = PrivateSshTunnel::new("ssh", identity, account.clone());

    for (subcommand, args) in [
        ("ssh", vec![&*name, "--stdio", "--path", "auto"]),
        ("exec", vec![&*name, "--", "true"]),
    ] {
        let refused = account.run(subcommand, &args).await.unwrap_err();
        println!("paused, bruny {subcommand} --no-wake: {refused}");
    }
    assert!(matches!(
        tunnel.ensure_tunnel(&vm.id).await,
        Err(TransportError::NotRunning)
    ));
    tokio::time::sleep(Duration::from_secs(5)).await;
    let state = account.state(&vm).await;
    println!("5s later: {state:?}");
    assert_eq!(state, ("stopped".into(), "stopped".into()));

    // Whatever fails while it is awake, it is cleaned up and paused.
    let awake = AssertUnwindSafe(async {
        account.run("resume", &[&name]).await.unwrap();
        let before = account.exec(&vm, SSH_FILES).await;
        let used = AssertUnwindSafe(use_tunnel(&account, &vm, &tunnel))
            .catch_unwind()
            .await;
        tunnel.close_all();
        let key = tunnel.identity.public_key().await.unwrap();
        let clean_up = format!(
            r#"kill "$(cat /tmp/t3bruny-live/pid)"; rm -rf /tmp/t3bruny-live
            file=~/.ssh/authorized_keys
            rest=$(grep -vxF '{key}' "$file")
            if [ -n "$rest" ]; then printf '%s\n' "$rest" > "$file"; else : > "$file"; fi
            {}"#,
            if before.contains("authorized_keys") {
                ""
            } else {
                "rm \"$file\""
            }
        );
        account.exec(&vm, &clean_up).await;
        let after = account.exec(&vm, SSH_FILES).await;
        println!("~/.ssh before:\n{before}\n~/.ssh after:\n{after}");
        used.unwrap();
        assert_eq!(after, before);
    })
    .catch_unwind()
    .await;
    let paused = account.run("pause", &[&name]).await;
    let state = account.state(&vm).await;
    println!("paused again: {state:?}");
    paused.unwrap();
    assert_eq!(state, ("stopped".into(), "stopped".into()));
    awake.unwrap();
}

async fn use_tunnel(account: &Account, vm: &Vm, tunnel: &PrivateSshTunnel) {
    let cli = &account.1;
    assert_eq!(account.exec(vm, "id -un").await, "user");
    for _ in 0..2 {
        tunnel.identity.install_key(cli, vm).await.unwrap();
    }
    tunnel.identity.pin_host_keys(cli, vm).await.unwrap();
    account.exec(vm, SERVE).await;
    let sessions = account.exec(vm, SSH_SESSIONS).await;

    let started = Instant::now();
    let endpoint = tunnel.ensure_tunnel(&vm.id).await.unwrap();
    println!("tunnel open at {endpoint} after {:?}", started.elapsed());
    let page = reqwest::get(format!("{endpoint}/page")).await.unwrap();
    assert_eq!(page.text().await.unwrap(), "through-the-tunnel\n");
    println!("fetched the machine's page through the tunnel");
    let open = account.exec(vm, SSH_SESSIONS).await;

    let started = Instant::now();
    tunnel.close_tunnel(&vm.id).await;
    println!("closed after {:?}", started.elapsed());
    assert_eq!(tunnel.tunnel_endpoint(&vm.id), None);
    assert!(reqwest::get(format!("{endpoint}/page")).await.is_err());
    let left = process::command("pgrep")
        .args(["-fl", &format!("HostKeyAlias=t3bruny-{}", vm.id)])
        .output()
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&left.stdout), "", "ssh is gone");
    let started = Instant::now();
    let mut after = account.exec(vm, SSH_SESSIONS).await;
    while after != sessions && started.elapsed() < Duration::from_secs(60) {
        after = account.exec(vm, SSH_SESSIONS).await;
    }
    println!(
        "SSH sessions in the machine: {sessions} before, {open} open, {after} at most {:?} after",
        started.elapsed()
    );
    assert_eq!(after, sessions);

    let known_hosts = tunnel.identity.known_hosts_file();
    let own = tunnel.identity.public_key().await.unwrap();
    std::fs::write(&known_hosts, format!("t3bruny-{} {own}\n", vm.id)).unwrap();
    let refused = tunnel.ensure_tunnel(&vm.id).await.unwrap_err();
    println!("with another host key pinned: {refused}");
    assert!(refused.to_string().contains("not the one pinned"));
}

#[tokio::test]
#[ignore = "live Bruny test; runs an agent on the machine named by T3BRUNY_LIVE_VM"]
async fn a_real_machine_is_browsed_while_paused_and_refreshed_once_awake() {
    let name = std::env::var("T3BRUNY_LIVE_VM").expect("T3BRUNY_LIVE_VM names a Paused machine");
    let model = std::env::var("T3BRUNY_LIVE_MODEL").expect("T3BRUNY_LIVE_MODEL is agent/model");
    let account = Account::signed_in().await;
    let vms = account.0.list_vms().await.unwrap();
    let vm = vms.into_iter().find(|vm| vm.name == name).unwrap();
    assert_eq!(vm.power_state(), PowerState::Paused, "{name} is in use");
    let root = tempfile::tempdir().unwrap();
    let credentials = account.0.credentials();
    let env = AuthEnv {
        api_key: Some(credentials.api_key.clone()),
        url: Some(credentials.base_url.clone()),
        ..AuthEnv::from_process()
    };
    let app = App::new(
        AppPaths::under(root.path()),
        env,
        Arc::new(SystemClock),
        Arc::new(NoPoolLeaseGuard),
        Box::new(|_, _| {}),
    )
    .unwrap();
    app.store.add_machine(&vm.id, &vm.name).unwrap();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let prepare = |state: &mut t3bruny_lib::store::State| {
        state.settings.idle_teardown_minutes = 1;
        let record = state.machines.get_mut(&vm.id).unwrap();
        record.local_port = port;
        record.proxy.client_tokens = vec!["live-test".into()];
        Ok(())
    };
    app.store.update(prepare).unwrap();
    let running = tokio::spawn(app.clone().run());

    // Whatever fails while it is awake, it is paused.
    let used = AssertUnwindSafe(use_t3(&app, &account, &vm, &model, port))
        .catch_unwind()
        .await;
    running.abort();
    app.transport.close_all();
    let paused = account.run("pause", &[&name]).await;
    let state = account.state(&vm).await;
    println!("paused again: {state:?}");
    used.unwrap();
    paused.unwrap();
    assert_eq!(state, ("stopped".into(), "stopped".into()));
}

async fn wait_for(what: &str, limit: Duration, condition: impl Fn() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    println!("{what} after {:?}", started.elapsed());
}

async fn use_t3(app: &Arc<App>, account: &Account, vm: &Vm, model: &str, port: u16) {
    app.wake_machine(&vm.id).await.unwrap();
    app.enable_t3_code(&vm.id, false).await.unwrap();
    let machine = app.proxies.start(&vm.id).await.unwrap();
    let server = machine.server(false).await.unwrap();
    let project = server.call("projects.ensureScratch", json!({})).await;
    let (agent, model) = model.split_once('/').unwrap();
    let launch = json!({
        "commandId": uuid::Uuid::new_v4().to_string(),
        "projectId": project.unwrap()["projectId"],
        "title": "t3bruny live test",
        "modelSelection": {"instanceId": agent, "model": model},
        "runtimeMode": "approval-required",
        "interactionMode": "default",
        "workspaceStrategy": {"type": "root"},
        "initialMessage": {"text": "Reply with the word otter.", "attachments": []},
    });
    let launched = server.call("orchestration.launchThread", launch).await;
    println!("launched {:?}", launched.unwrap());
    machine.refresh().await.unwrap();
    let minutes = |minutes: u64| Duration::from_secs(60 * minutes);
    wait_for("the turn ended", minutes(5), || !machine.has_active_turn()).await;
    wait_for("the idle tunnel closed", minutes(4), || {
        machine.phase() == ProxyPhase::CachedWhileRunning
    })
    .await;
    assert!(!machine.shows_stale());

    let options = PauseOptions::default();
    app.pause_machine_pipeline(&vm.id, options).await.unwrap();
    assert!(machine.shows_stale(), "paused without a Capture");
    let thread = app.latest_thread(&vm.id).unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    for path in ["shell".to_owned(), format!("threads/{thread}/bounded")] {
        let url = format!("http://127.0.0.1:{port}/api/orchestration/{path}");
        let answer = http.get(url).bearer_auth("live-test").send().await.unwrap();
        assert_eq!(answer.status(), 200, "{path}");
        let shown: Value = answer.json().await.unwrap();
        println!("{path}: {} bytes while Paused", shown.to_string().len());
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    let state = account.state(vm).await;
    assert_eq!(state, ("stopped".into(), "stopped".into()), "not woken");

    app.wake_and_refresh(&vm.id).await.unwrap();
    assert!(!machine.shows_stale());
    assert_eq!(machine.phase(), ProxyPhase::LiveConnected);
}
