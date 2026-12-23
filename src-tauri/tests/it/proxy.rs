//! The real proxy on 127.0.0.1 between a T3 Code client and a fake T3 server.

use crate::support::until;
use async_trait::async_trait;
use axum::extract::ws::{Message as ServerMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::DateTime;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::bruny::PowerState;
use t3bruny_lib::clock::FakeClock;
use t3bruny_lib::contracts::{ProxyRuntime, Transport, TransportError, TunnelEndpoint};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::proxy::upstream::Upstream;
use t3bruny_lib::proxy::{ProxyContext, ProxyMachine, ProxyManager, serve};
use t3bruny_lib::store::{MachineRecord, Store};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as WsError, Message, http};

const VM: &str = "vm-1";
const UPSTREAM_TOKEN: &str = "upstream-token";
const GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";

/// T3 Code's server on the machine. It accepts only `UPSTREAM_TOKEN`.
#[derive(Clone, Default)]
struct FakeT3 {
    /// Every request: its line and its headers.
    requests: Arc<Mutex<Vec<(String, HeaderMap)>>>,
    /// RPC messages, in order.
    rpc: Arc<Mutex<Vec<Value>>>,
}

impl FakeT3 {
    async fn start(&self) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = Router::new()
            .route("/ws", get(rpc))
            .route("/ws/voice", get(echo))
            .fallback(plain)
            .with_state(self.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        port
    }

    /// The headers of a request that came in.
    fn saw(&self, line: &str) -> Option<HeaderMap> {
        let requests = self.requests.lock().unwrap();
        let seen = requests.iter().find(|(l, _)| l == line);
        seen.map(|(_, headers)| headers.clone())
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn rpc(&self, kind: &str) -> Vec<Value> {
        let rpc = self.rpc.lock().unwrap();
        rpc.iter().filter(|m| m["_tag"] == kind).cloned().collect()
    }

    fn admit(&self, req: &Request) -> bool {
        let line = format!("{} {}", req.method(), req.uri());
        let headers = req.headers().clone();
        let admitted = headers
            .get("authorization")
            .is_some_and(|v| v == &format!("Bearer {UPSTREAM_TOKEN}"));
        self.requests.lock().unwrap().push((line, headers));
        admitted
    }
}

async fn plain(State(t3): State<FakeT3>, req: Request) -> Response {
    let admitted = t3.admit(&req);
    match req.uri().path() {
        "/.well-known/t3/environment" => Json(json!({
            "environmentId": "env-1", "label": "debian", "orchestrationProtocolVersion": 2,
        }))
        .into_response(),
        _ if !admitted => StatusCode::UNAUTHORIZED.into_response(),
        "/api/auth/session" => Json(json!({
            "authenticated": true, "scopes": ["orchestration:read", "orchestration:operate"],
            "permissions": ["p"], "expiresAt": "2026-01-01T00:00:00.000Z",
        }))
        .into_response(),
        _ => {
            let body = axum::body::to_bytes(req.into_body(), usize::MAX).await;
            let headers = [("x-t3-kept", "1"), ("access-control-allow-origin", "t3")];
            (StatusCode::CREATED, headers, body.unwrap()).into_response()
        }
    }
}

async fn echo(State(t3): State<FakeT3>, upgrade: WebSocketUpgrade, req: Request) -> Response {
    if !t3.admit(&req) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    upgrade.on_upgrade(|mut socket| async move {
        while let Some(Ok(msg)) = socket.recv().await {
            if socket.send(msg).await.is_err() {
                break;
            }
        }
    })
}

async fn rpc(State(t3): State<FakeT3>, upgrade: WebSocketUpgrade, req: Request) -> Response {
    if !t3.admit(&req) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    upgrade.on_upgrade(move |socket| answer_rpc(t3, socket))
}

fn config() -> Value {
    json!({
        "environment": {"environmentId": "env-1"},
        "directEndpoints": ["http://10.0.0.5:3773"],
        "motd": "é".repeat(100),
    })
}

/// Answers as T3 does with `frameParts=1`: large messages in parts, and a stream's next chunk
/// only once the one before is acked.
async fn answer_rpc(t3: FakeT3, mut socket: WebSocket) {
    while let Some(Ok(msg)) = socket.recv().await {
        let ServerMsg::Text(text) = msg else { continue };
        let msg: Value = serde_json::from_str(&text).unwrap();
        t3.rpc.lock().unwrap().push(msg.clone());
        let exit = |exit: Value| json!({"_tag": "Exit", "requestId": msg["id"], "exit": exit});
        let success = |value: Value| exit(json!({"_tag": "Success", "value": value}));
        let answer = match (msg["_tag"].as_str().unwrap(), msg["tag"].as_str()) {
            ("Ack", _) => json!({
                "_tag": "Chunk", "requestId": msg["requestId"], "values": [{"type": "afterAck"}],
            }),
            ("Request", Some("subscribeServerConfig")) => json!({
                "_tag": "Chunk", "requestId": msg["id"],
                "values": [{"version": 1, "type": "snapshot", "config": config()}],
            }),
            ("Request", Some("server.getConfig")) => success(config()),
            ("Request", Some("test.hang")) => continue,
            ("Request", Some("test.close")) => return,
            ("Request", Some("test.fail")) => exit(json!({
                "_tag": "Failure", "cause": [{"_tag": "Fail", "error": {"message": "no"}}],
            })),
            ("Request", Some(tag)) => success(json!({"tag": tag})),
            _ => continue,
        };
        let text: Vec<char> = answer.to_string().chars().collect();
        let mut parts = text.chunks(64).peekable();
        while let Some(part) = parts.next() {
            let mark = if parts.peek().is_some() { "\u{1e}" } else { "" };
            let frame = format!("{mark}{}", part.iter().collect::<String>());
            if socket.send(ServerMsg::text(frame)).await.is_err() {
                return;
            }
        }
    }
}

/// The machine as Bruny has it, for the transport and the runtime alike.
struct FakeMachine {
    port: u16,
    power: Mutex<PowerState>,
    /// Whether the app has heard of the power state.
    reported: bool,
    wake_fails: bool,
    tunnels: AtomicUsize,
    closed: AtomicUsize,
    wakes: AtomicUsize,
}

#[async_trait]
impl Transport for FakeMachine {
    async fn ensure_tunnel(&self, _: &str) -> Result<TunnelEndpoint, TransportError> {
        self.tunnels.fetch_add(1, Ordering::SeqCst);
        if *self.power.lock().unwrap() != PowerState::Running {
            return Err(TransportError::NotRunning);
        }
        Ok(TunnelEndpoint { port: self.port })
    }

