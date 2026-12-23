//! One T3 Code RPC socket. While the machine runs, messages pass through to its T3 server. While
//! it is Paused the socket stays open: requests wait for the machine, and only what a person asks
//! for wakes it. Adapted from t3boat (see NOTICE).

use super::classify;
use super::machine::{ProxyMachine, Unreachable};
use super::upstream::{self, FrameParts, Upstream, id_key, messages, rpc_target};
use crate::bruny::PowerState;
use crate::contracts::TunnelEndpoint;
use crate::process::redact;
use anyhow::Result;
use axum::extract::ws::{CloseFrame, Message as DownMsg, WebSocket};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Reaching a machine that may run.
    Connecting,
    /// Paused; requests wait.
    Asleep,
    Waking,
    Live,
}

enum Internal {
    Reached(Result<(TunnelEndpoint, Box<Upstream>), Unreachable>),
    /// A whole message from the T3 server.
    Up(String),
    UpstreamLost,
}

pub(super) async fn run(machine: Arc<ProxyMachine>, socket: WebSocket, client_query: String) {
    tracing::info!("T3 Code connected to {}", machine.vm_id);
    let (down, mut from_client) = socket.split();
    let (tx, mut internal) = mpsc::unbounded_channel();
    let mut session = Session {
        m: machine.clone(),
        down,
        target: rpc_target(&client_query),
        phase: Phase::Connecting,
        up: None,
        forwarded: HashMap::new(),
        held: Vec::new(),
        was_running: false,
        looked_at: Instant::now(),
        tx,
    };
    session.connect(false);
    let mut look = tokio::time::interval(LOOK);
    let stopped = machine.stopped();
    tokio::pin!(stopped);
    let reason = loop {
        let step = tokio::select! {
            msg = from_client.next() => match msg {
                Some(Ok(DownMsg::Text(text))) => session.on_down(&text).await.map(|()| None),
                Some(Ok(DownMsg::Close(_)) | Err(_)) | None => break None,
                Some(Ok(_)) => Ok(None),
            },
            Some(event) = internal.recv() => session.on_internal(event).await,
            _ = look.tick(), if session.phase == Phase::Asleep => {
                session.look();
                Ok(None)
            }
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

/// A request sent upstream and not answered yet.
struct Forwarded {
    id: Value,
    tag: String,
}

struct Session {
    m: Arc<ProxyMachine>,
    down: SplitSink<WebSocket, DownMsg>,
    /// Path and query of the socket upstream.
    target: String,
    phase: Phase,
    /// To the T3 server; dropping it closes the socket there.
    up: Option<mpsc::UnboundedSender<UpMsg>>,
    /// By request id.
    forwarded: HashMap<String, Forwarded>,
    /// Requests waiting for the machine, in order.
    held: Vec<Value>,
    /// While asleep: whether Bruny reported the machine running at the last look.
    was_running: bool,
    /// When the machine was last found asleep.
    looked_at: Instant,
    tx: mpsc::UnboundedSender<Internal>,
}

/// `Some(reason)` closes the client's socket so that T3 Code reconnects and resyncs.
type Step = Result<Option<&'static str>>;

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

fn is_user_action(request: &Value) -> bool {
    classify::is_user_action(tag(request), &request["payload"])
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
            match msg["_tag"].as_str().unwrap_or_default() {
                // Whether this socket lives is for the proxy to say, whatever the machine does.
                "Ping" => self.send(&json!({"_tag": "Pong"})).await?,
                "Pong" => {}
                "Request" => match self.phase {
                    Phase::Live => self.forward(msg),
                    Phase::Connecting => self.held.push(msg),
                    Phase::Asleep | Phase::Waking => self.on_asleep(msg).await?,
                },
                "Interrupt" if self.unhold(&msg["requestId"]) => {
                    self.send(&exit_interrupt(&msg["requestId"])).await?;
                }
                // `Ack` among them: the server sends a stream on only as its chunks are acked.
                _ => self.send_up(&msg),
            }
        }
        Ok(())
    }

    /// Takes back a request that still waits.
    fn unhold(&mut self, id: &Value) -> bool {
        let before = self.held.len();
        self.held
            .retain(|request| id_key(&request["id"]) != id_key(id));
        before != self.held.len()
    }

    /// A request to a machine that does not run. What T3 Code sends on its own is answered where
    /// that is truthful, and otherwise waits for the machine; a person's request wakes it.
    async fn on_asleep(&mut self, request: Value) -> Result<()> {
        let (id, tag) = (&request["id"], tag(&request));
        let answer = if tag == "server.probe" {
            exit_success(id, json!({}))
        } else if classify::is_void_signal(tag) {
            exit_success(id, Value::Null)
        } else if classify::is_background_probe(tag, &request["payload"]) {
            exit_die(id, "The machine is asleep")
        } else {
            let wake = is_user_action(&request) && self.phase != Phase::Waking;
            self.held.push(request);
            if wake {
                self.connect(true);
            }
            return Ok(());
        };
        self.send(&answer).await
    }

    fn forward(&mut self, request: Value) {
        let forwarded = Forwarded {
            id: request["id"].clone(),
            tag: tag(&request).to_owned(),
        };
        self.forwarded.insert(id_key(&request["id"]), forwarded);
        self.send_up(&request);
    }

    /// Reaches the T3 server off this socket's loop, waking the machine first if `wake`.
    fn connect(&mut self, wake: bool) {
        self.phase = if wake {
            Phase::Waking
        } else {
            Phase::Connecting
        };
        let (m, target, tx) = (self.m.clone(), self.target.clone(), self.tx.clone());
        tokio::spawn(async move {
            let _ = tx.send(Internal::Reached(reach(&m, &target, wake).await));
        });
    }

    /// Connects once the machine runs again, whoever woke it.
    fn look(&mut self) {
        let running = self.m.power_state() == Some(PowerState::Running);
        let woke = running && !self.was_running;
        self.was_running = running;
        if woke || running && self.looked_at.elapsed() >= LOOK_AGAIN {
            self.connect(false);
        }
    }

    async fn on_internal(&mut self, event: Internal) -> Step {
        match event {
            Internal::Reached(Ok((endpoint, socket))) => {
                self.attach(endpoint, *socket);
                self.phase = Phase::Live;
                for request in std::mem::take(&mut self.held) {
                    self.forward(request);
                }
            }
            Internal::Reached(Err(Unreachable::Asleep)) => {
                self.fall_asleep();
                for request in std::mem::take(&mut self.held) {
                    self.on_asleep(request).await?;
                }
            }
            Internal::Reached(Err(e @ Unreachable::WakeFailed(_))) => {
                tracing::warn!("{}: {e}", self.m.vm_id);
                self.fail_held_actions(&e.to_string()).await?;
                self.fall_asleep();
            }
            Internal::Reached(Err(e @ Unreachable::Failed(_))) => {
                tracing::warn!("{}: {e}", self.m.vm_id);
                self.fail_held_actions(&e.to_string()).await?;
                return Ok(Some("machine unreachable"));
            }
            Internal::Up(text) => self.on_up(&text).await?,
            Internal::UpstreamLost => {
                self.fail_calls().await?;
                return Ok(Some("machine connection lost"));
            }
        }
        Ok(None)
    }

    fn fall_asleep(&mut self) {
        self.phase = Phase::Asleep;
        self.was_running = self.m.power_state() == Some(PowerState::Running);
        self.looked_at = Instant::now();
    }

    /// What a person asked for fails out loud; the rest goes on waiting.
    async fn fail_held_actions(&mut self, why: &str) -> Result<()> {
        let (actions, held) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(is_user_action);
        self.held = held;
        let actions: Vec<Value> = actions;
        for request in actions {
            self.send(&exit_die(&request["id"], why)).await?;
        }
        Ok(())
    }

    /// Fails the calls still in flight. Subscriptions are left for T3 Code to open again.
    async fn fail_calls(&mut self) -> Result<()> {
        for (_, call) in std::mem::take(&mut self.forwarded) {
            if !classify::is_subscription(&call.tag) {
                let lost = exit_die(&call.id, "The connection to the machine was lost");
                self.send(&lost).await?;
            }
        }
        Ok(())
    }

    fn attach(&mut self, endpoint: TunnelEndpoint, socket: Upstream) {
        let (up, from_client) = mpsc::unbounded_channel();
        self.up = Some(up);
        let (m, tx) = (self.m.clone(), self.tx.clone());
        tokio::spawn(async move {
            if pump(socket, from_client, &tx).await == Lost::Silent {
                m.drop_silent_tunnel(endpoint).await;
            }
            let _ = tx.send(Internal::UpstreamLost);
        });
    }

    async fn on_up(&mut self, text: &str) -> Result<()> {
        for mut msg in messages(text)? {
            match msg["_tag"].as_str().unwrap_or_default() {
                "Chunk" => {
                    let items = msg.get_mut("values").and_then(Value::as_array_mut);
                    items.into_iter().flatten().for_each(strip_direct_endpoints);
                }
                "Exit" => {
                    self.forwarded.remove(&id_key(&msg["requestId"]));
                    if let Some(value) = msg["exit"].get_mut("value") {
                        strip_direct_endpoints(value);
                    }
                }
                _ => {}
            }
            self.send(&msg).await?;
        }
        Ok(())
    }
}

async fn reach(
    m: &ProxyMachine,
    target: &str,
    wake: bool,
) -> Result<(TunnelEndpoint, Box<Upstream>), Unreachable> {
    let mut attempt = 1;
    loop {
        let failed = match m.server(wake).await {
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
        if sink.send(out).await.is_err() {
            return Lost::Closed;
        }
    }
}
