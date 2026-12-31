//! One T3 Code RPC socket. While the machine is live, messages pass through to its T3 server and
//! the answers are recorded. While it is not, the socket stays open and the recordings answer; what
//! they cannot answer reaches for the machine if a person asked. Otherwise it waits for it, or soon
//! fails if it is a call the proxy does not know. Once the machine is live again the socket closes,
//! for T3 Code to connect anew and catch up. Adapted from t3boat (see NOTICE).

use super::assets;
use super::cache::request_key;
use super::classify;
use super::machine::{Action, ProxyMachine, Reach, Unreachable};
use super::phase::ProxyPhase;
use super::threads::{self, ThreadFlags};
use super::upstream::{self, FrameParts, Upstream, id_key, messages, rpc_target};
use crate::bruny::PowerState;
use crate::contracts::TunnelEndpoint;
use crate::process::redact;
use anyhow::Result;
use axum::extract::ws::{CloseFrame, Message as DownMsg, WebSocket};
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message as UpMsg;

/// "Service restart": T3 Code reconnects at once.
const CLOSE_RECONNECT: u16 = 1012;
const CONNECT_ATTEMPTS: u32 = 3;
const CONNECT_RETRY: Duration = Duration::from_secs(1);
/// How often a waiting socket looks at the power state Bruny last reported, which asks nothing of
/// Bruny itself.
const LOOK: Duration = Duration::from_secs(1);
/// How long it leaves a machine alone that is reported running but was found not to be.
const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// How long a call that wakes nothing waits for the machine to be woken by something else, and a
/// new socket for a machine that may run before a Capture answers.
const PATIENCE: Duration = Duration::from_secs(3);
/// What sending one message to the machine may take: nothing is read meanwhile.
const SEND_LIMIT: Duration = Duration::from_secs(180);
/// How long a socket about to close waits for the calls that woke the machine.
const FINISH: Duration = Duration::from_secs(600);
/// What a terminal of a sleeping machine shows. T3 Code takes what is typed only once it was shown
/// a running shell, and clears the text as it is shown the real one.
const TYPE_TO_WAKE: &str = "The machine is asleep. Type to wake it.\r\n";
/// Closes the socket of a client that saw recordings, now that there is more to see.
const BACK: &str = "the machine is back";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Reaching a machine that may run; requests wait to see.
    Connecting,
    /// The recordings answer, maybe while the machine is reached.
    Cached,
    Live,
}

enum Internal {
    Reached(Result<(TunnelEndpoint, Box<Upstream>), Unreachable>),
    /// A whole message from the T3 server.
    Up(String),
    /// The connection counted by `Session::connection` ended.
    UpstreamLost(u32, TunnelEndpoint),
    /// The call with this id was held for `PATIENCE`.
    Overdue(Value),
}

pub(super) async fn run(machine: Arc<ProxyMachine>, socket: WebSocket, client_query: String) {
    tracing::info!("T3 Code connected to {}", machine.vm_id);
    let (down, mut from_client) = socket.split();
    let (tx, mut internal) = mpsc::unbounded_channel();
    let mut phases = machine.gate.subscribe();
    let mut session = Session {
        m: machine.clone(),
        down,
        target: rpc_target(&client_query),
        phase: Phase::Connecting,
        up: None,
        connection: 0,
        forwarded: HashMap::new(),
        sent: 0,
        held: Vec::new(),
        parked: HashSet::new(),
        reaching: false,
        reach_next: None,
        behind: false,
        closes_at: None,
        looked_at: Instant::now(),
        tx,
    };
    session.connect(Reach::Look, machine.failed_wakes());
    let patience = tokio::time::sleep(PATIENCE);
    tokio::pin!(patience);
    let mut look = tokio::time::interval(LOOK);
    let stopped = machine.stopped();
    tokio::pin!(stopped);
    let reason = loop {
        let closes_at = session.closes_at;
        let step = tokio::select! {
            msg = from_client.next() => match msg {
                Some(Ok(DownMsg::Text(text))) => session.on_down(&text).await.map(|()| None),
                Some(Ok(DownMsg::Close(_)) | Err(_)) | None => break None,
                Some(Ok(_)) => Ok(None),
            },
            Some(event) = internal.recv() => session.on_internal(event).await,
            Ok(()) = phases.changed() => session.on_phase().await,
            _ = look.tick(), if session.phase == Phase::Cached && !session.reaching => {
                session.look();
                Ok(None)
            }
            // The attempt goes on.
            () = &mut patience, if session.phase == Phase::Connecting && machine.has_capture() => {
                session.go_cached(None).await.map(|()| None)
            }
            () = tokio::time::sleep_until(closes_at.unwrap_or_else(Instant::now)),
                if closes_at.is_some() => Ok(Some(BACK)),
            () = &mut stopped => Ok(Some("the proxy stopped")),
        };
        match step {
            Ok(None) => {}
            Ok(Some(reason)) => break Some(reason),
            Err(e) => {
                tracing::warn!("T3 Code socket of {}: {e:#}", machine.vm_id);
                break Some("proxy error");
            }
        }
    };
    tracing::info!("T3 Code socket of {} closes ({reason:?})", machine.vm_id);
    if let Some(reason) = reason {
        let close = CloseFrame {
            code: CLOSE_RECONNECT,
            reason: reason.into(),
        };
        let _ = session.down.send(DownMsg::Close(Some(close))).await;
    }
}