    async fn close_tunnel(&self, _: &str) {
        self.closed.fetch_add(1, Ordering::SeqCst);
    }

    fn tunnel_endpoint(&self, _: &str) -> Option<TunnelEndpoint> {
        None
    }
}

#[async_trait]
impl ProxyRuntime for FakeMachine {
    fn record(&self, _: &str) -> Option<MachineRecord> {
        None
    }

    fn power_state(&self, _: &str) -> Option<PowerState> {
        self.reported.then(|| *self.power.lock().unwrap())
    }

    fn has_active_turn(&self, _: &str) -> bool {
        false
    }

    async fn capture(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn request_wake(&self, _: &str) -> anyhow::Result<()> {
        self.wakes.fetch_add(1, Ordering::SeqCst);
        anyhow::ensure!(!self.wake_fails, "no quota left for abx_secret");
        tokio::time::sleep(Duration::from_millis(50)).await;
        *self.power.lock().unwrap() = PowerState::Running;
        Ok(())
    }
}

struct Proxy {
    t3: FakeT3,
    vm: Arc<FakeMachine>,
    clock: Arc<FakeClock>,
    store: Arc<Store>,
    context: ProxyContext,
    machine: Arc<ProxyMachine>,
    port: u16,
    http: reqwest::Client,
    _root: tempfile::TempDir,
}

impl Proxy {
    async fn running() -> Self {
        Self::start(PowerState::Running, |_| {}).await
    }

    /// Paused, which the app has not heard yet, so that the transport is what says it.
    async fn paused() -> Self {
        Self::start(PowerState::Paused, |vm| vm.reported = false).await
    }

