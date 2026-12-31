//! What happens to a machine's recordings when it may have been used past them, and how T3 Code
//! and the T3 servers linked to the machine get to it.

use crate::lifecycle::Desktop;
use crate::mcp::{call, use_test_token};
use crate::proxy_cache::{A_LOOK, Client, Proxy, VM};
use crate::support::{page, until, vm};
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::bruny::BrunyEvent;
use t3bruny_lib::clock::FakeClock;
use t3bruny_lib::launchers::{LaunchSpec, LauncherError, LauncherRunner};
use t3bruny_lib::mcp::McpServer;
use t3bruny_lib::proxy::ProxyPhase;
use t3bruny_lib::proxy::staleness::changed_since_capture;
use t3bruny_lib::store::{MachineRecord, State, Store};

const HOUR: i64 = 3600;

/// `seconds` after the Capture that most tests start from.
fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + TimeDelta::seconds(seconds)
}

fn event(action: &str, actor: &str, seconds: i64) -> Value {
    json!({
        "id": format!("{action}-{seconds}"), "action": action, "actor_type": actor,
        "target_type": "vm", "target_id": VM, "created_at": at(seconds), "metadata": {},
    })
}

/// Whether these events, oldest first, show use of the machine after its Capture.
fn changed(paused_at: Option<i64>, events: &[(&str, &str, i64)]) -> bool {
    let events = events.iter().rev().map(|(action, actor, seconds)| {
        let event: BrunyEvent = serde_json::from_value(event(action, actor, *seconds)).unwrap();
        Arc::new(event)
    });
    let events: Vec<_> = events.collect();
    changed_since_capture(VM, at(0), paused_at.map(at), &events)
}

#[test]
fn a_pause_that_follows_its_capture_leaves_it_fresh() {
    let stop = |seconds| ("vm.stop", "user", seconds);
    let stopped = |seconds| ("vm.stop.succeeded", "system", seconds);
    let start = |seconds| ("vm.start", "user", seconds);
    // This app's own, also if Bruny's clock is almost a minute behind or ahead.
    assert!(!changed(Some(10), &[stop(10), stopped(40)]));
    assert!(!changed(Some(10), &[stop(-49), stopped(-20)]));
    assert!(!changed(Some(10), &[stop(69), stopped(300)]));
    // Two minutes after the Capture, and a minute of skew.
    assert!(!changed(None, &[stop(180)]));
    // Bruny's own idle pause, long after the tunnel closed.
    assert!(!changed(None, &[stopped(5 * HOUR)]));
    // The wake that the Capture was made after.
    assert!(!changed(None, &[stop(-HOUR), start(-60)]));
    assert!(!changed(None, &[stop(-HOUR), start(59)]));
    assert!(!changed(None, &[("vm.exec", "user", HOUR)]));
}

#[test]
fn a_wake_or_a_pause_by_someone_else_makes_it_stale() {
    let stop = |seconds| ("vm.stop", "user", seconds);
    let stopped = |seconds| ("vm.stop.succeeded", "system", seconds);
    let start = |seconds| ("vm.start", "user", seconds);
    assert!(changed(None, &[start(HOUR)]));
    assert!(changed(Some(10), &[stop(10), stopped(40), start(HOUR)]));
    // Within the skew, but after this app's own pause, whatever Bruny's clock says of it.
    assert!(changed(Some(10), &[stop(10), stopped(15), start(30)]));
    assert!(changed(Some(10), &[stop(-49), start(-5)]));
    // Paused by itself, then woken by a request to it.
    let woken = ("vm.start.succeeded", "system", 2 * HOUR);
    assert!(changed(None, &[stopped(HOUR), woken, stopped(3 * HOUR)]));
    assert!(changed(None, &[stop(181)]));
    // A pause before the Capture explains none after it.
    assert!(changed(Some(-10), &[stop(HOUR)]));
}

fn set(store: &Store, change: impl Fn(&mut MachineRecord)) {
    let change = |state: &mut State| {
        change(state.machines.get_mut(VM).unwrap());
        Ok(())
    };
    store.update(change).unwrap();
}

fn is_stale(proxy: &Proxy) -> bool {
    let record = |state: &State| state.machines[VM].clone();
    proxy.store.read(record).cache_stale
}