/// A request of the client.
struct Request {
    msg: Value,
    /// How many wakes had failed when it came: once more did, it starts none.
    failed_before: u64,
}

impl Deref for Request {
    type Target = Value;

    fn deref(&self) -> &Value {
        &self.msg
    }
}

/// A request sent upstream and not answered yet.
struct Forwarded {
    request: Request,
    /// Its place among all requests sent.
    place: u64,
    /// What its answer is recorded under.
    key: String,
    /// The epoch it was asked in.
    epoch: u64,
    /// Whether some of a stream came already.
    started: bool,
    /// Keeps the tunnel open until it is answered.
    _action: Option<Action>,
}

struct Session {
    m: Arc<ProxyMachine>,
    down: SplitSink<WebSocket, DownMsg>,
    /// Path and query of the socket upstream.
    target: String,
    phase: Phase,
    /// To the T3 server; dropping it closes the socket there.
    up: Option<mpsc::UnboundedSender<UpMsg>>,
    /// Counts the sockets upstream, to tell the loss of an earlier one.
    connection: u32,
    /// By request id.
    forwarded: HashMap<String, Forwarded>,
    /// How many requests were sent upstream.
    sent: u64,
    /// Requests waiting for the machine, in order.
    held: Vec<Request>,
    /// Ids of the subscriptions open here with nothing upstream.
    parked: HashSet<String>,
    /// Whether an attempt to reach the machine is under way.
    reaching: bool,
    /// How far to go next if that attempt does not reach it, and the `failed_before` of the request
    /// it is for.
    reach_next: Option<(Reach, u64)>,
    /// Whether recordings answered: the client has to catch up once the machine is live.
    behind: bool,
    /// Set once live again: when to close even if calls are still under way.
    closes_at: Option<Instant>,
    /// When the machine was last found asleep.
    looked_at: Instant,
    tx: mpsc::UnboundedSender<Internal>,
}

/// `Some(reason)` closes the client's socket so that T3 Code reconnects and resyncs.
type Step = Result<Option<&'static str>>;

fn chunk(id: &Value, values: Vec<Value>) -> Value {
    json!({"_tag": "Chunk", "requestId": id, "values": values})
}

fn exit(id: &Value, exit: Value) -> Value {
    json!({"_tag": "Exit", "requestId": id, "exit": exit})
}

fn exit_success(id: &Value, value: Value) -> Value {
    exit(id, json!({"_tag": "Success", "value": value}))
}

fn exit_die(id: &Value, message: &str) -> Value {
    let cause = json!([{"_tag": "Die", "defect": message}]);
    exit(id, json!({"_tag": "Failure", "cause": cause}))
}

fn exit_interrupt(id: &Value) -> Value {
    let cause = json!([{"_tag": "Interrupt", "fiberId": null}]);
    exit(id, json!({"_tag": "Failure", "cause": cause}))
}

fn tag(request: &Value) -> &str {
    request["tag"].as_str().unwrap_or_default()
}

fn is_subscription(request: &Value) -> bool {
    classify::is_subscription(tag(request))
}

fn needs_machine(request: &Value) -> bool {
    classify::needs_machine(tag(request), &request["payload"])
}

fn is_queued_command(request: &Value) -> bool {
    classify::is_queued_command(tag(request), &request["payload"])
}

fn is_user_action(request: &Value) -> bool {
    classify::is_user_action(tag(request), &request["payload"])
}