    async fn start(power: PowerState, change: impl FnOnce(&mut FakeMachine)) -> Self {
        let t3 = FakeT3::default();
        let mut vm = FakeMachine {
            port: t3.start().await,
            power: Mutex::new(power),
            reported: true,
            wake_fails: false,
            tunnels: AtomicUsize::new(0),
            closed: AtomicUsize::new(0),
            wakes: AtomicUsize::new(0),
        };
        change(&mut vm);
        let vm = Arc::new(vm);
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(root.path().join("state.json")).unwrap());
        store.add_machine(VM, "calm-otter").unwrap();
        let clock = FakeClock::new(DateTime::UNIX_EPOCH);
        let context = ProxyContext {
            transport: vm.clone(),
            runtime: vm.clone(),
            store: store.clone(),
            clock: clock.clone(),
            paths: AppPaths::under(root.path()),
        };
        let machine = ProxyMachine::new(VM, context.clone()).unwrap();
        machine
            .update(|proxy| {
                proxy.upstream_token = Some(UPSTREAM_TOKEN.into());
                proxy.client_tokens = vec!["client-token".into()];
            })
            .unwrap();
        let (port, _) = serve(machine.clone(), 0).await.unwrap();
        Self {
            t3,
            vm,
            clock,
            store,
            context,
            machine,
            port,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            _root: root,
        }
    }

    fn request(&self, method: &str, target: &str) -> reqwest::RequestBuilder {
        let url = format!("http://127.0.0.1:{}{target}", self.port);
        self.http.request(method.parse().unwrap(), url)
    }

    /// As T3 Code, already paired.
    fn authorized(&self, method: &str, target: &str) -> reqwest::RequestBuilder {
        self.request(method, target).bearer_auth("client-token")
    }

    async fn status(&self, method: &str, target: &str) -> u16 {
        let answer = self.request(method, target).send().await.unwrap();
        answer.status().as_u16()
    }

    async fn ticket(&self, opens: &str) -> String {
        let target = format!("/api/auth/websocket-ticket/{opens}");
        let answer = json(self.authorized("POST", &target)).await;
        answer["ticket"].as_str().unwrap().to_owned()
    }

    async fn open(&self, target: &str) -> Result<Upstream, http::Response<Option<Vec<u8>>>> {
        let url = format!("ws://127.0.0.1:{}{target}", self.port);
        match tokio_tungstenite::connect_async(url.into_client_request().unwrap()).await {
            Ok((socket, _)) => Ok(socket),
            Err(WsError::Http(refusal)) => Err(refusal),
            Err(e) => panic!("{e}"),
        }
    }

    async fn refusal(&self, target: &str) -> http::Response<Option<Vec<u8>>> {
        self.open(target).await.expect_err("a refusal")
    }

    async fn rpc(&self) -> Client {
        let ticket = self.ticket("rpc").await;
        let target =
            format!("/ws?wsTicket={ticket}&clientOs=mac&orchestrationProtocol=2&frameParts=1");
        Client(self.open(&target).await.expect("an RPC socket"))
    }

    fn set_power(&self, power: PowerState) {
        *self.vm.power.lock().unwrap() = power;
    }

    fn wakes(&self) -> usize {
        self.vm.wakes.load(Ordering::SeqCst)
    }

    fn tunnels(&self) -> usize {
        self.vm.tunnels.load(Ordering::SeqCst)
    }
}

/// The JSON of a request that must succeed.
async fn json(request: reqwest::RequestBuilder) -> Value {
    let answer = request.send().await.unwrap();
    assert_eq!(answer.status(), 200);
    answer.json().await.unwrap()
}

/// T3 Code's end of the RPC socket.
struct Client(Upstream);

impl Client {
    async fn send(&mut self, msg: Value) {
        self.0.send(Message::text(msg.to_string())).await.unwrap();
    }

    async fn request(&mut self, id: u64, tag: &str) {
        let payload = json!({});
        self.send(json!({"_tag": "Request", "id": id, "tag": tag, "payload": payload}))
            .await;
    }

    async fn frame(&mut self) -> Message {
        let frame = tokio::time::timeout(Duration::from_secs(10), self.0.next()).await;
        frame.expect("an answer in time").unwrap().unwrap()
    }

    async fn next(&mut self) -> Value {
        serde_json::from_str(self.frame().await.to_text().unwrap()).unwrap()
    }

    /// Checks that nothing else was answered: the pong comes next.
    async fn assert_silent(&mut self) {
        self.send(json!({"_tag": "Ping"})).await;
        assert_eq!(self.next().await, json!({"_tag": "Pong"}));
    }

    async fn close_code(&mut self) -> u16 {
        match self.frame().await {
            Message::Close(Some(frame)) => frame.code.into(),
            other => panic!("not a close: {other}"),
        }
    }
}

fn header<'a>(answer: &'a reqwest::Response, name: &str) -> &'a str {
    answer.headers()[name].to_str().unwrap()
}