/// Reads a person acts on.
fn edits() -> [(&'static str, Value); 2] {
    let file = json!({"cwd": "/w", "relativePath": "a.rs"});
    [
        ("projects.readFile", file),
        ("vcs.listRefs", json!({"cwd": "/w", "query": "fe"})),
    ]
}

/// The `t3.json` of the project in `cwd`, as T3 Code asks for it when a chat opens.
fn t3_json(cwd: &str) -> (&'static str, Value) {
    let payload = json!({"cwd": cwd, "relativePath": "t3.json", "allowMissing": true});
    ("projects.readFile", payload)
}

const AUTOMATIONS: &str = "scheduledTasks.subscribe";

/// `edits`, and what T3 Code acts on but also asks for by itself.
fn acted_on() -> impl Iterator<Item = (&'static str, Value)> {
    let by_itself = [t3_json("/w"), (AUTOMATIONS, json!({}))];
    edits().into_iter().chain(by_itself)
}

/// Paused by itself after its tunnel closed, with everything of `acted_on` recorded.
async fn browsed() -> (Proxy, Client) {
    let (proxy, mut client) = Proxy::live().await;
    for (id, (tag, payload)) in (10..).zip(acted_on()) {
        client.request(id, tag, payload).await;
        assert_eq!(client.next().await["requestId"], id);
    }
    proxy.leave_alone().await;
    proxy.pause().await;
    assert!(!proxy.machine.shows_stale());
    (proxy, client)
}

#[tokio::test]
async fn fresh_recordings_answer_everything_without_waking() {
    let (proxy, mut client) = browsed().await;
    for (id, (tag, payload)) in (20..).zip(acted_on()) {
        client.request(id, tag, payload).await;
        assert_eq!(client.next().await["requestId"], id, "{tag}");
    }
    assert_eq!(proxy.vm.wakes(), 0);
}

#[tokio::test]
async fn stale_recordings_are_shown_without_waking_but_never_edited_from() {
    let stale = |record: &mut MachineRecord| record.cache_stale = true;
    let connected = |record: &mut MachineRecord| record.connect_enabled = true;
    let cases = edits().into_iter().flat_map(|edit| {
        let marks: [fn(&mut MachineRecord); 2] = [stale, connected];
        marks.map(|mark| (edit.clone(), mark))
    });
    let cases = cases.map(|((tag, payload), mark)| async move {
        let (proxy, mut client) = browsed().await;
        set(&proxy.store, mark);
        assert!(proxy.machine.shows_stale());
        let captured = proxy.json("/api/orchestration/shell").await;
        assert_eq!(captured["threads"][0]["id"], "t1");
        proxy.json("/api/orchestration/threads/t1/bounded").await;
        let shell = "orchestration.subscribeShell";
        client.request(20, shell, json!({})).await;
        assert_eq!(client.next().await["values"][0]["snapshot"], captured);
        let thread = json!({"threadId": "t1", "acceptBoundedSnapshot": true});
        let chat = "orchestration.subscribeThread";
        client.request(21, chat, thread).await;
        assert_eq!(client.next().await["values"][0]["kind"], "snapshot");
        // T3 Code lists the branches as a chat opens: that waits, but wakes nothing.
        let refs = json!({"cwd": "/w", "limit": 100});
        client.request(22, "vcs.listRefs", refs).await;
        // The automations, if one of them wrote in the chat.
        client.request(23, AUTOMATIONS, json!({})).await;
        client.assert_silent().await;
        // `t3.json` as last seen, or none: the first message of a new chat waits for an answer.
        let (read, seen) = t3_json("/w");
        client.request(24, read, seen).await;
        assert_eq!(client.next().await["exit"]["value"], json!({"tag": read}));
        let (read, unseen) = t3_json("/other");
        client.request(25, read, unseen).await;
        assert_eq!(client.next().await["exit"]["_tag"], "Failure");
        tokio::time::sleep(A_LOOK).await;
        assert_eq!(proxy.vm.wakes(), 0);

        let asked = proxy.vm.count(tag);
        client.request(26, tag, payload).await;
        // The list held above is answered too, in either order.
        let mut answers = [client.next().await, client.next().await];
        answers.sort_by_key(|answer| answer["requestId"].as_u64());
        assert_eq!(answers[1]["exit"]["value"], json!({"tag": tag}));
        client.assert_closes_to_reconnect().await;
        assert_eq!(proxy.vm.wakes(), 1, "{tag}");
        assert!(proxy.vm.count(tag) > asked, "{tag}");
        until("a new Capture", || !is_stale(&proxy)).await;
        assert!(!proxy.machine.shows_stale());
    });
    futures_util::future::join_all(cases).await;
}

#[tokio::test]
async fn a_tunnel_that_closes_without_a_capture_leaves_a_stale_one() {
    let failed = async {
        let (proxy, _client) = Proxy::live().await;
        proxy.vm.captures_fail.store(true, Ordering::SeqCst);
        proxy.leave_alone().await;
        until("the mark", || is_stale(&proxy)).await;
        assert!(proxy.machine.shows_stale());
    };
    let broken = async {
        let (proxy, _client) = Proxy::live().await;
        proxy.vm.unreachable.store(true, Ordering::SeqCst);
        proxy.json("/api/orchestration/shell").await;
        assert_eq!(proxy.machine.phase(), ProxyPhase::CachedWhileRunning);
        until("the mark", || is_stale(&proxy)).await;
        proxy.vm.unreachable.store(false, Ordering::SeqCst);
        proxy.machine.refresh().await.unwrap();
        assert!(!is_stale(&proxy));
    };
    let paused = async {
        let (proxy, _client) = Proxy::live().await;
        proxy.pause().await;
        until("the mark", || is_stale(&proxy)).await;
        assert!(proxy.machine.shows_stale());
        assert_eq!(proxy.vm.wakes(), 0);
    };
    tokio::join!(failed, broken, paused);
}

#[tokio::test]
async fn a_paired_machine_with_nothing_cached_shows_as_stale() {
    let (proxy, _client) = browsed().await;
    std::fs::remove_dir_all(proxy.recordings()).unwrap();
    assert!(!proxy.machine.shows_stale());
    set(&proxy.store, |record| record.cache_stale = true);
    assert!(proxy.machine.shows_stale());
    set(&proxy.store, |record| record.proxy.client_tokens.clear());
    assert!(!proxy.machine.shows_stale(), "T3 Code does not show it");
}

#[tokio::test]
async fn wake_and_refresh_replaces_the_capture() {
    let (proxy, _client) = browsed().await;
    set(&proxy.store, |record| record.cache_stale = true);
    proxy.clock.advance(Duration::from_secs(60));
    proxy.vm.wake_fails.store(true, Ordering::SeqCst);
    let error = proxy.machine.refresh().await.unwrap_err();
    assert!(error.to_string().contains("no capacity"), "{error}");
    assert!(proxy.machine.shows_stale());

    proxy.vm.wake_fails.store(false, Ordering::SeqCst);
    proxy.machine.refresh().await.unwrap();
    assert!(!is_stale(&proxy) && !proxy.machine.shows_stale());
    let captured_at = proxy.machine.manifest().unwrap().captured_at;
    assert_eq!(captured_at, at(240));
}

/// Another T3 server, linked to the machine at the proxy's address.
struct Linked<'a> {
    proxy: &'a Proxy,
    token: &'a str,
    session: String,
}