/// Whether nobody may have asked for it, although a person's request looks the same.
fn may_be_unasked(request: &Value) -> bool {
    let tag = tag(request);
    classify::is_unasked(tag, &request["payload"]) || classify::fills_a_panel(tag)
}

/// What T3 Code attaches to while the machine sleeps, for `TYPE_TO_WAKE`.
fn sleeping_terminal(attach: &Value, now: DateTime<Utc>) -> Value {
    let snapshot = json!({
        "threadId": attach["threadId"],
        "terminalId": attach["terminalId"],
        "cwd": attach["cwd"].as_str().unwrap_or("~"),
        "worktreePath": attach["worktreePath"],
        "status": "running",
        "pid": null,
        "history": TYPE_TO_WAKE,
        "exitCode": null,
        "exitSignal": null,
        "label": "Terminal",
        "updatedAt": now.to_rfc3339_opts(SecondsFormat::Millis, true),
    });
    json!({"type": "snapshot", "snapshot": snapshot})
}

/// T3 Code connects to the `directEndpoints` of a `ServerConfig` by itself, past the proxy. A
/// config comes as a call's result or as the `config` of a subscription's item.
fn strip_direct_endpoints(value: &mut Value) {
    if let Some(value) = value.as_object_mut() {
        value.remove("directEndpoints");
        if let Some(config) = value.get_mut("config").and_then(Value::as_object_mut) {
            config.remove("directEndpoints");
        }
    }
}

impl Session {
    async fn send(&mut self, msg: &Value) -> Result<()> {
        self.down.send(DownMsg::text(msg.to_string())).await?;
        Ok(())
    }

    fn send_up(&self, msg: &Value) {
        if let Some(up) = &self.up {
            let _ = up.send(UpMsg::text(msg.to_string()));
        }
    }

    async fn on_down(&mut self, text: &str) -> Result<()> {
        for msg in messages(text)? {
            let id = id_key(&msg["requestId"]);
            match msg["_tag"].as_str().unwrap_or_default() {
                // Whether this socket lives is for the proxy to say, whatever the machine does.
                "Ping" => self.send(&json!({"_tag": "Pong"})).await?,
                "Pong" => {}
                "Request" => {
                    let failed_before = self.m.failed_wakes();
                    self.on_request(Request { msg, failed_before }).await?;
                }
                "Interrupt" if self.parked.remove(&id) || self.unhold(&id) => {
                    self.send(&exit_interrupt(&msg["requestId"])).await?;
                }
                // `Ack` among them: the server sends a stream on only as its chunks are acked.
                _ => {
                    if self.forwarded.contains_key(&id) {
                        self.send_up(&msg);
                    }
                }
            }
        }
        Ok(())
    }

    /// Takes back a request that still waits.
    fn unhold(&mut self, id: &str) -> bool {
        let before = self.held.len();
        self.held.retain(|request| id_key(&request["id"]) != id);
        before != self.held.len()
    }

    async fn on_request(&mut self, request: Request) -> Result<()> {
        match self.phase {
            Phase::Live => {
                if let Some(request) = self.forward(request) {
                    // The proxy just left the machine alone.
                    self.park().await?;
                    self.on_cached(request).await?;
                }
            }
            Phase::Connecting if self.is_queueable(&request) => self.on_cached(request).await?,
            Phase::Connecting => self.held.push(request),
            Phase::Cached => self.on_cached(request).await?,
        }
        Ok(())
    }

    /// A request while the machine is not live: answered as recorded, or held for the machine,
    /// which is reached for what a person asked.
    async fn on_cached(&mut self, request: Request) -> Result<()> {
        if self.is_queueable(&request) {
            return self.queue(request, Reach::Wake).await;
        }
        if let Some(answer) = self.recorded(&request) {
            return match answer {
                Some(answer) => self.send(&answer).await,
                None => Ok(()),
            };
        }
        // With no Capture there is nothing on screen to click: T3 Code asks by itself.
        let has_capture = self.m.has_capture();
        let (tag, payload) = (tag(&request), &request["payload"]);
        let asleep = self.m.is_asleep();
        let spares = asleep && classify::is_unasked(tag, payload);
        if spares || !classify::may_wait(tag, payload) {
            self.expect_answer(request["id"].clone());
        }
        let reaches = is_user_action(&request) || has_capture && needs_machine(&request);
        // Bruny's report may trail a pause.
        let unsure = !asleep && may_be_unasked(&request);
        let failed_before = request.failed_before;
        self.held.push(request);
        if reaches && !spares {
            let how = if unsure { Reach::Open } else { Reach::Wake };
            self.reach(how, failed_before);
        }
        Ok(())
    }