fn upstream_bearer() -> String {
    format!("Bearer {UPSTREAM_TOKEN}")
}

#[tokio::test]
async fn only_requests_addressed_to_this_computer_are_served() {
    let proxy = Proxy::running().await;
    for (method, host, status) in [
        ("GET", "evil.com:42700", 403),
        ("GET", "127.0.0.1.evil.com", 403),
        ("OPTIONS", "evil.com:42700", 403),
        ("GET", "127.0.0.1:42700", 200),
        ("GET", "localhost:42700", 200),
        ("GET", "[::1]:42700", 200),
    ] {
        let request = proxy.request(method, "/.well-known/t3/environment");
        let answer = request.header("host", host).send().await.unwrap();
        assert_eq!(answer.status(), status, "{method} {host}");
    }
}

#[tokio::test]
async fn preflights_are_answered_without_the_machine() {
    let proxy = Proxy::paused().await;
    for target in ["/oauth/token", "/api/projects", "/ws"] {
        let answer = proxy.request("OPTIONS", target).send().await.unwrap();
        assert_eq!(answer.status(), 204);
        for (name, value) in [
            ("access-control-allow-origin", "*"),
            ("access-control-allow-methods", "GET, POST, OPTIONS"),
            (
                "access-control-allow-headers",
                "authorization, b3, traceparent, content-type, dpop, x-t3-orchestration-protocol",
            ),
            ("access-control-max-age", "600"),
        ] {
            assert_eq!(header(&answer, name), value);
        }
    }
    assert_eq!(proxy.tunnels(), 0);
}

#[tokio::test]
async fn t3_code_pairs_and_stays_paired_while_the_machine_is_paused() {
    let proxy = Proxy::running().await;
    let descriptor = json(proxy.request("GET", "/.well-known/t3/environment")).await;
    assert_eq!(descriptor["environmentId"], "env-1");
    assert_eq!(descriptor["label"], "calm-otter");

    let exchange = |grant: &str, code: &str| {
        let form = [("grant_type", grant), ("subject_token", code)];
        proxy.request("POST", "/oauth/token").form(&form)
    };
    let code = proxy.machine.auth.new_pairing_code();
    for (grant, code) in [(GRANT, "wrong"), ("password", code.as_str())] {
        let refused = exchange(grant, code).send().await.unwrap();
        assert_eq!(refused.status(), 400);
    }
    let paired = json(exchange(GRANT, &code)).await;
    assert_eq!(paired["token_type"], "Bearer");
    assert_eq!(paired["scope"], "orchestration:read orchestration:operate");
    assert_eq!(paired["permissions"], json!(["p"]));
    let token = paired["access_token"].as_str().unwrap();
    assert_ne!(token, UPSTREAM_TOKEN);
    let again = exchange(GRANT, &code).send().await.unwrap();
    assert_eq!(again.status(), 400, "a code works once");
    let saved = proxy
        .store
        .read(|state| state.machines[VM].proxy.client_tokens.clone());
    assert_eq!(saved, ["client-token", token]);

    proxy.set_power(PowerState::Paused);
    let asked = proxy.t3.count();
    let descriptor = json(proxy.request("GET", "/.well-known/t3/environment")).await;
    assert_eq!(descriptor["environmentId"], "env-1");
    let session = json(proxy.request("GET", "/api/auth/session").bearer_auth(token)).await;
    assert_eq!(session["authenticated"], true);
    assert_eq!(session["expiresAt"], "1979-12-30T00:00:00.000Z");
    for opens in ["rpc", "media"] {
        let target = format!("/api/auth/websocket-ticket/{opens}");
        let ticket = json(proxy.request("POST", &target).bearer_auth(token)).await;
        assert_eq!(ticket["expiresAt"], "1970-01-01T00:05:00.000Z");
    }
    for (method, target) in [
        ("GET", "/api/auth/session"),
        ("POST", "/api/auth/websocket-ticket/rpc"),
        ("POST", "/api/projects/mutate"),
    ] {
        assert_eq!(proxy.status(method, target).await, 401, "{target}");
    }
    assert_eq!((proxy.t3.count(), proxy.wakes()), (asked, 0));
}