impl<'a> Linked<'a> {
    /// Takes the last step of linking, with the machine live.
    async fn new(proxy: &'a Proxy) -> Self {
        let url = format!("http://127.0.0.1:{}/oauth/mcp/token", proxy.port);
        let answer = proxy.http.post(url).form(&[("code", "c")]).send().await;
        let answer: Value = answer.unwrap().json().await.unwrap();
        assert_eq!(answer["access_token"], "link-token");
        Self {
            proxy,
            token: "link-token",
            session: String::new(),
        }
    }

    async fn post(&self, message: Value) -> reqwest::Response {
        let url = format!("http://127.0.0.1:{}/mcp", self.proxy.port);
        let request = self.proxy.http.post(url).bearer_auth(self.token);
        let request = request.header("mcp-session-id", &self.session);
        request.json(&message).send().await.unwrap()
    }

    /// Opens a session as T3 does.
    async fn open(&mut self) {
        let initialize = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}},
        });
        let opened = self.post(initialize).await;
        assert_eq!(opened.status(), 200);
        self.session = opened.headers()["mcp-session-id"].to_str().unwrap().into();
        let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert!(self.post(ready).await.status().as_u16() < 500);
    }

    async fn call(&self, tool: &str) -> reqwest::Response {
        let call = json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool},
        });
        self.post(call).await
    }
}

