//! The real proxy over a machine that is left alone, captured and Paused.

use crate::connect::tcp_forward_ssh_script;
use crate::lifecycle::{Desktop, PAUSE};
use crate::support::{self, fake_executable, page, until};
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
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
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
/// What its T3 server leaves unanswered.
const UNANSWERED: &str = "projects.searchContents";
/// Long enough for the proxy to have looked at the machine again.
pub const A_LOOK: Duration = Duration::from_millis(1300);

/// The machine, for the proxy as its transport, the rest of the app and its T3 server.
#[derive(Default)]
pub struct Machine {
    port: AtomicUsize,
    power: Mutex<Option<PowerState>>,
    tunnel_open: AtomicBool,
    pub wake_fails: AtomicBool,
    /// It stopped, which Bruny has not reported yet.
    pub stopped_unreported: AtomicBool,
    /// How long a wake takes, in milliseconds.
    pub wake_takes: AtomicUsize,
    /// Its tunnel breaks.
    pub unreachable: AtomicBool,
    /// Bruny does not answer whether it runs.
    bruny_down: AtomicBool,
    /// The connection to Bruny breaks as it is asked for a wake.
    wake_lost: AtomicBool,
    /// Bruny does not say whether it runs, nor that it can't.
    stalls: AtomicBool,
    /// How many commands get lost, the last of them with the connection.
    loses: AtomicUsize,
    /// Its T3 server never sends a chat.
    chats_hang: AtomicBool,
    /// Its proxy, and the messages that showed as undelivered when the app was last told of them.
    proxy: OnceLock<Weak<ProxyMachine>>,
    shown: Mutex<Vec<UndeliveredMessage>>,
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
        machine.listen().await;
        machine
    }

    /// Has the next tunnel lead to another port.
    async fn listen(self: &Arc<Self>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        self.port.store(port.into(), Ordering::SeqCst);
        let router = Router::new()
            .route("/ws", get(rpc))
            .route("/api/preview/tunnel", get(echo))
            .fallback(plain)
            .with_state(self.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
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

    /// The commands it got, in order.
    fn dispatched(&self) -> Vec<String> {
        let log = self.log().into_iter();
        log.filter(|line| line.starts_with("dispatch")).collect()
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
        "/api/orchestration/threads/t1/bounded" if m.chats_hang.load(Ordering::SeqCst) => {
            std::future::pending().await
        }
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

async fn echo(upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|mut socket| async move {
        while let Some(Ok(msg)) = socket.recv().await {
            let _ = socket.send(msg).await;
        }
    })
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
            "orchestration.dispatchCommand" if m.loses.load(Ordering::SeqCst) > 0 => {
                if m.loses.fetch_sub(1, Ordering::SeqCst) == 1 {
                    return;
                }
                continue;
            }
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
            UNANSWERED => continue,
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
        while self.stalls.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if self.bruny_down.load(Ordering::SeqCst) {
            self.note("no answer");
            return Err(no_network().await.into());
        }
        let stopped = self.stopped_unreported.load(Ordering::SeqCst);
        if stopped || *self.power.lock().unwrap() != Some(PowerState::Running) {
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
        let takes = self.wake_takes.load(Ordering::SeqCst).max(50);
        tokio::time::sleep(Duration::from_millis(takes as u64)).await;
        anyhow::ensure!(!self.wake_fails.load(Ordering::SeqCst), "no capacity");
        self.stopped_unreported.store(false, Ordering::SeqCst);
        self.set_power(PowerState::Running);
        Ok(())
    }

    fn queue_changed(&self) {
        if let Some(proxy) = self.proxy.get().and_then(Weak::upgrade) {
            *self.shown.lock().unwrap() = proxy.undelivered();
        }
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
        vm.proxy.set(Arc::downgrade(&machine)).unwrap();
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

    pub fn recordings(&self) -> PathBuf {
        self.context.paths.recordings_dir(VM)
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
async fn a_new_preview_tunnel_in_use_starts_the_grace_period_again() {
    let (proxy, _client) = Proxy::live().await;
    let ticket = proxy.ticket("media").await;
    let tunnel = format!("/api/preview/tunnel?port=5173&wsTicket={ticket}");
    let mut page = proxy.open(&tunnel).await.unwrap();
    // One left open goes on sending, which counts only once.
    for step in [179, 90, 89] {
        proxy.clock.advance(Duration::from_secs(step));
        page.send(Message::text("GET /")).await.unwrap();
        assert_eq!(page.next().await.unwrap().unwrap().to_string(), "GET /");
        tokio::time::sleep(A_LOOK).await;
        assert_eq!(proxy.vm.count("close tunnel"), 0);
    }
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
async fn recordings_answer_while_a_running_machine_cannot_be_reached() {
    let (proxy, first) = Proxy::live().await;
    drop(first);
    proxy.vm.unreachable.store(true, Ordering::SeqCst);
    proxy.vm.stalls.store(true, Ordering::SeqCst);
    let get = |target: &'static str| {
        let answer = tokio::time::timeout(Duration::from_secs(8), proxy.json(target));
        async { answer.await.expect("the Capture in time") }
    };
    let (shell, thread) = tokio::join!(
        get("/api/orchestration/shell"),
        get("/api/orchestration/threads/t1/bounded"),
    );
    assert_eq!(shell["threads"][0]["id"], "t1");
    assert_eq!(thread, chat("t1"));

    // The tunnel broke, and the next one takes its time.
    proxy.vm.stalls.store(false, Ordering::SeqCst);
    until("the loss", || {
        proxy.machine.phase() == ProxyPhase::CachedWhileRunning
    })
    .await;
    proxy.vm.stalls.store(true, Ordering::SeqCst);
    proxy.vm.unreachable.store(false, Ordering::SeqCst);
    let mut client = proxy.connect().await;
    client
        .request(1, "orchestration.subscribeShell", json!({}))
        .await;
    assert_eq!(client.next().await["values"][0]["snapshot"], shell);
    client.assert_silent().await;
    assert_eq!(proxy.vm.count("open tunnel"), 1);
    proxy.vm.stalls.store(false, Ordering::SeqCst);
    client.assert_closes_to_reconnect().await;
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
    until("the app to be told", || {
        proxy.vm.shown.lock().unwrap().len() == 2
    })
    .await;
    tokio::time::sleep(A_LOOK).await;
    client.assert_silent().await;
    assert_eq!(proxy.vm.count("open tunnel"), 1, "only before the teardown");

    // Woken elsewhere.
    proxy.vm.set_power(PowerState::Running);
    client.assert_closes_to_reconnect().await;
    let dispatched = || proxy.vm.dispatched();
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

    let dispatched = || proxy.vm.dispatched();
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
    let waiting = [UndeliveredMessage {
        id: "hello".into(),
        text: "do hello".into(),
        reason: None,
    }];
    assert_eq!(proxy.machine.undelivered(), waiting);
    assert_eq!(*proxy.vm.shown.lock().unwrap(), waiting);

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
async fn messages_lost_with_their_connection_are_sent_again_in_order() {
    let (proxy, mut client) = Proxy::live().await;
    let messages = ["first", "second", "third", "fourth", "fifth"];
    proxy.vm.loses.store(messages.len(), Ordering::SeqCst);
    for (id, command) in (10..).zip(messages) {
        client.message(id, command).await;
    }
    for id in 10..15 {
        let accepted = client.next().await;
        assert_eq!(accepted["requestId"], id);
        assert_eq!(accepted["exit"]["_tag"], "Success");
    }
    client.assert_closes_to_reconnect().await;
    let expected = messages.map(|id| format!("dispatch {id:?}"));
    assert_eq!(proxy.vm.dispatched(), expected);
    assert_eq!((proxy.vm.wakes(), proxy.machine.undelivered()), (0, vec![]));

    // The chat that the message is for may not be there.
    let mut client = proxy.connect().await;
    client.request(1, "subscribeServerConfig", json!({})).await;
    client.next().await;
    proxy.vm.loses.store(2, Ordering::SeqCst);
    let create = json!({"type": "thread.create", "commandId": "create"});
    client
        .request(20, "orchestration.dispatchCommand", create)
        .await;
    client.message(21, "into it").await;
    for id in [20, 21] {
        let failed = client.next().await;
        assert_eq!(failed["requestId"], id);
        assert_eq!(failed["exit"]["_tag"], "Failure");
    }
    client.assert_closes_to_reconnect().await;
    assert_eq!(proxy.vm.dispatched(), expected);
}

#[tokio::test]
async fn a_lost_message_goes_through_the_tunnel_that_another_socket_opened_since() {
    let (proxy, mut client) = Proxy::live().await;
    proxy.vm.listen().await;
    let mut other = proxy.connect().await;
    other.request(1, "subscribeServerConfig", json!({})).await;
    assert_eq!(other.next().await["requestId"], 1);
    proxy.vm.loses.store(1, Ordering::SeqCst);
    client.message(10, "hello").await;
    let answer = client.next().await;
    assert_eq!(answer["exit"]["value"]["sequence"], 41, "the machine's own");
    client.assert_closes_to_reconnect().await;
    assert_eq!(proxy.vm.dispatched(), [r#"dispatch "hello""#]);
    tokio::time::sleep(A_LOOK).await;
    other.assert_silent().await;
    assert_eq!(proxy.machine.phase(), ProxyPhase::LiveConnected);
}

#[tokio::test]
async fn a_message_lost_as_the_machine_was_paused_elsewhere_waits_for_a_wake() {
    let (proxy, mut client) = Proxy::live().await;
    proxy.vm.stopped_unreported.store(true, Ordering::SeqCst);
    proxy.vm.loses.store(1, Ordering::SeqCst);
    client.message(10, "hello").await;
    assert_eq!(client.next().await["exit"]["_tag"], "Success");
    proxy.pause().await;
    proxy.after(30).await;
    client.assert_silent().await;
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

#[tokio::test]
async fn a_wake_goes_on_when_t3_code_drops_the_request_it_is_for() {
    let dropped = ["bounded", "voice"].map(|request| async move {
        let (proxy, _client) = Proxy::paused().await;
        proxy.vm.wake_takes.store(500, Ordering::SeqCst);
        let ticket = proxy.ticket("media").await;
        let voice = format!("/ws/voice?wsTicket={ticket}");
        let request = async {
            match request {
                "bounded" => drop(proxy.json("/api/orchestration/threads/t2/bounded").await),
                _ => drop(proxy.open(&voice).await),
            }
        };
        let dropped = tokio::time::timeout(Duration::from_millis(200), request).await;
        assert!(dropped.is_err() && proxy.vm.wakes() == 1);
        until("the wake", || {
            proxy.machine.phase() == ProxyPhase::LiveConnected
        })
        .await;
        assert_eq!(proxy.vm.wakes(), 1);
    });
    futures_util::future::join_all(dropped).await;
}

#[tokio::test]
async fn a_request_that_waited_for_a_wake_that_failed_starts_none_of_its_own() {
    let (proxy, mut client) = Proxy::paused().await;
    proxy.vm.wake_fails.store(true, Ordering::SeqCst);
    proxy.vm.wake_takes.store(500, Ordering::SeqCst);
    let chat_2 = "/api/orchestration/threads/t2/bounded";
    let dropped = tokio::time::timeout(Duration::from_millis(200), proxy.send("GET", chat_2)).await;
    assert!(dropped.is_err() && proxy.vm.wakes() == 1);
    client.request(10, "projects.writeFile", json!({})).await;
    assert_eq!(client.next().await["exit"]["_tag"], "Failure");
    assert_eq!(proxy.vm.wakes(), 1);

    // Asked for after the failure.
    assert_eq!(proxy.send("GET", chat_2).await.status(), 503);
    assert_eq!(proxy.vm.wakes(), 2);
}

#[tokio::test]
async fn a_request_from_before_a_pause_does_not_undo_it() {
    let (proxy, _client) = Proxy::torn_down().await;
    proxy.vm.stalls.store(true, Ordering::SeqCst);
    let pause = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        proxy.machine.forget_wake();
        proxy.vm.set_power(PowerState::Paused);
        proxy.vm.stalls.store(false, Ordering::SeqCst);
    };
    let request = proxy.send("POST", "/api/connect/anything");
    let (answer, ()) = tokio::join!(request, pause);
    assert_eq!(answer.status(), 503);
    assert_eq!(proxy.vm.wakes(), 0);
}

#[tokio::test]
async fn a_socket_does_not_undo_a_pause_for_what_came_before_it() {
    let paused = ["retried", "kept", "held", "lost"].map(|request| async move {
        let (proxy, mut client) = match request {
            "retried" => Proxy::torn_down().await,
            _ => Proxy::live().await,
        };
        if request == "kept" {
            // Its tunnel broke: a message is accepted without it.
            proxy.vm.unreachable.store(true, Ordering::SeqCst);
            proxy.text("/api/orchestration/shell").await;
            proxy.vm.unreachable.store(false, Ordering::SeqCst);
        }
        let stalls = |stalls| proxy.vm.stalls.store(stalls, Ordering::SeqCst);
        stalls(request != "lost");
        if request == "kept" || request == "held" {
            // The new socket is still looking at the machine.
            client = proxy.connect().await;
        }
        match request {
            "kept" => {
                client.message(10, "hello").await;
                assert_eq!(client.next().await["exit"]["_tag"], "Success");
            }
            "lost" => client.request(10, UNANSWERED, json!({})).await,
            _ => client.request(10, "projects.writeFile", json!({})).await,
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        proxy.machine.forget_wake();
        if request == "retried" {
            // The pause closes the tunnel under the first attempt.
            proxy.vm.unreachable.store(true, Ordering::SeqCst);
            stalls(false);
            until("the failure", || proxy.vm.count("no tunnel") == 1).await;
        }
        proxy.vm.set_power(PowerState::Paused);
        stalls(false);
        proxy.after(30).await;
        assert_eq!(proxy.vm.wakes(), 0, "{request}");

        // Asked for after the pause.
        proxy.vm.unreachable.store(false, Ordering::SeqCst);
        client.request(11, "projects.writeFile", json!({})).await;
        until("the wake", || proxy.vm.wakes() == 1).await;
    });
    futures_util::future::join_all(paused).await;
}

/// What T3 Code asks for on its own, or for a panel left open, as well as for a person.
fn asked_again() -> Vec<(&'static str, Value)> {
    vec![
        ("server.getConfig", json!({})),
        ("server.getHostResources", json!({})),
        ("server.getUsageSummary", json!({})),
        ("device.list", json!({})),
        ("orchestration.getThreadFamily", family("t1")),
        (
            "orchestration.getTurnItem",
            json!({"threadId": "t1", "itemId": "i"}),
        ),
        ("orchestration.getTurnDiff", json!({"threadId": "t1"})),
        ("orchestration.getFullThreadDiff", json!({"threadId": "t1"})),
        ("projects.listEntries", json!({"cwd": "/w"})),
        (
            "review.getDiffPreview",
            json!({"cwd": "/w", "file": "a.rs"}),
        ),
        ("pullRequests.list", json!({})),
        ("pullRequests.listStats", json!({})),
        ("issues.list", json!({})),
        ("issues.detail", json!({"number": 1})),
    ]
}

fn family(thread: &str) -> Value {
    json!({"threadId": thread, "compactShell": true, "compactIds": true})
}

fn terminal() -> Value {
    json!({"threadId": "t1", "terminalId": "term-1", "cwd": "/w"})
}

/// The text of the running shell that the event shows. T3 Code sends nothing to a terminal before
/// it was shown one.
fn shell_shown(event: &Value) -> &str {
    let event = &event["values"][0];
    assert_eq!(event["type"], "snapshot", "{event}");
    let shown = &event["snapshot"];
    assert_eq!(shown["status"], "running");
    assert_eq!(
        (&shown["threadId"], &shown["cwd"]),
        (&json!("t1"), &json!("/w"))
    );
    assert_eq!(shown["terminalId"], "term-1");
    shown["history"].as_str().unwrap()
}

impl Proxy {
    /// Everything in `asked_again` was read, then someone was at work and left.
    async fn read_then_changed() -> (Self, Client) {
        let (proxy, mut client) = Self::live().await;
        for (tag, payload) in asked_again() {
            client.request(4, tag, payload).await;
            assert_eq!(client.next().await["exit"]["_tag"], "Success", "{tag}");
        }
        client.request(5, "projects.writeFile", json!({})).await;
        assert_eq!(client.next().await["requestId"], 5);
        proxy.leave_alone().await;
        (proxy, client)
    }
}

#[tokio::test]
async fn what_t3_code_asks_for_again_by_itself_never_wakes_a_paused_machine() {
    let (proxy, _client) = Proxy::read_then_changed().await;
    proxy.pause().await;

    let mut client = proxy.connect().await;
    for (tag, payload) in asked_again() {
        client.request(12, tag, payload).await;
        assert_eq!(client.next().await["exit"]["value"]["tag"], tag);
    }
    // Not seen yet, and never recorded.
    for (tag, payload) in [
        ("orchestration.getThreadFamily", family("t2")),
        ("issues.detail", json!({"number": 2})),
        ("threadHandoff.options", json!({})),
        (
            "server.setTelemetryTier",
            json!({"tier": "full", "source": "fleet_sync"}),
        ),
    ] {
        client.request(13, tag, payload).await;
        let failed = client.next().await;
        let defect = &failed["exit"]["cause"][0]["defect"];
        assert_eq!(defect, "The machine is asleep", "{tag}");
    }
    client.assert_silent().await;
    assert_eq!(proxy.vm.wakes(), 0);
}

#[tokio::test]
async fn a_running_machine_is_asked_again_once_it_may_have_changed() {
    let mut asked = asked_again();
    asked.push(("threadHandoff.options", json!({})));
    let asked = asked.into_iter().map(|(tag, payload)| async move {
        let (proxy, mut client) = Proxy::read_then_changed().await;
        let before = proxy.vm.count(tag);
        client.request(10, tag, payload).await;
        assert_eq!(client.next().await["exit"]["value"]["tag"], tag);
        assert_eq!(proxy.vm.count(tag), before + 1, "{tag}");
        assert_eq!(proxy.vm.count("open tunnel"), 2, "{tag}");
        assert_eq!(proxy.vm.wakes(), 0, "{tag}");
    });
    futures_util::future::join_all(asked).await;
}

#[tokio::test]
async fn a_terminal_of_a_paused_machine_says_so_and_typing_wakes_it() {
    let (proxy, _client) = Proxy::paused().await;
    let mut client = proxy.connect().await;
    client.request(10, "terminal.attach", terminal()).await;
    assert!(shell_shown(&client.next().await).contains("asleep"));
    client.request(11, "terminal.resize", terminal()).await;
    let resized = client.next().await;
    assert_eq!(resized["requestId"], 11);
    assert_eq!(resized["exit"]["_tag"], "Success");
    // What a terminal sends as its window loses and gains the focus.
    for report in ["\u{1b}[O", "\u{1b}[I"] {
        let mut write = terminal();
        write["data"] = report.into();
        client.request(11, "terminal.write", write).await;
        assert_eq!(client.next().await["exit"]["_tag"], "Success");
    }
    client.assert_silent().await;
    assert_eq!(proxy.vm.wakes(), 0);

    client.request(12, "terminal.write", terminal()).await;
    let written = client.next().await;
    assert_eq!(written["exit"]["value"]["tag"], "terminal.write");
    client.assert_closes_to_reconnect().await;
    assert_eq!(proxy.vm.wakes(), 1);
    // The real one takes its place as T3 Code connects again.
    let mut client = proxy.connect().await;
    client.request(10, "terminal.attach", terminal()).await;
    assert_eq!(
        client.next().await["exit"]["value"]["tag"],
        "terminal.attach"
    );
    assert_eq!(proxy.vm.count("terminal.resize"), 0);
}

#[tokio::test]
async fn a_terminal_of_a_running_machine_opens_its_tunnel_again() {
    let (proxy, _client) = Proxy::torn_down().await;
    let mut client = proxy.connect().await;
    client.request(10, "terminal.attach", terminal()).await;
    assert_eq!(
        client.next().await["exit"]["value"]["tag"],
        "terminal.attach"
    );
    assert_eq!(proxy.vm.count("open tunnel"), 2);
    assert_eq!(proxy.vm.wakes(), 0);
}

#[tokio::test]
async fn a_machine_that_stopped_unreported_is_not_woken_for_what_nobody_asked() {
    let (proxy, mut client) = Proxy::read_then_changed().await;
    proxy.vm.stopped_unreported.store(true, Ordering::SeqCst);
    client.request(10, "terminal.attach", terminal()).await;
    client
        .request(11, "projects.listEntries", json!({"cwd": "/w"}))
        .await;
    assert!(shell_shown(&client.next().await).contains("asleep"));
    let seen = client.next().await;
    assert_eq!(seen["exit"]["value"]["tag"], "projects.listEntries");
    client.assert_silent().await;
    assert_eq!(proxy.vm.wakes(), 0);

    client.request(12, "terminal.write", terminal()).await;
    let written = client.next().await;
    assert_eq!(written["exit"]["value"]["tag"], "terminal.write");
    assert_eq!(proxy.vm.wakes(), 1);
}

#[tokio::test]
async fn an_unknown_request_fails_while_the_machine_sleeps_and_streams_go_on_waiting() {
    let (proxy, mut client) = Proxy::paused().await;
    for (id, tag) in [
        (11, "subscribeWorktreeSetup"),
        (12, "preview.list"),
        (13, "workflows.counts"),
        (14, "test.unknown"),
    ] {
        client.request(id, tag, json!({})).await;
    }
    client.assert_silent().await;
    let failed = client.next().await;
    assert_eq!(failed["requestId"], 14);
    let defect = &failed["exit"]["cause"][0]["defect"];
    assert_eq!(defect, "The machine is asleep");
    tokio::time::sleep(A_LOOK).await;
    client.assert_silent().await;
    assert_eq!(proxy.vm.wakes(), 0);

    // One that waits as the machine is woken gets its answer from there.
    client.request(15, "test.unknown", json!({})).await;
    client.request(16, "projects.writeFile", json!({})).await;
    for id in [12, 15, 16] {
        let answer = client.next().await;
        assert_eq!(answer["requestId"], id);
        assert_eq!(answer["exit"]["_tag"], "Success", "{id}");
    }
    client.assert_closes_to_reconnect().await;
    assert_eq!(proxy.vm.wakes(), 1);
}

#[tokio::test]
async fn an_unknown_request_is_answered_by_a_wake_that_another_request_started() {
    let (proxy, mut client) = Proxy::paused().await;
    proxy.vm.wake_takes.store(4000, Ordering::SeqCst);
    client.request(10, "test.unknown", json!({})).await;
    client.assert_silent().await;
    let chat_2 = "/api/orchestration/threads/t2/bounded";
    let (answer, _) = tokio::join!(client.next(), proxy.json(chat_2));
    assert_eq!(answer["exit"]["value"]["tag"], "test.unknown");
    assert_eq!(proxy.vm.wakes(), 1);
}

#[tokio::test]
async fn a_running_machine_is_never_called_asleep() {
    let (proxy, mut client) = Proxy::torn_down().await;
    // Unknown, and a probe that was never answered.
    for tag in ["test.unknown", "server.discoverSourceControl"] {
        client.request(10, tag, json!({})).await;
        let failed = client.next().await;
        let defect = &failed["exit"]["cause"][0]["defect"];
        assert_eq!(defect, "The machine is not connected", "{tag}");
    }
    assert_eq!(proxy.vm.count("open tunnel"), 1);
}

#[tokio::test]
async fn what_a_person_starts_or_waits_for_wakes_a_paused_machine() {
    let asked = [
        ("projects.searchEntries", json!({})),
        ("git.resolvePullRequest", json!({})),
        ("issues.create", json!({})),
        ("issues.list", json!({})),
        ("threadHandoff.start", json!({})),
        ("workflows.answer", json!({})),
        ("mcpApps.callTool", json!({})),
        ("peerLinks.pairClient", json!({})),
        ("server.setTelemetryTier", json!({"tier": "off"})),
        ("device.list", json!({"inspectOnly": true})),
    ];
    let asked = asked.map(|(tag, payload)| async move {
        let (proxy, mut client) = Proxy::paused().await;
        client.request(10, tag, payload).await;
        assert_eq!(client.next().await["exit"]["value"]["tag"], tag);
        assert_eq!(proxy.vm.wakes(), 1, "{tag}");
    });
    futures_util::future::join_all(asked).await;
}

#[tokio::test]
async fn a_web_page_cannot_use_the_link_of_another_t3_server() {
    let (proxy, _client) = Proxy::live().await;
    let url = |path: &str| format!("http://127.0.0.1:{}{path}", proxy.port);
    let linking = proxy.http.post(url("/oauth/mcp/token")).send().await;
    let link: Value = linking.unwrap().json().await.unwrap();
    let token = link["access_token"].as_str().unwrap();
    proxy.leave_alone().await;
    proxy.pause().await;

    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {}});
    let own = format!("http://127.0.0.1:{}", proxy.port);
    for path in [
        "/mcp",
        "/mcp/up/linear",
        "/oauth/mcp/token",
        "/oauth/mcp/register",
    ] {
        for origin in ["https://evil.com", "null", "t3code://app", &own] {
            for method in ["POST", "GET", "OPTIONS"] {
                let request = proxy.http.request(method.parse().unwrap(), url(path));
                let request = request.bearer_auth(token).header("origin", origin);
                let refused = request.json(&call).send().await.unwrap();
                assert_eq!(refused.status(), 403, "{method} {path} {origin}");
                let allowed = refused.headers().get("access-control-allow-origin");
                assert_eq!(allowed, None, "{method} {path} {origin}");
            }
        }
    }
    assert_eq!(proxy.vm.wakes(), 0);

    // T3 Code's own window asks for the rest.
    let session = proxy.http.get(url("/api/auth/session")).bearer_auth(TOKEN);
    let session = session.header("origin", "t3code://app").send().await;
    let session = session.unwrap();
    assert_eq!(session.status(), 200);
    assert_eq!(session.headers()["access-control-allow-origin"], "*");
    // The other server sends no `Origin`.
    let call = proxy.http.post(url("/mcp")).bearer_auth(token).json(&call);
    assert_ne!(call.send().await.unwrap().status(), 403);
    assert_eq!(proxy.vm.wakes(), 1);
}

#[tokio::test]
async fn a_capture_before_a_pause_ends_in_time_after_waiting_for_another() {
    let (proxy, _client) = Proxy::live().await;
    let reads = || proxy.vm.count("GET /api/orchestration/threads/t1/bounded");
    let before = reads();
    proxy.vm.chats_hang.store(true, Ordering::SeqCst);
    proxy.vm.set_row(json!({"status": "idle", "title": "new"}));
    proxy.clock.advance(Duration::from_secs(60));
    until("the passive Capture", || reads() == before + 1).await;
    proxy.clock.advance(Duration::from_secs(8));
    let machine = proxy.machine.clone();
    let capture = tokio::spawn(async move { machine.capture_before_pause().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    proxy.clock.advance(Duration::from_secs(3));
    until("its turn", || reads() == before + 2).await;
    proxy.clock.advance(Duration::from_secs(8));
    let captured = tokio::time::timeout(Duration::from_secs(5), capture).await;
    let manifest = captured.expect("within 11s of the pause").unwrap().unwrap();
    assert_eq!(manifest.captured_at.timestamp(), 71);
}

/// Gives the machine's proxy a port that is free.
fn use_free_port(store: &Store) -> u16 {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    let set_port = |state: &mut t3bruny_lib::store::State| {
        state.machines.get_mut(VM).unwrap().local_port = port;
        Ok(())
    };
    store.update(set_port).unwrap();
    port
}

#[tokio::test]
async fn quitting_marks_a_live_machine_stale_and_saves_what_was_recorded() {
    let mut proxy = Proxy::start().await;
    proxy.port = use_free_port(&proxy.store);
    let proxies = ProxyManager::new(proxy.context.clone());
    let machine = proxies.start(VM).await.unwrap();
    let mut client = proxy.connect().await;
    until("a Capture", || machine.manifest().is_some()).await;
    let entries = "projects.listEntries";
    client.request(1, entries, json!({"cwd": "/w"})).await;
    assert_eq!(client.next().await["exit"]["value"]["tag"], entries);
    let saved = || std::fs::read_to_string(proxy.recordings().join("cache.json")).unwrap();
    let is_stale = || proxy.store.read(|state| state.machines[VM].cache_stale);
    assert!(!saved().contains(entries) && !is_stale());

    proxies.stop_all();

    assert!(saved().contains(entries) && is_stale());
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
    use_free_port(&store);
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

#[tokio::test]
async fn a_machine_that_bruny_did_not_pause_is_reached_again() {
    let desktop = Desktop::new(FakeClock::new(DateTime::UNIX_EPOCH)).await;
    let (app, bruny) = (&desktop.app, &desktop.bruny);
    let running = support::vm(VM, "calm-otter", "running");
    bruny.on(&format!("/v1/vms/{VM}"), 200, running.clone());
    bruny.on("/v1/vms", 200, page(vec![running], None));
    app.refresh_fleet().await;
    let vm = Machine::start().await;
    let ssh = tcp_forward_ssh_script(vm.port.load(Ordering::SeqCst) as u16);
    let ssh = fake_executable(&desktop.root.path().join("ssh"), &ssh);
    app.transport.set_ssh_program(ssh);
    app.store.add_machine(VM, "calm-otter").unwrap();
    let set_up = |state: &mut t3bruny_lib::store::State| {
        let record = state.machines.get_mut(VM).unwrap();
        record.local_port = 0;
        record.proxy.upstream_token = Some("upstream-token".into());
        Ok(())
    };
    app.store.update(set_up).unwrap();
    let runtime = Arc::downgrade(app);
    app.lifecycle.set_proxy(Arc::new(runtime));
    let machine = app.proxies.start(VM).await.unwrap();
    machine.server(false).await.unwrap();
    let captures = || vm.count("GET /api/orchestration/shell");
    until("the first Capture", || machine.manifest().is_some()).await;
    for status in [500, 409] {
        bruny.on(&format!("/v1/vms/{VM}/actions"), status, json!({}));
        let captured = captures();

        app.pause_machine_pipeline(VM, PAUSE).await.unwrap_err();

        assert_eq!(captures(), captured + 1);
        assert!(desktop.record(VM).cache_stale, "it goes on");
        machine.server(false).await.unwrap();
        assert_eq!(machine.phase(), ProxyPhase::LiveConnected);
    }
}