    fn expect_answer(&self, id: Value) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(PATIENCE).await;
            let _ = tx.send(Internal::Overdue(id));
        });
    }

    /// Whether to accept it now and deliver it later. Not past an earlier command that waits, which
    /// it may build on.
    fn is_queueable(&self, request: &Value) -> bool {
        is_queued_command(request)
            && !self
                .held
                .iter()
                .any(|held| tag(held).starts_with("orchestration.") && is_user_action(held))
    }

    /// Accepts the command, or hands it to the machine if that is live. Wakes it only with
    /// `Reach::Wake`.
    async fn queue(&mut self, request: Request, how: Reach) -> Result<()> {
        let (id, command) = (&request["id"], &request["payload"]);
        let answer = match self.m.queue.push(command, &self.m.gate) {
            Ok(true) => {
                self.behind = true;
                if how == Reach::Wake && classify::wakes_when_queued(command) {
                    self.m.gate.ask_wake();
                    self.reach(how, request.failed_before);
                }
                let capture = |r: &mut super::cache::Recorded| Some(r.capture.as_ref()?.sequence());
                let sequence = self.m.recordings.with(capture).unwrap_or_default();
                exit_success(id, json!({"sequence": sequence}))
            }
            Ok(false) => {
                let failed_before = request.failed_before;
                self.held.push(request);
                self.reach(how, failed_before);
                return Ok(());
            }
            Err(e) => {
                tracing::error!("could not keep a message for {}: {e:#}", self.m.vm_id);
                exit_die(id, "The message could not be saved")
            }
        };
        self.send(&answer).await
    }

    /// What can be said without the machine: `Some(None)` leaves a stream open with nothing on it.
    /// `None`: only the machine can answer.
    fn recorded(&mut self, request: &Value) -> Option<Option<Value>> {
        let (id, tag, payload) = (&request["id"], tag(request), &request["payload"]);
        if tag == "server.probe" {
            return Some(Some(exit_success(id, json!({}))));
        }
        if classify::is_void_signal(tag) {
            return Some(Some(exit_success(id, Value::Null)));
        }
        if classify::SILENT_STREAMS.contains(&tag) {
            self.open_parked(id);
            return Some(None);
        }
        if classify::informs_edits(tag, payload) && self.m.may_be_stale() {
            return None;
        }
        let asleep = self.m.is_asleep();
        match tag {
            "terminal.resize" if asleep => return Some(Some(exit_success(id, Value::Null))),
            "terminal.write" if asleep && classify::is_focus_report(payload) => {
                return Some(Some(exit_success(id, Value::Null)));
            }
            "terminal.attach" if asleep => {
                let shown = sleeping_terminal(payload, self.m.clock().now());
                self.open_parked(id);
                return Some(Some(chunk(id, vec![shown])));
            }
            _ => {}
        }
        let key = request_key(tag, payload);
        let now = self.m.clock().now();
        let recordings = &self.m.recordings;
        if classify::is_background_probe(tag, payload) {
            let answer = recordings.with(|r| r.cache.unary(&key, true, now));
            // The URL of an image that is not stored would only fail to load.
            let answer = answer.filter(|answer| {
                tag != "assets.createUrl"
                    || assets::answer_path(recordings.dir(), answer).is_some_and(|f| f.exists())
            });
            return Some(Some(match answer {
                Some(answer) => exit_success(id, answer),
                None => exit_die(id, self.why_unanswered()),
            }));
        }
        let items = match tag {
            "orchestration.subscribeShell" => {
                let synchronized = json!({"kind": "synchronized"});
                let capture = recordings.capture()?;
                let cursor = payload["afterSequence"].as_u64();
                if capture.is_caught_up(cursor, payload["eventLogId"].as_str()) {
                    vec![synchronized]
                } else {
                    let snapshot = json!({"kind": "snapshot", "snapshot": capture.shell});
                    vec![snapshot, synchronized]
                }
            }
            "orchestration.subscribeThread" => self.recorded_thread(payload)?,
            _ if classify::recorded_stream(tag).is_some() => {
                recordings.with(|r| r.cache.stream(&key, now))?
            }
            _ if classify::recorded_unary(tag, payload) => {
                let any_epoch =
                    classify::serves_last_seen(tag, payload) || asleep && may_be_unasked(request);
                let answer = recordings.with(|r| r.cache.unary(&key, any_epoch, now))?;
                self.behind = true;
                return Some(Some(exit_success(id, answer)));
            }
            _ => return None,
        };
        self.open_parked(id);
        Some((!items.is_empty()).then(|| chunk(id, items)))
    }

    /// Why a call fails that only the machine can answer and that is not worth reaching it for.
    fn why_unanswered(&self) -> &'static str {
        if self.m.is_asleep() {
            "The machine is asleep"
        } else {
            "The machine is not connected"
        }
    }

    /// The chat as captured. `None`: it is not stored in a form this client reads.
    fn recorded_thread(&self, payload: &Value) -> Option<Vec<Value>> {
        let thread = payload["threadId"].as_str()?;
        let capture = self.m.recordings.capture()?;
        let cursor = payload["afterSequence"].as_u64();
        let mut items = Vec::new();
        if !capture.has_thread(thread, cursor, payload["eventLogId"].as_str()) {
            let flags = ThreadFlags::from_payload(payload)?;
            let sequence = *capture.manifest.per_thread_sequences.get(thread)?;
            let stored = threads::read(self.m.recordings.dir(), thread, sequence, flags)?;
            let mut snapshot: Value = serde_json::from_slice(&stored).ok()?;
            snapshot
                .as_object_mut()?
                .insert("kind".into(), "snapshot".into());
            items.push(snapshot);
        }
        if payload["requestCompletionMarker"] == true {
            items.push(json!({"kind": "synchronized"}));
        }
        Some(items)
    }

    fn open_parked(&mut self, id: &Value) {
        self.parked.insert(id_key(id));
        self.behind = true;
    }

    /// Sends it to the machine, or gives it back if the machine is not live any more.
    fn forward(&mut self, request: Request) -> Option<Request> {
        let (tag, payload) = (tag(&request), &request["payload"]);
        let mut action = None;
        if classify::keeps_tunnel_open(tag, payload) {
            action = self.m.begin_action();
            if action.is_none() {
                return Some(request);
            }
            // Opening a terminal counts; it staying open does not.
            action = action.filter(|_| !is_subscription(&request));
        }
        let encoding =
            ThreadFlags::from_payload(payload).filter(|_| tag == "orchestration.subscribeThread");
        let epoch = self.m.recordings.with(|recorded| {
            if let Some(encoding) = encoding {
                recorded.cache.thread_encoding = encoding;
            }
            recorded.cache.epoch
        });
        self.send_up(&request);
        let forwarded = Forwarded {
            key: request_key(tag, payload),
            epoch,
            started: false,
            _action: action,
            place: self.sent,
            request,
        };
        self.sent += 1;
        let id = id_key(&forwarded.request["id"]);
        self.forwarded.insert(id, forwarded);
        None
    }

    /// Reaches the T3 server off this socket's loop.
    fn connect(&mut self, how: Reach, failed_before: u64) {
        self.reaching = true;
        let (m, target, tx) = (self.m.clone(), self.target.clone(), self.tx.clone());
        tokio::spawn(async move {
            let _ = tx.send(Internal::Reached(
                reach(&m, &target, how, failed_before).await,
            ));
        });
    }

    /// Reaches the machine for a request, once an attempt under way that may not go as far has
    /// ended.
    fn reach(&mut self, how: Reach, failed_before: u64) {
        if self.reaching {
            self.reach_next = self.reach_next.max(Some((how, failed_before)));
        } else {
            self.connect(how, failed_before);
        }
    }

    /// Connects once the machine runs again, whoever woke it.
    fn look(&mut self) {
        let gate = &self.m.gate;
        let may_run = !gate.is_resting() && self.m.power_state() == Some(PowerState::Running);
        if gate.is_live() || may_run && self.looked_at.elapsed() >= LOOK_AGAIN {
            self.connect(Reach::Look, self.m.failed_wakes());
        }
    }

    /// The proxy went live or stopped being it, or the machine was woken elsewhere. An attempt to
    /// reach it sees that for itself.
    async fn on_phase(&mut self) -> Step {
        let gate = &self.m.gate;
        if self.reaching {
            return Ok(None);
        }
        if self.phase == Phase::Live {
            if !gate.is_live() {
                self.park().await?;
            }
        } else if gate.is_live()
            || gate.phase() == ProxyPhase::CachedWhileRunning && !gate.is_resting()
        {
            self.connect(Reach::Look, self.m.failed_wakes());
        }
        Ok(None)
    }

    /// Goes on without the machine: what the client is subscribed to stays open.
    async fn park(&mut self) -> Result<()> {
        self.up = None;
        self.phase = Phase::Cached;
        self.looked_at = Instant::now();
        self.closes_at = None;
        self.behind = true;
        let mut forwarded: Vec<_> = std::mem::take(&mut self.forwarded).into_iter().collect();
        forwarded.sort_by_key(|(_, forwarded)| forwarded.place);
        let mut command_failed = false;
        for (id, call) in forwarded {
            let (request, started) = (call.request, call.started);
            if is_subscription(&request) && started {
                self.parked.insert(id);
            } else if is_queued_command(&request) && !command_failed {
                // Sent again, it is still carried out once: T3 knows it by its `commandId`.
                self.queue(request, Reach::Open).await?;
            } else if is_user_action(&request) {
                // It may have been carried out. What follows may build on it.
                command_failed |= tag(&request).starts_with("orchestration.");
                self.fail_lost(&request).await?;
            } else {
                self.on_cached(request).await?;
            }
        }
        Ok(())
    }

    async fn on_internal(&mut self, event: Internal) -> Step {
        match event {
            Internal::Reached(reached) => {
                self.reaching = false;
                let next = self.reach_next.take();
                match reached {
                    Ok(_) if !self.m.gate.is_live() => self.go_cached(next).await?,
                    Ok((endpoint, socket)) => return self.go_live(endpoint, *socket).await,
                    Err(Unreachable::Asleep) => {
                        self.go_cached(next).await?;
                        self.answer_asleep().await?;
                    }
                    Err(e) => {
                        tracing::warn!("{}: {e}", self.m.vm_id);
                        self.fail_held_calls(&e.to_string()).await?;
                        if matches!(e, Unreachable::Failed(_)) && !self.m.has_capture() {
                            return Ok(Some("machine unreachable"));
                        }
                        self.go_cached(None).await?;
                    }
                }
            }
            Internal::Up(text) => return self.on_up(&text).await,
            Internal::UpstreamLost(connection, endpoint) if connection == self.connection => {
                let mut forwarded = self.forwarded.values();
                let has_message = forwarded.any(|call| is_queued_command(&call.request));
                if self.phase == Phase::Live && has_message {
                    self.m.lost_through(endpoint);
                    self.park().await?;
                } else if self.phase == Phase::Live && !self.m.gate.is_live() {
                    self.park().await?;
                } else if self.phase == Phase::Live {
                    self.fail_calls().await?;
                    return Ok(Some("machine connection lost"));
                }
            }
            Internal::UpstreamLost(..) => {}
            // The attempt under way may still get its answer, whoever started it.
            Internal::Overdue(id) if self.reaching || self.m.is_within_reach() => {
                self.expect_answer(id);
            }
            Internal::Overdue(id) => {
                if self.unhold(&id_key(&id)) {
                    self.behind = true;
                    self.send(&exit_die(&id, self.why_unanswered())).await?;
                }
            }
        }
        Ok(None)
    }

    /// The machine was not reached: what waited to see is answered as recorded.
    async fn go_cached(&mut self, next: Option<(Reach, u64)>) -> Result<()> {
        let waited = self.phase == Phase::Connecting;
        self.phase = Phase::Cached;
        self.looked_at = Instant::now();
        if waited {
            for request in std::mem::take(&mut self.held) {
                self.on_cached(request).await?;
            }
        }
        if let Some((how, failed_before)) = next {
            self.reach(how, failed_before);
        }
        Ok(())
    }

    /// The machine was found asleep, against what Bruny reported: what may be unasked no longer
    /// waits for it.
    async fn answer_asleep(&mut self) -> Result<()> {
        if self.m.is_asleep() {
            let (unasked, held) = std::mem::take(&mut self.held)
                .into_iter()
                .partition(|request| may_be_unasked(request));
            self.held = held;
            for request in unasked {
                self.on_cached(request).await?;
            }
        }
        Ok(())
    }

    async fn go_live(&mut self, endpoint: TunnelEndpoint, socket: Upstream) -> Step {
        let mut held = std::mem::take(&mut self.held);
        if self.behind {
            // T3 Code opens its streams again when it reconnects, so only calls are worth sending.
            held.retain(|request| !is_subscription(request));
            if held.is_empty() {
                return Ok(Some(BACK));
            }
            self.closes_at = Some(Instant::now() + FINISH);
        }
        self.attach(endpoint, socket);
        self.phase = Phase::Live;
        let mut held = held.into_iter();
        while let Some(request) = held.next() {
            if let Some(request) = self.forward(request) {
                self.park().await?;
                self.on_cached(request).await?;
                for request in held {
                    self.on_cached(request).await?;
                }
                break;
            }
        }
        Ok(None)
    }

    /// What a person waits for fails out loud; the rest goes on waiting. Subscriptions too: T3
    /// Code would open a failed one again, and with it wake the machine again.
    async fn fail_held_calls(&mut self, why: &str) -> Result<()> {
        let fails = |request: &Request| {
            is_user_action(request) || needs_machine(request) && !is_subscription(request)
        };
        let (calls, held): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.held).into_iter().partition(fails);
        self.held = held;
        for request in calls {
            self.send(&exit_die(&request["id"], why)).await?;
        }
        Ok(())
    }

    /// Fails the calls still in flight. Subscriptions are left for T3 Code to open again.
    async fn fail_calls(&mut self) -> Result<()> {
        for (_, call) in std::mem::take(&mut self.forwarded) {
            if !is_subscription(&call.request) {
                self.fail_lost(&call.request).await?;
            }
        }
        Ok(())
    }

    async fn fail_lost(&mut self, request: &Value) -> Result<()> {
        let lost = "The connection to the machine was lost";
        self.send(&exit_die(&request["id"], lost)).await
    }

    fn attach(&mut self, endpoint: TunnelEndpoint, socket: Upstream) {
        let (up, from_client) = mpsc::unbounded_channel();
        self.up = Some(up);
        self.connection += 1;
        let connection = self.connection;
        let (m, tx) = (self.m.clone(), self.tx.clone());
        tokio::spawn(async move {
            if pump(socket, from_client, &tx, SEND_LIMIT).await == Lost::Silent {
                m.drop_silent_tunnel(endpoint).await;
            }
            let _ = tx.send(Internal::UpstreamLost(connection, endpoint));
        });
    }

    async fn on_up(&mut self, text: &str) -> Step {
        for mut msg in messages(text)? {
            let id = id_key(&msg["requestId"]);
            match msg["_tag"].as_str().unwrap_or_default() {
                "Chunk" => {
                    let Some(forwarded) = self.forwarded.get_mut(&id) else {
                        continue;
                    };
                    let first = !std::mem::replace(&mut forwarded.started, true);
                    if let Some(items) = msg.get_mut("values").and_then(Value::as_array_mut) {
                        items.iter_mut().for_each(strip_direct_endpoints);
                        self.m.record_chunk(&forwarded.request, items, first);
                    }
                }
                "Exit" => {
                    // Answered already, as recorded.
                    let Some(forwarded) = self.forwarded.remove(&id) else {
                        continue;
                    };
                    let succeeded = msg["exit"]["_tag"] == "Success";
                    if let Some(value) = msg["exit"].get_mut("value") {
                        strip_direct_endpoints(value);
                        if succeeded {
                            let (key, epoch) = (&forwarded.key, forwarded.epoch);
                            self.m.record_answer(&forwarded.request, key, epoch, value);
                        }
                    }
                }
                _ => {}
            }
            self.send(&msg).await?;
        }
        let calls_wait = || {
            let mut forwarded = self.forwarded.values();
            forwarded.any(|call| !is_subscription(&call.request))
        };
        Ok((self.closes_at.is_some() && !calls_wait()).then_some(BACK))
    }
}