#[tokio::test]
async fn a_linked_server_opens_a_session_asleep_and_wakes_the_machine_with_a_call() {
    let (proxy, _client) = Proxy::live().await;
    let mut linked = Linked::new(&proxy).await;
    let stranger = Linked {
        proxy: &proxy,
        token: "someone-elses",
        session: String::new(),
    };
    assert_eq!(stranger.call("list").await.status(), 401, "the machine's");
    proxy.leave_alone().await;
    proxy.pause().await;
    let log = proxy.vm.log();

    linked.open().await;
    let initialize = json!({
        "jsonrpc": "2.0", "id": 7, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18"},
    });
    let opened: Value = linked.post(initialize.clone()).await.json().await.unwrap();
    assert_eq!(opened["id"], 7);
    assert_eq!(opened["result"]["protocolVersion"], "2025-06-18");
    let ping = json!({"jsonrpc": "2.0", "id": 8, "method": "ping"});
    assert_eq!(linked.post(ping).await.status(), 200);
    let url = format!("http://127.0.0.1:{}/mcp", proxy.port);
    let stream = proxy.http.get(&url).bearer_auth("link-token").send().await;
    assert_eq!(stream.unwrap().status(), 405);
    // Any web page can send these, and a 401 would end a link for good.
    assert_eq!(stranger.post(initialize).await.status(), 503);
    assert_eq!(stranger.call("list").await.status(), 503);
    assert_eq!(proxy.http.get(&url).send().await.unwrap().status(), 503);
    assert_eq!((proxy.vm.wakes(), proxy.vm.log()), (0, log));

    let unknown_session = linked.call("list").await;
    assert_eq!(unknown_session.status(), 404);
    assert_eq!(proxy.vm.wakes(), 1);
    linked.open().await;
    let answer: Value = linked.call("list").await.json().await.unwrap();
    // The machine's server checks that its token was issued for the address it is called at.
    assert_eq!(answer["host"], format!("127.0.0.1:{}", proxy.port));
    assert_eq!(proxy.vm.wakes(), 1);
}

#[tokio::test]
async fn a_tool_call_keeps_the_tunnel_open_until_it_ends() {
    let (proxy, _client) = Proxy::live().await;
    let mut linked = Linked::new(&proxy).await;
    linked.open().await;
    let call = linked.call("wait").await;
    assert_eq!(call.status(), 200);
    proxy.clock.advance(Duration::from_secs(600));
    tokio::time::sleep(A_LOOK).await;
    assert_eq!(proxy.vm.count("close tunnel"), 0);
    proxy.vm.waited.notify_one();
    assert_eq!(call.text().await.unwrap(), "waited");
    proxy.leave_alone().await;
}

#[tokio::test]
async fn a_link_lasts_until_it_expires_or_the_machine_ends_it() {
    let (proxy, _client) = Proxy::live().await;
    let mut linked = Linked::new(&proxy).await;
    let links = || {
        let read = |state: &State| state.machines[VM].proxy.link_tokens.clone();
        proxy.store.read(read)
    };
    assert_eq!(links()[0].expires_at, at(HOUR));
    linked.open().await;
    assert_eq!(linked.call("list").await.status(), 200);
    assert_eq!(links()[0].expires_at, at(30 * 24 * HOUR), "renewed");
    assert!(!format!("{:?}", links()).contains("link-token"));

    proxy.vm.unlinked.store(true, Ordering::SeqCst);
    assert_eq!(linked.call("list").await.status(), 401);
    assert_eq!(links(), []);
    proxy.leave_alone().await;
    assert_eq!(linked.call("list").await.status(), 503);
}

/// Writes down what would be opened, or fails with the error given.
#[derive(Default)]
struct Opened(Mutex<Vec<String>>, Mutex<Option<LauncherError>>);

impl Opened {
    fn answer(&self) -> Result<(), LauncherError> {
        self.1.lock().unwrap().clone().map_or(Ok(()), Err)
    }
}

#[async_trait]
impl LauncherRunner for Opened {
    async fn spawn(&self, spec: LaunchSpec) -> Result<(), LauncherError> {
        let args: Vec<_> = spec.args.iter().map(|arg| arg.to_string_lossy()).collect();
        let line = format!("{} {}", spec.program.display(), args.join(" "));
        self.0.lock().unwrap().push(line);
        self.answer()
    }

    async fn open_url(&self, url: &str) -> Result<(), LauncherError> {
        self.0.lock().unwrap().push(url.to_owned());
        self.answer()
    }
}