#[tokio::test]
async fn pairing_waits_for_a_machine_never_seen_without_spending_the_code() {
    let proxy = Proxy::paused().await;
    let descriptor = proxy.status("GET", "/.well-known/t3/environment").await;
    assert_eq!(descriptor, 503);
    let code = proxy.machine.auth.new_pairing_code();
    let form = [("grant_type", GRANT), ("subject_token", code.as_str())];
    let pair = proxy.request("POST", "/oauth/token").form(&form);
    assert_eq!(pair.send().await.unwrap().status(), 503);
    assert!(proxy.machine.auth.redeem_pairing_code(&code));
    assert_eq!(proxy.wakes(), 0);
}

#[tokio::test]
async fn plain_requests_reach_t3_with_the_proxys_own_token() {
    let proxy = Proxy::running().await;
    let request = proxy
        .authorized("POST", "/api/projects/mutate?a=1")
        .header("x-t3-orchestration-protocol", "2")
        .header("cookie", "other-app=secret")
        .body("payload");
    let answer = request.send().await.unwrap();
    assert_eq!(answer.status(), 201);
    assert_eq!(header(&answer, "x-t3-kept"), "1");
    assert_eq!(header(&answer, "access-control-allow-origin"), "*");
    assert_eq!(answer.text().await.unwrap(), "payload");
    let seen = proxy.t3.saw("POST /api/projects/mutate?a=1").unwrap();
    assert_eq!(seen["authorization"], upstream_bearer());
    assert_eq!(seen["x-t3-orchestration-protocol"], "2");
    assert!(!seen.contains_key("cookie"));

    // An asset's URL is its own credential: the proxy lends it no other.
    proxy.status("GET", "/api/assets/tok/a.png").await;
    let seen = proxy.t3.saw("GET /api/assets/tok/a.png").unwrap();
    assert!(!seen.contains_key("authorization"));
}

#[tokio::test]
async fn rpc_passes_through_joined_acked_and_without_direct_endpoints() {
    let proxy = Proxy::running().await;
    let mut client = proxy.rpc().await;
    let mut expected = config();
    expected.as_object_mut().unwrap().remove("directEndpoints");

    client.request(1, "subscribeServerConfig").await;
    let chunk = client.next().await;
    assert_eq!(chunk["requestId"], 1);
    assert_eq!(chunk["values"][0]["config"], expected);
    client.assert_silent().await;
    client.send(json!({"_tag": "Ack", "requestId": 1})).await;
    let chunk = client.next().await;
    assert_eq!(chunk["values"], json!([{"type": "afterAck"}]));

    client.request(2, "server.getConfig").await;
    assert_eq!(client.next().await["exit"]["value"], expected);

    let interrupt = json!({"_tag": "Interrupt", "requestId": 1, "interruptors": []});
    client.send(interrupt.clone()).await;
    until("the interrupt", || {
        proxy.t3.rpc("Interrupt") == [interrupt.clone()]
    })
    .await;
    assert!(proxy.t3.rpc("Ping").is_empty(), "the proxy answers those");

    let line = "GET /ws?orchestrationProtocol=2&frameParts=1&clientOs=mac";
    let seen = proxy.t3.saw(line).unwrap();
    assert_eq!(seen["authorization"], upstream_bearer());
}

#[tokio::test]
async fn the_rpc_socket_needs_protocol_2_and_a_fresh_rpc_ticket() {
    let proxy = Proxy::running().await;
    let ticket = proxy.ticket("rpc").await;
    for protocol in ["", "&orchestrationProtocol=1"] {
        let refusal = proxy
            .refusal(&format!("/ws?wsTicket={ticket}{protocol}"))
            .await;
        assert_eq!(refusal.status(), 426);
        let body = String::from_utf8(refusal.into_body().unwrap()).unwrap();
        assert!(body.contains("orchestration_protocol_incompatible"));
    }
    let with = |ticket: &str| format!("/ws?orchestrationProtocol=2&wsTicket={ticket}");
    assert!(proxy.open(&with(&ticket)).await.is_ok());
    assert_eq!(proxy.refusal(&with(&ticket)).await.status(), 401, "used");
    let media = proxy.ticket("media").await;
    assert_eq!(proxy.refusal(&with(&media)).await.status(), 401, "media");
    let old = proxy.ticket("rpc").await;
    proxy.clock.advance(Duration::from_secs(5 * 60));
    assert_eq!(proxy.refusal(&with(&old)).await.status(), 401, "expired");
}

