//! The real proxy over a machine that is left alone, captured and Paused.

use crate::lifecycle::{Desktop, PAUSE};
use crate::support::until;
use async_trait::async_trait;
use axum::extract::ws::{Message as ServerMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, SecondsFormat};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::bruny::{BrunyApiError, PowerState};
use t3bruny_lib::clock::{Clock, FakeClock};
use t3bruny_lib::contracts::{ProxyRuntime, Transport, TransportError, TunnelEndpoint};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::proxy::upstream::Upstream;
use t3bruny_lib::proxy::{
    ProxyContext, ProxyMachine, ProxyManager, ProxyPhase, UndeliveredMessage, serve,
};
use t3bruny_lib::store::{MachineRecord, Store};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

pub const VM: &str = "vm-1";
const TOKEN: &str = "client-token";
const ASSET: &str = "/api/assets/tok/a.png";
/// Long enough for the proxy to have looked at the machine again.
pub const A_LOOK: Duration = Duration::from_millis(1300);

/// The machine, for the proxy as its transport, the rest of the app and its T3 server.
#[derive(Default)]
pub struct Machine {
    port: AtomicUsize,
    power: Mutex<Option<PowerState>>,
    tunnel_open: AtomicBool,
    pub wake_fails: AtomicBool,
    /// Its tunnel breaks.
    pub unreachable: AtomicBool,
    /// Bruny does not answer whether it runs.
    bruny_down: AtomicBool,
    /// The connection to Bruny breaks as it is asked for a wake.
    wake_lost: AtomicBool,
    /// Its T3 server answers no Capture.
    pub captures_fail: AtomicBool,
    /// It takes no token that was issued to a linked server.
    pub unlinked: AtomicBool,
    /// Ends the tool call `wait`.
    pub waited: tokio::sync::Notify,
    wakes: AtomicUsize,
    /// What reached the machine, and its tunnel opening and closing.
    log: Mutex<Vec<String>>,
    /// The row of chat `t1`.
    row: Mutex<Value>,
}