impl ProxyMachine {
    /// Records what a live stream sent.
    fn record_chunk(&self, request: &Value, items: &[Value], first: bool) {
        let (tag, payload) = (tag(request), &request["payload"]);
        match tag {
            "orchestration.subscribeShell" => self.turns.lock().unwrap().observe(items),
            "orchestration.subscribeThread" => {
                if let Some(thread) = payload["threadId"].as_str() {
                    self.recordings.with(|r| r.cache.see_thread(thread, items));
                }
            }
            _ if classify::recorded_stream(tag).is_some() => {
                let (key, now) = (request_key(tag, payload), self.clock().now());
                self.recordings
                    .with(|r| r.cache.record_stream(&key, items, first, now));
            }
            _ => {}
        }
    }

    /// Records what a call returned.
    fn record_answer(&self, request: &Value, key: &str, epoch: u64, value: &Value) {
        let tag = tag(request);
        if !classify::recorded_unary(tag, &request["payload"]) {
            return;
        }
        let now = self.clock().now();
        self.recordings.with(|recorded| {
            let cache = &mut recorded.cache;
            if tag == "server.refreshProviders" {
                cache.fold_providers(&value["providers"]);
            }
            if tag == "assets.createUrl"
                && let Some(earlier) = cache.answer(key)
            {
                assets::carry(self.recordings.dir(), earlier, value);
            }
            cache.record_unary(key, epoch, value, now);
        });
    }
}