/// The app with a Paused machine that was captured at `at(0)`.
async fn captured(clock: Arc<FakeClock>) -> (Desktop, Arc<Opened>, u16) {
    let desktop = Desktop::new(clock).await;
    let paused = vm(VM, "calm-otter", "stopped");
    let path = format!("/v1/vms/{VM}");
    desktop.bruny.on(&path, 200, paused.clone());
    desktop.bruny.on("/v1/vms", 200, page(vec![paused], None));
    desktop.bruny.on("/v1/events", 200, page(vec![], None));
    let app = &desktop.app;
    app.store.add_machine(VM, "calm-otter").unwrap();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    set(&app.store, |record| {
        record.local_port = port;
        record.environment_id = Some("env-1".into());
        record.proxy.auth_session = Some(json!({"authenticated": true}));
    });
    let thread = |id: &str, updated: &str, relationship: Value| {
        json!({
            "id": id, "updatedAt": updated, "status": "idle",
            "lineage": {"relationshipToParent": relationship},
        })
    };
    let capture = json!({
        "manifest": {
            "capturedAt": at(0), "serverVersion": null, "perThreadSequences": {},
            "pauseOpId": null,
        },
        "shell": {"snapshotSequence": 1, "threads": [
            thread("old", "1970-01-01T00:00:01.000Z", Value::Null),
            thread("last", "1970-01-01T00:00:03.000Z", Value::Null),
            thread("agent", "1970-01-01T00:00:05.000Z", json!("subagent")),
            thread("fork", "1970-01-01T00:00:02.000Z", json!("fork")),
        ]},
    });
    let recordings = app.paths.recordings_dir(VM);
    std::fs::create_dir_all(&recordings).unwrap();
    std::fs::write(recordings.join("capture.json"), capture.to_string()).unwrap();
    let opened = Arc::new(Opened::default());
    app.launchers.set_runner(opened.clone());
    app.refresh_fleet().await;
    app.proxies.start(VM).await.unwrap();
    (desktop, opened, port)
}

#[tokio::test]
async fn t3_code_is_paired_then_opened_on_the_last_chat_without_waking() {
    let (desktop, opened, port) = captured(FakeClock::new(at(0))).await;
    let app = &desktop.app;
    assert_eq!(app.latest_thread(VM).as_deref(), Some("last"));
    let machine = app.fleet().machines[0].clone();
    assert_eq!(machine.latest_thread.as_deref(), Some("last"));
    assert!(!machine.paired && !machine.cache_stale);

    let last = Some("last".to_owned());
    app.open_in_t3_code(VM, last.clone()).await.unwrap();
    let pair = opened.0.lock().unwrap().pop().unwrap();
    let url = pair.strip_prefix("t3code://pair?pairingUrl=").unwrap();
    let url = urlencoding::decode(url).unwrap().into_owned();
    let code = url
        .strip_prefix(&format!("http://127.0.0.1:{port}/pair#token="))
        .unwrap();
    let form = [
        (
            "grant_type",
            "urn:ietf:params:oauth:grant-type:token-exchange",
        ),
        ("subject_token", code),
    ];
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = http.post(format!("http://127.0.0.1:{port}/oauth/token"));
    let paired = request.form(&form).send().await.unwrap();
    assert_eq!(paired.status(), 200);
    assert!(app.fleet().machines[0].paired);

    app.open_in_t3_code(VM, last).await.unwrap();
    app.open_in_t3_code(VM, None).await.unwrap();
    let front = if cfg!(target_os = "macos") {
        "open -b com.t3tools.t3code"
    } else {
        "t3code://"
    };
    assert_eq!(
        *opened.0.lock().unwrap(),
        ["t3code://threads/env-1/last", front]
    );
    let requests = desktop.bruny.requests();
    assert!(
        requests.iter().all(|r| r.starts_with("GET ")),
        "{requests:?}"
    );
}

#[tokio::test]
async fn pairing_before_the_machine_was_ever_reached_asks_to_wake_it() {
    let (desktop, opened, _) = captured(FakeClock::new(at(0))).await;
    let app = &desktop.app;
    set(&app.store, |record| record.proxy.auth_session = None);
    let error = app.open_in_t3_code(VM, None).await.unwrap_err();
    assert_eq!(error.to_string(), "Wake calm-otter first to pair it");
    assert_eq!(*opened.0.lock().unwrap(), [] as [String; 0]);
}