#[tokio::test]
async fn a_lost_connection_fails_calls_and_has_t3_code_reconnect() {
    let proxy = Proxy::running().await;
    let mut client = proxy.rpc().await;
    client.request(1, "subscribeServerConfig").await;
    client.next().await;
    client.request(2, "test.hang").await;
    client.request(3, "test.close").await;
    let mut failed = [client.next().await, client.next().await].map(|exit| {
        assert_eq!(exit["exit"]["_tag"], "Failure");
        exit["requestId"].as_u64().unwrap()
    });
    failed.sort();
    assert_eq!(failed, [2, 3], "the subscription is not ended");
    assert_eq!(client.close_code().await, 1012);
}

#[tokio::test]
async fn a_paused_machine_wakes_only_for_a_person() {
    let proxy = Proxy::paused().await;
    let mut client = proxy.rpc().await;
    client.request(1, "subscribeServerConfig").await;
    client.request(2, "orchestration.subscribeShell").await;
    client.request(3, "server.probe").await;
    assert_eq!(client.next().await["exit"]["value"], json!({}));
    client.request(4, "server.reportClientActivity").await;
    assert_eq!(client.next().await["exit"]["_tag"], "Success");
    client.request(5, "vcs.refreshStatus").await;
    assert_eq!(client.next().await["exit"]["_tag"], "Failure");
    client
        .send(json!({"_tag": "Interrupt", "requestId": 2}))
        .await;
    let interrupted = client.next().await;
    assert_eq!(interrupted["exit"]["cause"][0]["_tag"], "Interrupt");
    client.assert_silent().await;
    assert_eq!((proxy.wakes(), proxy.t3.count()), (0, 0));

    client.request(6, "orchestration.dispatchCommand").await;
    client.request(7, "projects.writeFile").await;
    for id in [1, 6, 7] {
        assert_eq!(client.next().await["requestId"], id);
    }
    assert_eq!(proxy.wakes(), 1);
    let sent = proxy.t3.rpc("Request");
    let ids: Vec<_> = sent.iter().map(|r| r["id"].as_u64().unwrap()).collect();
    assert_eq!(ids, [1, 6, 7], "each once and in order");
}

#[tokio::test]
async fn a_waiting_socket_goes_live_when_the_machine_is_woken_elsewhere() {
    let proxy = Proxy::start(PowerState::Paused, |_| {}).await;
    let mut client = proxy.rpc().await;
    client.request(1, "subscribeServerConfig").await;
    client.assert_silent().await;
    assert_eq!(
        proxy.tunnels(),
        0,
        "known to be Paused, so nothing is asked"
    );
    proxy.set_power(PowerState::Running);
    assert_eq!(client.next().await["requestId"], 1);
    assert_eq!(proxy.wakes(), 0);
}

#[tokio::test]
async fn a_failed_wake_fails_the_action_and_keeps_the_rest_waiting() {
    let proxy = Proxy::start(PowerState::Paused, |vm| vm.wake_fails = true).await;
    let mut client = proxy.rpc().await;
    client.request(1, "subscribeServerConfig").await;
    client.request(2, "orchestration.dispatchCommand").await;
    let failed = client.next().await;
    assert_eq!(failed["requestId"], 2);
    assert_eq!(
        failed["exit"]["cause"][0]["defect"],
        "The machine could not wake: no quota left for abx_[redacted]"
    );
    client.assert_silent().await;
}

#[tokio::test]
async fn passive_streams_never_wake_a_paused_machine() {
    let proxy = Proxy::paused().await;
    let ticket = proxy.ticket("media").await;
    for path in ["/api/device-hub/d/stream", "/api/preview-stream/tab"] {
        let target = format!("{path}?wsTicket={ticket}");
        assert_eq!(proxy.status("GET", &target).await, 503);
        assert_eq!(proxy.status("POST", &target).await, 503);
        assert_eq!(proxy.refusal(&target).await.status(), 503);
    }
    let tunnel = "/api/preview/tunnel?port=5173";
    let refusal = proxy.refusal(&format!("{tunnel}&wsTicket={ticket}")).await;
    assert_eq!(refusal.status(), 403);
    assert_eq!(refusal.headers()["x-t3-tunnel-port-refused"], "1");
    assert_eq!(proxy.refusal(tunnel).await.status(), 401);
    let traces = proxy.status("POST", "/api/observability/v1/traces").await;
    assert_eq!(traces, 200);
    let shell = proxy.authorized("GET", "/api/orchestration/shell").send();
    assert_eq!(shell.await.unwrap().status(), 503, "reads neither");
    assert_eq!((proxy.wakes(), proxy.t3.count()), (0, 0));
}