async fn reach(
    m: &ProxyMachine,
    target: &str,
    how: Reach,
    failed_before: u64,
) -> Result<(TunnelEndpoint, Box<Upstream>), Unreachable> {
    let mut attempt = 1;
    loop {
        let failed = match m.reach(how, failed_before).await {
            Ok(server) => match server.connect(target).await {
                Ok(socket) => return Ok((server.endpoint, Box::new(socket))),
                Err(e) => {
                    if e.is::<tokio::time::error::Elapsed>() {
                        m.drop_silent_tunnel(server.endpoint).await;
                    }
                    Unreachable::Failed(redact(&format!("{e:#}")))
                }
            },
            Err(e @ Unreachable::Failed(_)) => e,
            Err(e) => return Err(e),
        };
        if attempt == CONNECT_ATTEMPTS {
            return Err(failed);
        }
        attempt += 1;
        tokio::time::sleep(CONNECT_RETRY).await;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Lost {
    Closed,
    /// Open, but nothing comes through any more, not even pongs.
    Silent,
}

/// Carries messages between the session and the T3 server until either lets go.
async fn pump(
    socket: Upstream,
    mut from_client: mpsc::UnboundedReceiver<UpMsg>,
    tx: &mpsc::UnboundedSender<Internal>,
    send_limit: Duration,
) -> Lost {
    let (mut sink, mut stream) = socket.split();
    let mut parts = FrameParts::default();
    let mut ping = tokio::time::interval(upstream::PING);
    let mut deadline = Instant::now() + upstream::SILENCE;
    loop {
        let out = tokio::select! {
            msg = from_client.recv() => match msg {
                Some(msg) => msg,
                None => return Lost::Closed,
            },
            _ = ping.tick() => UpMsg::Ping(Default::default()),
            () = tokio::time::sleep_until(deadline) => return Lost::Silent,
            frame = stream.next() => {
                deadline = Instant::now() + upstream::SILENCE;
                match frame {
                    Some(Ok(UpMsg::Text(text))) => match parts.join(&text) {
                        Ok(Some(message)) => {
                            let _ = tx.send(Internal::Up(message));
                        }
                        Ok(None) => {}
                        Err(e) => {
                            tracing::warn!("{e:#}");
                            return Lost::Closed;
                        }
                    },
                    Some(Ok(UpMsg::Close(_)) | Err(_)) | None => return Lost::Closed,
                    Some(Ok(_)) => {}
                }
                continue;
            }
        };
        let began = Instant::now();
        match tokio::time::timeout(send_limit, sink.send(out)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Lost::Closed,
            Err(_) => return Lost::Silent,
        }
        // The T3 server was not heard while it sent. Pings are quick, so they put nothing off.
        if began.elapsed() > upstream::PING {
            deadline = Instant::now() + upstream::SILENCE;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::MaybeTlsStream;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[tokio::test]
    async fn a_message_that_cannot_be_sent_ends_a_dead_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let machine = tokio::net::TcpStream::connect(listener.local_addr().unwrap()).await;
        // Open, but it reads nothing.
        let _deaf = listener.accept().await.unwrap();
        let machine = MaybeTlsStream::Plain(machine.unwrap());
        let socket = Upstream::from_raw_socket(machine, Role::Client, None).await;
        let (up, from_client) = mpsc::unbounded_channel();
        let (tx, _internal) = mpsc::unbounded_channel();
        up.send(UpMsg::binary(vec![0; 32 * 1024 * 1024])).unwrap();
        let limit = Duration::from_millis(200);
        let pump = pump(socket, from_client, &tx, limit);
        let lost = tokio::time::timeout(Duration::from_secs(10), pump).await;
        assert_eq!(lost.expect("an end to the wait"), Lost::Silent);
    }
}