impl Machine {
    async fn start() -> Arc<Self> {
        let machine = Arc::new(Self::default());
        machine.set_power(PowerState::Running);
        machine.set_row(json!({"status": "idle"}));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        machine.port.store(port.into(), Ordering::SeqCst);
        let router = Router::new()
            .route("/ws", get(rpc))
            .fallback(plain)
            .with_state(machine.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        machine
    }

    pub fn set_power(&self, power: PowerState) {
        *self.power.lock().unwrap() = Some(power);
    }

    pub fn set_row(&self, mut row: Value) {
        row["id"] = json!("t1");
        row["updatedAt"] = json!("1970-01-01T00:00:00.000Z");
        *self.row.lock().unwrap() = row;
    }

    fn note(&self, what: impl Into<String>) {
        self.log.lock().unwrap().push(what.into());
    }

    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    pub fn count(&self, what: &str) -> usize {
        self.log().iter().filter(|line| *line == what).count()
    }

    pub fn wakes(&self) -> usize {
        self.wakes.load(Ordering::SeqCst)
    }
}

fn shell(row: &Value) -> Value {
    json!({
        "snapshotSequence": 40, "eventLogId": "log-1", "projects": [], "archivedThreads": [],
        "threads": [row],
    })
}

fn chat(thread: &str) -> Value {
    json!({
        "snapshotSequence": 7, "eventLogId": "log-1", "historyCursor": null,
        "projection": {"thread": {"id": thread}, "turnItems": []},
    })
}

async fn plain(State(m): State<Arc<Machine>>, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    m.note(format!("{} {path}", req.method()));
    match path.as_str() {
        "/.well-known/t3/environment" => {
            Json(json!({"environmentId": "env-1", "serverVersion": "0.0.42"})).into_response()
        }
        "/api/auth/session" => {
            Json(json!({"authenticated": true, "scopes": ["orchestration:read"]})).into_response()
        }
        "/api/orchestration/shell" if m.captures_fail.load(Ordering::SeqCst) => {
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        "/api/orchestration/shell" => Json(shell(&m.row.lock().unwrap())).into_response(),
        "/api/orchestration/threads/t1/bounded" => Json(chat("t1")).into_response(),
        "/api/orchestration/threads/t2/bounded" => Json(chat("t2")).into_response(),
        "/oauth/mcp/token" => {
            Json(json!({"access_token": "link-token", "token_type": "Bearer", "expires_in": 3600}))
                .into_response()
        }
        "/mcp" => mcp(m, req).await,
        ASSET => ([("content-type", "image/png")], "pixels").into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Its tools, for the server linked to it, in a session opened here.
async fn mcp(m: Arc<Machine>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let header = |name| parts.headers.get(name).and_then(|v| v.to_str().ok());
    let linked = header("authorization") == Some("Bearer link-token");
    if !linked || m.unlinked.load(Ordering::SeqCst) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let in_session = header("mcp-session-id") == Some("opened-by-t3");
    let host = header("host").unwrap().to_owned();
    let body = axum::body::to_bytes(body, usize::MAX).await;
    let call: Value = serde_json::from_slice(&body.unwrap()).unwrap();
    if call["method"] == "initialize" {
        return ([("mcp-session-id", "opened-by-t3")], "{}").into_response();
    }
    if !in_session {
        return StatusCode::NOT_FOUND.into_response();
    }
    if call["params"]["name"] == "wait" {
        let answer = futures_util::stream::once(async move {
            m.waited.notified().await;
            Ok::<_, std::io::Error>("waited")
        });
        return axum::body::Body::from_stream(answer).into_response();
    }
    let renewed = [("t3-link-expires-at", "1970-01-31T00:00:00.000Z")];
    (renewed, Json(json!({"host": host}))).into_response()
}

async fn rpc(State(m): State<Arc<Machine>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |socket| answer_rpc(m, socket))
}

async fn answer_rpc(m: Arc<Machine>, mut socket: WebSocket) {
    while let Some(Ok(msg)) = socket.recv().await {
        let ServerMsg::Text(text) = msg else { continue };
        let msg: Value = serde_json::from_str(&text).unwrap();
        if msg["_tag"] != "Request" {
            continue;
        }
        let (id, tag) = (&msg["id"], msg["tag"].as_str().unwrap());
        let chunk = |values: Value| json!({"_tag": "Chunk", "requestId": id, "values": values});
        let exit = |value: Value| {
            let exit = json!({"_tag": "Success", "value": value});
            json!({"_tag": "Exit", "requestId": id, "exit": exit})
        };
        let answer = match tag {
            "subscribeServerConfig" => chunk(json!([{"type": "snapshot", "config": {
                "environment": {"environmentId": "env-1"},
                "serverTime": "2020-01-01T00:00:00.000Z",
                "directEndpoints": ["http://10.0.0.5:3773"],
            }}])),
            "orchestration.subscribeShell" => {
                let snapshot = shell(&m.row.lock().unwrap());
                chunk(json!([{"kind": "snapshot", "snapshot": snapshot}, {"kind": "synchronized"}]))
            }
            "scheduledTasks.subscribe" => {
                m.note(tag);
                chunk(json!([{"tasks": []}]))
            }
            "assets.createUrl" => exit(json!({"relativeUrl": ASSET})),
            "orchestration.dispatchCommand" => {
                let command = &msg["payload"]["commandId"];
                m.note(format!("dispatch {command}"));
                if command.as_str().unwrap().starts_with("refused") {
                    let error = json!({"message": "Thread t1 is archived."});
                    let cause = json!([{"_tag": "Fail", "error": error}]);
                    let exit = json!({"_tag": "Failure", "cause": cause});
                    json!({"_tag": "Exit", "requestId": id, "exit": exit})
                } else {
                    exit(json!({"sequence": 41}))
                }
            }
            tag => {
                m.note(tag);
                exit(json!({"tag": tag}))
            }
        };
        let sent = socket.send(ServerMsg::text(answer.to_string())).await;
        if sent.is_err() {
            return;
        }
    }
}

/// As when Bruny is asked with no network.
async fn no_network() -> anyhow::Error {
    let request = reqwest::Client::new().get("http://127.0.0.1:1").send();
    BrunyApiError::Http(request.await.unwrap_err()).into()
}

#[async_trait]
impl Transport for Machine {
    async fn ensure_tunnel(&self, vm_id: &str) -> Result<TunnelEndpoint, TransportError> {
        if self.bruny_down.load(Ordering::SeqCst) {
            self.note("no answer");
            return Err(no_network().await.into());
        }
        if *self.power.lock().unwrap() != Some(PowerState::Running) {
            return Err(TransportError::NotRunning);
        }
        if self.unreachable.load(Ordering::SeqCst) {
            self.note("no tunnel");
            return Err(anyhow::anyhow!("the tunnel broke").into());
        }
        if !self.tunnel_open.swap(true, Ordering::SeqCst) {
            self.note("open tunnel");
        }
        Ok(self.tunnel_endpoint(vm_id).unwrap())
    }

    async fn close_tunnel(&self, _: &str) {
        if self.tunnel_open.swap(false, Ordering::SeqCst) {
            self.note("close tunnel");
        }
    }

    fn tunnel_endpoint(&self, _: &str) -> Option<TunnelEndpoint> {
        let port = self.port.load(Ordering::SeqCst) as u16;
        (self.tunnel_open.load(Ordering::SeqCst)).then_some(TunnelEndpoint { port })
    }
}

#[async_trait]
impl ProxyRuntime for Machine {
    fn record(&self, _: &str) -> Option<MachineRecord> {
        None
    }

    fn power_state(&self, _: &str) -> Option<PowerState> {
        *self.power.lock().unwrap()
    }

    fn has_active_turn(&self, _: &str) -> bool {
        unreachable!("the proxy itself knows")
    }

    async fn capture(&self, _: &str) -> anyhow::Result<()> {
        unreachable!("the proxy itself captures")
    }

    async fn request_wake(&self, _: &str) -> anyhow::Result<()> {
        self.wakes.fetch_add(1, Ordering::SeqCst);
        if self.wake_lost.load(Ordering::SeqCst) {
            return Err(no_network().await);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        anyhow::ensure!(!self.wake_fails.load(Ordering::SeqCst), "no capacity");
        self.set_power(PowerState::Running);
        Ok(())
    }
}

/// What `machine`'s proxy needs of the app, already paired with T3 Code.
fn context(
    machine: &Arc<Machine>,
    store: Arc<Store>,
    clock: Arc<FakeClock>,
    root: &Path,
) -> ProxyContext {
    store.add_machine(VM, "calm-otter").unwrap();
    let pair = |state: &mut t3bruny_lib::store::State| {
        let proxy = &mut state.machines.get_mut(VM).unwrap().proxy;
        proxy.upstream_token = Some("upstream-token".into());
        proxy.client_tokens = vec![TOKEN.into()];
        Ok(())
    };
    store.update(pair).unwrap();
    ProxyContext {
        transport: machine.clone(),
        runtime: machine.clone(),
        store,
        clock,
        paths: AppPaths::under(root),
    }
}

pub struct Proxy {
    pub vm: Arc<Machine>,
    pub clock: Arc<FakeClock>,
    pub machine: Arc<ProxyMachine>,
    pub store: Arc<Store>,
    pub port: u16,
    pub http: reqwest::Client,
    context: ProxyContext,
    _root: tempfile::TempDir,
}

impl Proxy {
    async fn start() -> Self {
        let vm = Machine::start().await;
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(root.path().join("state.json")).unwrap());
        let clock = FakeClock::new(DateTime::UNIX_EPOCH);
        let context = context(&vm, store.clone(), clock.clone(), root.path());
        let machine = ProxyMachine::new(VM, context.clone()).unwrap();
        let (port, _) = serve(machine.clone(), 0).await.unwrap();
        Self {
            vm,
            clock,
            machine,
            store,
            port,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            context,
            _root: root,
        }
    }

    /// With a client that saw the machine live, and its first Capture made.
    pub async fn live() -> (Self, Client) {
        let proxy = Self::start().await;
        let mut client = proxy.connect().await;
        client.request(1, "subscribeServerConfig", json!({})).await;
        assert_eq!(client.next().await["requestId"], 1);
        client
            .request(2, "orchestration.subscribeShell", json!({}))
            .await;
        assert_eq!(client.next().await["requestId"], 2);
        until("a Capture", || proxy.machine.manifest().is_some()).await;
        (proxy, client)
    }

    /// As `live`, then left alone until its tunnel closed.
    async fn torn_down() -> (Self, Client) {
        let (proxy, mut client) = Self::live().await;
        client.request(3, "assets.createUrl", json!({})).await;
        assert_eq!(client.next().await["exit"]["value"]["relativeUrl"], ASSET);
        assert_eq!(proxy.text(ASSET).await, "pixels");
        proxy.leave_alone().await;
        (proxy, client)
    }

    /// Until its tunnel closes.
    pub async fn leave_alone(&self) {
        self.clock.advance(Duration::from_secs(180));
        until("the teardown", || self.vm.count("close tunnel") == 1).await;
    }

    /// As `torn_down`, then Paused.
    async fn paused() -> (Self, Client) {
        let (proxy, client) = Self::torn_down().await;
        proxy.pause().await;
        (proxy, client)
    }

    /// Bruny pauses it.
    pub async fn pause(&self) {
        self.vm.set_power(PowerState::Paused);
        until("the pause", || {
            self.machine.phase() == ProxyPhase::CachedWhilePaused
        })
        .await;
    }

    /// As `paused`, with a message sent that Bruny could not be asked to wake it for.
    async fn paused_offline() -> (Self, Client) {
        let (proxy, mut client) = Self::paused().await;
        proxy.vm.bruny_down.store(true, Ordering::SeqCst);
        client.message(10, "hello").await;
        assert_eq!(client.next().await["exit"]["_tag"], "Success");
        until("its own attempts", || proxy.vm.count("no answer") == 3).await;
        (proxy, client)
    }

    /// Lets the proxy look at the machine again after `secs`.
    async fn after(&self, secs: u64) {
        self.clock.advance(Duration::from_secs(secs));
        tokio::time::sleep(A_LOOK).await;
    }

    async fn send(&self, method: &str, target: &str) -> reqwest::Response {
        let url = format!("http://127.0.0.1:{}{target}", self.port);
        let request = self.http.request(method.parse().unwrap(), url);
        request.bearer_auth(TOKEN).send().await.unwrap()
    }

    async fn text(&self, target: &str) -> String {
        let answer = self.send("GET", target).await;
        assert_eq!(answer.status(), 200, "{target}");
        answer.text().await.unwrap()
    }

    pub async fn json(&self, target: &str) -> Value {
        serde_json::from_str(&self.text(target).await).unwrap()
    }

    async fn ticket(&self, opens: &str) -> String {
        let target = format!("/api/auth/websocket-ticket/{opens}");
        let answer = self.send("POST", &target).await;
        let ticket: Value = answer.json().await.unwrap();
        ticket["ticket"].as_str().unwrap().to_owned()
    }

    async fn open(&self, target: &str) -> Result<Upstream, WsError> {
        let url = format!("ws://127.0.0.1:{}{target}", self.port);
        let opened = tokio_tungstenite::connect_async(url).await;
        opened.map(|(socket, _)| socket)
    }

    pub async fn connect(&self) -> Client {
        let ticket = self.ticket("rpc").await;
        let target = format!("/ws?wsTicket={ticket}&orchestrationProtocol=2");
        Client(self.open(&target).await.unwrap())
    }
}

/// T3 Code's end of the RPC socket.
pub struct Client(Upstream);

impl Client {
    async fn send(&mut self, msg: Value) {
        self.0.send(Message::text(msg.to_string())).await.unwrap();
    }

    pub async fn request(&mut self, id: u64, tag: &str, payload: Value) {
        self.send(json!({"_tag": "Request", "id": id, "tag": tag, "payload": payload}))
            .await;
    }

    async fn message(&mut self, id: u64, command_id: &str) {
        let text = format!("do {command_id}");
        let command = json!({"type": "message.dispatch", "commandId": command_id, "text": text});
        self.request(id, "orchestration.dispatchCommand", command)
            .await;
    }

    async fn frame(&mut self) -> Message {
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), self.0.next()).await;
            let frame = frame.expect("an answer in time").unwrap().unwrap();
            if !frame.is_pong() {
                return frame;
            }
        }
    }