#[tokio::test]
async fn dictation_and_changes_wake_a_paused_machine_once() {
    let proxy = Proxy::paused().await;
    let ticket = proxy.ticket("media").await;
    let voice = format!("/ws/voice?lang=en&wsTicket={ticket}");
    let change = proxy.authorized("POST", "/api/projects/mutate").send();
    let (voice, change) = tokio::join!(proxy.open(&voice), change);
    assert_eq!(change.unwrap().status(), 201);
    let mut voice = voice.expect("a dictation socket");
    for msg in [Message::text("hello"), Message::binary(vec![0, 1, 2])] {
        voice.send(msg.clone()).await.unwrap();
        assert_eq!(voice.next().await.unwrap().unwrap(), msg);
    }
    assert_eq!(proxy.wakes(), 1);
    let seen = proxy.t3.saw("GET /ws/voice?lang=en").unwrap();
    assert_eq!(seen["authorization"], upstream_bearer());
}

#[tokio::test]
async fn a_media_ticket_opens_streams_again_and_again_but_nothing_else() {
    let proxy = Proxy::running().await;
    let ticket = proxy.ticket("media").await;
    let stream = format!("/api/preview-stream/tab?x=1&wsTicket={ticket}");
    for _ in 0..2 {
        assert_eq!(proxy.status("GET", &stream).await, 201);
    }
    assert!(proxy.t3.saw("GET /api/preview-stream/tab?x=1").is_some());
    let asked = proxy.t3.count();
    let elsewhere = format!("/api/projects?wsTicket={ticket}");
    assert_eq!(proxy.status("GET", &elsewhere).await, 401);
    // To the T3 server the last two may be the RPC socket.
    for path in ["/api/device-hub/%2e%2e/projects", "/ws/", "/%77s"] {
        let refusal = proxy.refusal(&format!("{path}?wsTicket={ticket}")).await;
        assert_eq!(refusal.status(), 401, "{path}");
    }
    assert_eq!(proxy.t3.count(), asked);
}

#[tokio::test]
async fn the_proxy_makes_calls_of_its_own() {
    let proxy = Proxy::running().await;
    let server = proxy.machine.server(false).await.unwrap();
    let value = server.call("test.echo", json!({})).await.unwrap();
    assert_eq!(value, json!({"tag": "test.echo"}));
    let failure = server.call("test.fail", json!({})).await.unwrap_err();
    assert_eq!(failure.to_string(), "no");
    let calls = ["test.a", "test.fail", "test.b"].map(|tag| (tag.to_owned(), json!({})));
    let answers = server.call_many(calls.into()).await.unwrap();
    let echo = |tag| Ok(json!({"tag": tag}));
    assert_eq!(answers, [echo("test.a"), Err("no".into()), echo("test.b")]);
    // The second item comes only if the first is acked.
    let acked = |item: &Value| (item["type"] == "afterAck").then_some(());
    let timeout = Duration::from_secs(10);
    let (found, _) = server
        .subscribe_until("subscribeServerConfig", json!({}), timeout, acked)
        .await
        .unwrap();
    assert_eq!(found, Some(()));
}

#[tokio::test]
async fn the_manager_serves_a_machine_on_its_port_until_stopped() {
    let mut proxy = Proxy::running().await;
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let set_port = |state: &mut t3bruny_lib::store::State| {
        state.machines.get_mut(VM).unwrap().local_port = port;
        Ok(())
    };
    proxy.store.update(set_port).unwrap();

    let proxies = ProxyManager::new(proxy.context.clone());
    assert!(proxies.pairing_url(VM).is_err());
    proxies.start_all().await;
    let machine = proxies.start(VM).await.unwrap();
    assert!(Arc::ptr_eq(&machine, &proxies.machine(VM).unwrap()));
    let link = proxies.pairing_url(VM).unwrap();
    let start = format!("http://127.0.0.1:{port}/pair#token=");
    let code = link.strip_prefix(&start).unwrap();
    assert!(machine.auth.redeem_pairing_code(code));

    proxy.port = port;
    let mut client = proxy.rpc().await;
    proxies.stop(VM).await;
    assert_eq!(client.close_code().await, 1012);
    assert!(proxies.machine(VM).is_none());
    assert_eq!(proxy.vm.closed.load(Ordering::SeqCst), 1);
    assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
}