/// With what macOS's `open` prints for a link, and for a bundle id, that no app has.
#[tokio::test]
async fn opening_t3_code_says_when_it_is_not_installed() {
    let (desktop, opened, _) = captured(FakeClock::new(at(0))).await;
    for (printed, expected) in [
        (
            "No application knows how to open URL the link (Error Domain=NSOSStatusErrorDomain Code=-10814 \"kLSApplicationNotFoundErr: E.g. no application claims the file\").",
            "T3 Code Desktop is not installed",
        ),
        (
            "LSCopyApplicationURLsForBundleIdentifier() failed while trying to determine the application with bundle identifier com.t3tools.t3code.",
            "T3 Code Desktop is not installed",
        ),
        ("something else", "something else"),
    ] {
        *opened.1.lock().unwrap() = Some(LauncherError::Other(printed.into()));
        let error = desktop.app.open_in_t3_code(VM, None).await.unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
}

#[tokio::test]
async fn a_machine_being_restored_is_not_opened_or_woken() {
    let (desktop, opened, _) = captured(FakeClock::new(at(0))).await;
    let app = &desktop.app;
    assert!(app.proxies.suspend(VM).await);
    for refused in [
        app.open_in_t3_code(VM, None).await,
        app.wake_and_refresh(VM).await,
    ] {
        let error = refused.unwrap_err().to_string();
        assert!(error.contains("being restored"), "{error}");
    }
    assert!(app.proxies.machine(VM).is_none());

    app.proxies.start(VM).await.unwrap();
    app.open_in_t3_code(VM, None).await.unwrap();
    assert_eq!(opened.0.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_wake_seen_in_brunys_events_marks_the_cache_stale_for_good() {
    let clock = FakeClock::new(at(2 * HOUR));
    let (desktop, _, _) = captured(clock.clone()).await;
    let app = &desktop.app;
    let paused = event("vm.stop.succeeded", "system", 1200);
    let events = |items| desktop.bruny.on("/v1/events", 200, page(items, None));
    events(vec![paused.clone()]);
    tokio::spawn(app.clone().run());
    until("the events", || !app.activity(None, 10).is_empty()).await;
    let is_stale = || app.fleet().machines[0].cache_stale;
    assert!(!is_stale(), "a Native Idle Pause");

    events(vec![event("vm.start", "user", HOUR), paused]);
    until("the wake", || {
        clock.advance(Duration::from_secs(120));
        is_stale()
    })
    .await;
    assert!(desktop.record(VM).cache_stale, "kept across a restart");
    assert_eq!(app.latest_thread(VM).as_deref(), Some("last"));
}

#[tokio::test]
async fn deleting_a_paired_machine_says_what_t3_code_still_lists() {
    let (desktop, _, _) = captured(FakeClock::new(at(0))).await;
    let app = &desktop.app;
    app.store.add_machine("vm-2", "brave-heron").unwrap();
    let other = vm("vm-2", "brave-heron", "stopped");
    desktop.bruny.on("/v1/vms/vm-2", 200, other);
    set(&app.store, |record| {
        record.proxy.client_tokens = vec!["token".into()];
    });
    app.delete_machine("vm-2", true).await.unwrap();
    assert_eq!(app.fleet().t3_removals, [] as [String; 0], "never paired");
    app.delete_machine(VM, true).await.unwrap();
    assert_eq!(app.fleet().t3_removals, ["calm-otter"]);
    app.dismiss_t3_removal("calm-otter").unwrap();
    assert_eq!(app.fleet().t3_removals, [] as [String; 0]);
}

#[tokio::test]
async fn a_refused_message_is_shown_to_the_user_alone_until_dismissed() {
    let (desktop, ..) = captured(FakeClock::new(at(0))).await;
    let app = &desktop.app;
    app.proxies.suspend(VM).await;
    let queue = app.paths.queue_file(VM);
    std::fs::create_dir_all(queue.parent().unwrap()).unwrap();
    let refused = json!([{
        "type": "message.dispatch", "commandId": "c1", "text": "Fix the login",
        "refusal": "Thread t1 is archived.",
    }]);
    std::fs::write(queue, refused.to_string()).unwrap();
    app.proxies.start(VM).await.unwrap();

    let shown = serde_json::to_value(app.fleet()).unwrap();
    let message = json!({"id": "c1", "text": "Fix the login", "reason": "Thread t1 is archived."});
    assert_eq!(shown["machines"][0]["undelivered"], json!([message]));
    let mut settings = app.settings();
    settings.mcp_port = 0;
    app.save_settings(settings).unwrap();
    use_test_token(app);
    let server = McpServer::new(app.clone());
    let address = server.start().await.unwrap();
    let (listed, _) = call(address, "list_machines", json!({})).await;
    assert!(listed.contains("calm-otter") && !listed.contains("Fix the login"));

    app.dismiss_message(VM, "c1").unwrap();
    assert_eq!(app.fleet().machines[0].undelivered, []);
}