    pub async fn next(&mut self) -> Value {
        serde_json::from_str(self.frame().await.to_text().unwrap()).unwrap()
    }

    /// Checks that the socket is open and nothing else was answered: the pong comes next.
    pub async fn assert_silent(&mut self) {
        self.send(json!({"_tag": "Ping"})).await;
        assert_eq!(self.next().await, json!({"_tag": "Pong"}));
    }

    pub async fn assert_closes_to_reconnect(&mut self) {
        match self.frame().await {
            Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), 1012),
            other => panic!("not a close: {other}"),
        }
    }
}

#[tokio::test]
async fn an_idle_tunnel_closes_after_a_capture_and_t3_code_stays_connected() {
    let (proxy, mut client) = Proxy::live().await;
    assert_eq!(proxy.machine.phase(), ProxyPhase::LiveConnected);
    // An open socket that only says it is there is not use.
    for step in [60, 60, 59] {
        proxy.clock.advance(Duration::from_secs(step));
        client.0.send(Message::Ping("".into())).await.unwrap();
        client
            .request(9, "server.reportClientActivity", json!({}))
            .await;
        assert_eq!(client.next().await["exit"]["_tag"], "Success");
        client.assert_silent().await;
        tokio::time::sleep(A_LOOK).await;
    }
    assert_eq!(proxy.vm.count("close tunnel"), 0);
    proxy.clock.advance(Duration::from_secs(1));
    until("the teardown", || proxy.vm.count("close tunnel") == 1).await;

    assert_eq!(proxy.machine.phase(), ProxyPhase::CachedWhileRunning);
    let manifest = proxy.machine.manifest().unwrap();
    assert_eq!(manifest.captured_at, proxy.clock.now());
    assert_eq!(manifest.server_version.as_deref(), Some("0.0.42"));
    assert_eq!(manifest.per_thread_sequences["t1"], 7);
    assert_eq!(manifest.pause_op_id, None);
    let log = proxy.vm.log();
    assert_eq!(log.last().unwrap(), "close tunnel", "after the Capture");
    tokio::time::sleep(A_LOOK).await;
    client.assert_silent().await;
    assert_eq!(proxy.vm.log(), log, "the machine is left alone");
}

#[tokio::test]
async fn an_action_starts_the_grace_period_again() {
    let (proxy, mut client) = Proxy::live().await;
    proxy.clock.advance(Duration::from_secs(179));
    client.request(3, "projects.writeFile", json!({})).await;
    assert_eq!(client.next().await["requestId"], 3);
    proxy.clock.advance(Duration::from_secs(179));
    tokio::time::sleep(A_LOOK).await;
    assert_eq!(proxy.vm.count("close tunnel"), 0);
    proxy.clock.advance(Duration::from_secs(1));
    until("the teardown", || proxy.vm.count("close tunnel") == 1).await;
}

#[tokio::test]
async fn an_agent_at_work_keeps_the_tunnel_open_until_it_waits_for_a_person() {
    let (proxy, _client) = Proxy::live().await;
    let turn = |request: Value| json!({"status": "running", "activeRunId": "r1", "pendingRuntimeRequest": request});
    proxy.vm.set_row(turn(Value::Null));
    proxy.clock.advance(Duration::from_secs(60));
    until("the turn", || proxy.machine.has_active_turn()).await;
    for _ in 0..2 {
        proxy.clock.advance(Duration::from_secs(180));
        tokio::time::sleep(A_LOOK).await;
    }
    assert_eq!(proxy.vm.count("close tunnel"), 0);

    proxy
        .vm
        .set_row(turn(json!({"id": "q1", "kind": "command"})));
    proxy.clock.advance(Duration::from_secs(60));
    until("the approval", || !proxy.machine.has_active_turn()).await;
    assert_eq!(proxy.vm.count("close tunnel"), 0);
    proxy.clock.advance(Duration::from_secs(180));
    until("the teardown", || proxy.vm.count("close tunnel") == 1).await;
}

#[tokio::test]
async fn recordings_answer_without_the_machine_while_it_runs_and_while_it_is_paused() {
    let (proxy, mut first) = Proxy::torn_down().await;
    let log = proxy.vm.log();
    for power in [PowerState::Running, PowerState::Paused] {
        proxy.vm.set_power(power);
        proxy.clock.advance(Duration::from_secs(3600));
        tokio::time::sleep(A_LOOK).await;
        let phase = match power {
            PowerState::Running => ProxyPhase::CachedWhileRunning,
            _ => ProxyPhase::CachedWhilePaused,
        };
        assert_eq!(proxy.machine.phase(), phase);

        let descriptor = proxy.json("/.well-known/t3/environment").await;
        assert_eq!(descriptor["environmentId"], "env-1");
        assert_eq!(proxy.json("/api/auth/session").await["authenticated"], true);
        for path in ["/mcp", "/oauth/mcp/token"] {
            let url = format!("http://127.0.0.1:{}{path}", proxy.port);
            let own = proxy.http.post(url).bearer_auth("issued-by-t3");
            assert_eq!(own.send().await.unwrap().status(), 503, "{path}");
        }
        let captured = shell(&proxy.vm.row.lock().unwrap());
        assert_eq!(proxy.json("/api/orchestration/shell").await, captured);
        let resumed = "/api/orchestration/shell?resumeFrom=40&eventLogId=log-1";
        assert_eq!(proxy.json(resumed).await, json!({"resumable": true}));
        let thread = "/api/orchestration/threads/t1/bounded?deferWork=1";
        assert_eq!(proxy.json(thread).await, chat("t1"));
        assert_eq!(proxy.text(ASSET).await, "pixels");

        let mut client = proxy.connect().await;
        client.request(1, "subscribeServerConfig", json!({})).await;
        let config = client.next().await["values"][0]["config"].clone();
        let now = proxy.clock.now();
        let now = now.to_rfc3339_opts(SecondsFormat::Millis, true);
        assert_eq!(config["serverTime"], now);
        assert_eq!(config["environment"]["environmentId"], "env-1");
        assert_eq!(config.get("directEndpoints"), None);
        let subscribe = "orchestration.subscribeShell";
        client.request(2, subscribe, json!({})).await;
        let synchronized = json!({"kind": "synchronized"});
        let snapshot = json!({"kind": "snapshot", "snapshot": captured});
        let items = client.next().await["values"].clone();
        assert_eq!(items, json!([snapshot, synchronized]));
        let cursor = json!({"afterSequence": 40, "eventLogId": "log-1"});
        client.request(3, subscribe, cursor).await;
        assert_eq!(client.next().await["values"], json!([synchronized]));
        let thread = json!({
            "threadId": "t1", "acceptBoundedSnapshot": true, "requestCompletionMarker": true,
        });
        client
            .request(4, "orchestration.subscribeThread", thread)
            .await;
        let mut snapshot = chat("t1");
        snapshot["kind"] = json!("snapshot");
        let items = client.next().await["values"].clone();
        assert_eq!(items, json!([snapshot, synchronized]));
        client.request(5, "assets.createUrl", json!({})).await;
        assert_eq!(client.next().await["exit"]["value"]["relativeUrl"], ASSET);
        client.assert_silent().await;

        let ticket = proxy.ticket("media").await;
        for stream in ["/api/device-hub/d/stream", "/api/preview-stream/tab"] {
            let target = format!("{stream}?wsTicket={ticket}");
            assert_eq!(proxy.send("GET", &target).await.status(), 503);
        }
        let tunnel = format!("/api/preview/tunnel?port=5173&wsTicket={ticket}");
        let Err(WsError::Http(refusal)) = proxy.open(&tunnel).await else {
            panic!("not refused");
        };
        assert_eq!(refusal.status(), 403);
        assert_eq!(refusal.headers()["x-t3-tunnel-port-refused"], "1");
    }
    first.assert_silent().await;
    assert_eq!(proxy.vm.log(), log, "nothing reached the machine");
    assert_eq!(proxy.vm.wakes(), 0);
}

#[tokio::test]
async fn messages_outlast_a_failed_wake_and_arrive_once_in_order_before_the_reconnect() {
    let (proxy, mut client) = Proxy::paused().await;
    proxy.vm.wake_fails.store(true, Ordering::SeqCst);
    for (id, command) in [(10, "first"), (11, "second")] {
        client.message(id, command).await;
        let accepted = client.next().await;
        assert_eq!(accepted["requestId"], id);
        assert_eq!(accepted["exit"]["value"], json!({"sequence": 40}));
    }
    until("the failed wake", || proxy.vm.wakes() > 0).await;
    tokio::time::sleep(A_LOOK).await;
    client.assert_silent().await;
    assert_eq!(proxy.vm.count("open tunnel"), 1, "only before the teardown");

    // Woken elsewhere.
    proxy.vm.set_power(PowerState::Running);
    client.assert_closes_to_reconnect().await;
    let dispatched = || {
        let log = proxy.vm.log().into_iter();
        log.filter(|line| line.starts_with("dispatch"))
            .collect::<Vec<_>>()
    };
    let expected = [r#"dispatch "first""#, r#"dispatch "second""#];
    assert_eq!(dispatched(), expected);

    let mut client = proxy.connect().await;
    client.request(1, "subscribeServerConfig", json!({})).await;
    assert_eq!(client.next().await["requestId"], 1);
    assert_eq!(dispatched(), expected, "each once");
}

#[tokio::test]
async fn a_message_wakes_the_machine_or_opens_its_tunnel_again() {
    let (torn_down, paused) = tokio::join!(Proxy::torn_down(), Proxy::paused());
    for ((proxy, mut client), wakes) in [(torn_down, 0), (paused, 1)] {
        client.message(10, "hello").await;
        assert_eq!(client.next().await["exit"]["_tag"], "Success");
        client.assert_closes_to_reconnect().await;
        assert_eq!(proxy.vm.count(r#"dispatch "hello""#), 1);
        assert_eq!(proxy.vm.wakes(), wakes);
        assert_eq!(proxy.machine.phase(), ProxyPhase::LiveConnected);
    }
}

#[tokio::test]
async fn a_refused_message_is_kept_and_the_next_one_delivered() {
    let (proxy, mut client) = Proxy::paused().await;
    let visit = json!({"type": "thread.visit", "commandId": "refused-visit"});
    client
        .request(9, "orchestration.dispatchCommand", visit)
        .await;
    assert_eq!(client.next().await["exit"]["_tag"], "Success");
    // Both before the wake they start is over.
    client.message(10, "refused").await;
    client.message(11, "second").await;
    for _ in 0..2 {
        assert_eq!(client.next().await["exit"]["_tag"], "Success");
    }
    client.assert_closes_to_reconnect().await;

    let dispatched = || {
        let log = proxy.vm.log().into_iter();
        log.filter(|line| line.starts_with("dispatch"))
            .collect::<Vec<_>>()
    };
    let expected = ["refused-visit", "refused", "second"].map(|id| format!("dispatch {id:?}"));
    assert_eq!(dispatched(), expected);
    let refused = [UndeliveredMessage {
        id: "refused".into(),
        text: "do refused".into(),
        reason: Some("Thread t1 is archived.".into()),
    }];
    assert_eq!(proxy.machine.undelivered(), refused);

    let restarted = || ProxyMachine::new(VM, proxy.context.clone()).unwrap();
    assert_eq!(restarted().undelivered(), refused);
    tokio::time::sleep(A_LOOK).await;
    assert_eq!(dispatched(), expected, "not sent again");
    proxy.machine.dismiss_message("refused").unwrap();
    assert_eq!(proxy.machine.undelivered(), []);
    assert_eq!(restarted().undelivered(), []);
}

#[tokio::test]
async fn a_message_wakes_the_machine_once_bruny_can_be_reached() {
    let (proxy, mut client) = Proxy::paused_offline().await;
    proxy.after(29).await;
    assert_eq!(proxy.vm.count("no answer"), 3);
    proxy.after(1).await;
    assert_eq!(proxy.vm.count("no answer"), 4);
    proxy.vm.bruny_down.store(false, Ordering::SeqCst);
    proxy.vm.wake_lost.store(true, Ordering::SeqCst);
    proxy.after(29).await;
    assert_eq!(proxy.vm.wakes(), 0);
    proxy.after(1).await;
    assert_eq!(proxy.vm.wakes(), 1);
    assert_eq!(proxy.machine.undelivered(), [], "it is still being tried");

    proxy.vm.wake_lost.store(false, Ordering::SeqCst);
    proxy.clock.advance(Duration::from_secs(30));
    client.assert_closes_to_reconnect().await;
    assert_eq!(proxy.vm.wakes(), 2);
    assert_eq!(proxy.vm.count(r#"dispatch "hello""#), 1);
    assert_eq!(proxy.machine.undelivered(), []);
}

#[tokio::test]
async fn a_wake_bruny_refused_is_not_tried_again() {
    let (proxy, mut client) = Proxy::paused_offline().await;
    proxy.vm.bruny_down.store(false, Ordering::SeqCst);
    proxy.vm.wake_fails.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        proxy.after(30).await;
        assert_eq!(proxy.vm.wakes(), 1);
    }
    let waiting = UndeliveredMessage {
        id: "hello".into(),
        text: "do hello".into(),
        reason: None,
    };
    assert_eq!(proxy.machine.undelivered(), [waiting]);

    // Woken elsewhere.
    proxy.vm.set_power(PowerState::Running);
    client.assert_closes_to_reconnect().await;
    assert_eq!(proxy.vm.count(r#"dispatch "hello""#), 1);
    assert_eq!(proxy.machine.undelivered(), []);
}

#[tokio::test]
async fn a_message_to_a_running_machine_never_undoes_a_later_pause() {
    let (proxy, mut client) = Proxy::torn_down().await;
    // Bruny says it runs, but it can't be reached.
    proxy.vm.unreachable.store(true, Ordering::SeqCst);
    client.message(10, "hello").await;
    assert_eq!(client.next().await["exit"]["_tag"], "Success");
    until("an attempt", || proxy.vm.count("no tunnel") > 0).await;
    // Its socket makes three, a second apart.
    tokio::time::sleep(Duration::from_secs(3)).await;
    proxy.pause().await;
    proxy.after(30).await;
    assert_eq!(proxy.vm.wakes(), 0);
    assert_eq!(proxy.machine.undelivered().len(), 1);
}

#[tokio::test]
async fn a_queue_without_a_message_never_wakes_the_machine() {
    let (proxy, mut client) = Proxy::paused().await;
    let visit = json!({"type": "thread.visit", "commandId": "visit"});
    client
        .request(9, "orchestration.dispatchCommand", visit)
        .await;
    assert_eq!(client.next().await["exit"]["_tag"], "Success");
    proxy.after(30).await;
    assert_eq!(proxy.vm.wakes(), 0);
    assert_eq!(proxy.machine.undelivered(), []);
}

#[tokio::test]
async fn a_message_left_from_an_earlier_pause_or_run_never_wakes_the_machine() {
    let left = |proxy: &Proxy| {
        proxy.vm.bruny_down.store(false, Ordering::SeqCst);
        proxy.vm.unreachable.store(true, Ordering::SeqCst);
    };
    let woken_elsewhere = async {
        let (proxy, _client) = Proxy::paused_offline().await;
        left(&proxy);
        proxy.vm.set_power(PowerState::Running);
        until("the wake", || {
            proxy.machine.phase() == ProxyPhase::CachedWhileRunning
        })
        .await;
        proxy.pause().await;
        proxy
    };
    let paused_by_the_app = async {
        let (proxy, _client) = Proxy::paused_offline().await;
        left(&proxy);
        let paused_at = Some(proxy.clock.now());
        let pause = |state: &mut t3bruny_lib::store::State| {
            state.machines.get_mut(VM).unwrap().paused_at = paused_at;
            Ok(())
        };
        proxy.store.update(pause).unwrap();
        proxy
    };
    let given_up = async {
        let (proxy, _client) = Proxy::paused_offline().await;
        left(&proxy);
        proxy.clock.advance(Duration::from_secs(10 * 60));
        proxy
    };
    let (a, b, c) = tokio::join!(woken_elsewhere, paused_by_the_app, given_up);
    // The app starts again.
    let restarted = ProxyMachine::new(VM, c.context.clone()).unwrap();
    serve(restarted.clone(), 0).await.unwrap();
    for proxy in [&a, &b, &c] {
        proxy.after(30).await;
        assert_eq!(proxy.vm.wakes(), 0);
        assert_eq!(proxy.machine.undelivered().len(), 1);
    }
    assert_eq!(restarted.undelivered().len(), 1);
}

#[tokio::test]
async fn what_only_the_machine_can_answer_wakes_it_and_then_t3_code_reconnects() {
    let (proxy, mut client) = Proxy::paused().await;
    client.request(10, "projects.writeFile", json!({})).await;
    let answer = client.next().await;
    assert_eq!(answer["requestId"], 10);
    assert_eq!(answer["exit"]["value"]["tag"], "projects.writeFile");
    client.assert_closes_to_reconnect().await;
    assert_eq!(proxy.vm.count("projects.writeFile"), 1);
    assert_eq!(proxy.vm.wakes(), 1);

    // A chat that no Capture holds.
    let (proxy, mut client) = Proxy::paused().await;
    let chat_2 = "/api/orchestration/threads/t2/bounded";
    assert_eq!(proxy.json(chat_2).await, chat("t2"));
    assert_eq!(proxy.vm.wakes(), 1);
    client.assert_closes_to_reconnect().await;
}

/// The proxies, as the pause pipeline is given them.
struct Proxies(ProxyManager);

#[async_trait]
impl ProxyRuntime for Proxies {
    fn record(&self, _: &str) -> Option<MachineRecord> {
        None
    }

    fn power_state(&self, _: &str) -> Option<PowerState> {
        None
    }

    fn has_active_turn(&self, vm_id: &str) -> bool {
        self.0.has_active_turn(vm_id)
    }

    async fn capture(&self, vm_id: &str) -> anyhow::Result<()> {
        self.0.capture(vm_id).await
    }

    async fn request_wake(&self, _: &str) -> anyhow::Result<()> {
        unreachable!("a pause never wakes")
    }
}

#[tokio::test]
async fn a_pause_captures_the_machine_before_its_tunnel_closes() {
    let clock = FakeClock::new(DateTime::UNIX_EPOCH);
    let desktop = Desktop::new(clock.clone()).await;
    desktop.pausable(VM, "calm-otter");
    let vm = Machine::start().await;
    let store = desktop.app.store.clone();
    let context = context(&vm, store.clone(), clock.clone(), desktop.root.path());
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let set_port = |state: &mut t3bruny_lib::store::State| {
        state.machines.get_mut(VM).unwrap().local_port = port;
        Ok(())
    };
    store.update(set_port).unwrap();
    let proxies = ProxyManager::new(context);
    let machine = proxies.start(VM).await.unwrap();
    machine.server(false).await.unwrap();
    until("the first Capture", || machine.manifest().is_some()).await;
    // Short of the next one the proxy makes by itself.
    clock.advance(Duration::from_secs(30));
    desktop.app.lifecycle.set_proxy(Arc::new(Proxies(proxies)));
    desktop.app.lifecycle.set_transport(vm.clone());

    let pause = desktop.app.pause_machine_pipeline(VM, PAUSE).await;

    pause.unwrap();
    assert_eq!(vm.log().last().unwrap(), "close tunnel");
    assert_eq!(vm.count("GET /api/orchestration/shell"), 2);
    assert!(!desktop.record(VM).cache_stale);
    assert_eq!(machine.phase(), ProxyPhase::CachedWhileRunning);
    vm.set_power(PowerState::Paused);
    until("the pause to be noted", || {
        machine.manifest().unwrap().pause_op_id.as_deref() == Some("op-1")
    })
    .await;
    let manifest = machine.manifest().unwrap();
    assert_eq!(manifest.captured_at, clock.now());
    assert_eq!(manifest.per_thread_sequences["t1"], 7);
}
