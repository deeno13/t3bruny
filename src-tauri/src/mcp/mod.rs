//! The embedded MCP server coding agents on this computer drive t3bruny through (ADR-0005):
//! streamable HTTP on 127.0.0.1, one JSON response per request. Only agents registered in Settings
//! have its token; the `Origin` and `Host` checks keep web pages out. Adapted from t3boat (see
//! NOTICE).

pub mod clients;
pub mod tools;

use crate::app::App;
use crate::process::redact;
use crate::proxy::auth::random_token;
use anyhow::{Context, Result, bail};
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, HOST, ORIGIN};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use clients::{Client, ClientConfigs, ClientStatus};
use serde::Serialize;
use serde_json::{Value, json};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, oneshot};
use tools::Tool;

/// Just below the Sleep-Aware Proxy's ports.
pub const DEFAULT_PORT: u16 = 42699;
const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";
/// Longer calls answer early and finish in the background, under clients' tool timeouts
/// (Codex: 60 s).
const WAIT: Duration = Duration::from_secs(40);
const INSTRUCTIONS: &str = "t3bruny manages the user's Bruny cloud machines. Address a machine by \
its name or id from list_machines. A Paused machine costs no compute and keeps its memory and \
disk; wake_machine starts it and the user pays while it runs.";

/// What Settings shows of the server.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStatus {
    pub port: u16,
    pub endpoint: String,
    /// Why the server is not listening.
    pub error: Option<String>,
    pub clients: Vec<ClientStatus>,
}

pub fn endpoint(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

impl App {
    /// The token of the MCP server, made on first use.
    pub fn mcp_token(&self) -> Result<String> {
        if let Some(token) = self.store.read(|state| state.mcp_token.clone()) {
            return Ok(token);
        }
        self.store
            .update(|state| Ok(state.mcp_token.get_or_insert_with(random_token).clone()))
    }
}

/// What a request is answered from.
struct Service {
    app: Arc<App>,
    tools: Vec<Tool>,
    wait: Duration,
}

#[derive(Default)]
struct Listening {
    /// The port served, and what stops serving it when dropped.
    server: Option<(u16, oneshot::Sender<()>)>,
    error: Option<String>,
}

pub struct McpServer {
    service: Arc<Service>,
    listening: Mutex<Listening>,
}

impl McpServer {
    pub fn new(app: Arc<App>) -> Arc<Self> {
        Self::with_tools(app, tools::core(), WAIT)
    }

    /// With these tools, each given `wait` to answer in.
    pub fn with_tools(app: Arc<App>, tools: Vec<Tool>, wait: Duration) -> Arc<Self> {
        Arc::new(Self {
            service: Arc::new(Service { app, tools, wait }),
            listening: Mutex::default(),
        })
    }

    /// Serves on the port in Settings.
    pub async fn start(&self) -> Result<SocketAddr> {
        let mut listening = self.listening.lock().await;
        let port = self.service.app.settings().mcp_port;
        let token = self.service.app.mcp_token()?;
        match self.bind(port, &token).await {
            Ok((address, stop)) => {
                *listening = Listening {
                    server: Some((address.port(), stop)),
                    error: None,
                };
                Ok(address)
            }
            Err(e) => {
                listening.error = Some(format!("{e:#}"));
                Err(e)
            }
        }
    }

    /// Moves to another port and saves it, staying where it was if that one cannot be had. The
    /// token changes too: agents still set up for the old port show it to whatever is there next.
    pub async fn set_port(&self, port: u16) -> Result<McpStatus> {
        if port == 0 {
            bail!("The port must be between 1 and 65535");
        }
        {
            let mut listening = self.listening.lock().await;
            let served = listening.server.as_ref().map(|(port, _)| *port);
            if served != Some(port) {
                let token = random_token();
                let (address, stop) = self.bind(port, &token).await?;
                let mut settings = self.service.app.settings();
                settings.mcp_port = port;
                self.service.app.save_settings(settings)?;
                self.service.app.store.update(|state| {
                    state.mcp_token = Some(token);
                    Ok(())
                })?;
                *listening = Listening {
                    server: Some((address.port(), stop)),
                    error: None,
                };
            }
        }
        self.status().await
    }

    pub async fn status(&self) -> Result<McpStatus> {
        let token = self.service.app.mcp_token()?;
        let listening = self.listening.lock().await;
        let served = listening.server.as_ref().map(|(port, _)| *port);
        let port = served.unwrap_or_else(|| self.service.app.settings().mcp_port);
        let endpoint = endpoint(port);
        Ok(McpStatus {
            port,
            clients: ClientConfigs::new(&self.service.app.paths, token).status(&endpoint),
            endpoint,
            error: listening.error.clone(),
        })
    }

    /// Adds this server to the agent's user config, unless something else may have its port: that
    /// would be shown the token.
    pub async fn register(&self, client: Client) -> Result<McpStatus> {
        if self.listening.lock().await.server.is_none() {
            bail!("The MCP server isn't running");
        }
        let endpoint = self.status().await?.endpoint;
        let token = self.service.app.mcp_token()?;
        ClientConfigs::new(&self.service.app.paths, token).register(client, &endpoint)?;
        self.status().await
    }

    /// Loopback only, whatever the port.
    async fn bind(&self, port: u16, token: &str) -> Result<(SocketAddr, oneshot::Sender<()>)> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .with_context(|| format!("could not listen on 127.0.0.1:{port}"))?;
        let address = listener.local_addr()?;
        let router = router(self.service.clone(), token);
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let served = axum::serve(listener, router).with_graceful_shutdown(async {
                let _ = stopped.await;
            });
            if let Err(e) = served.await {
                tracing::error!("the MCP server stopped: {e}");
            }
        });
        Ok((address, stop))
    }
}

/// Only POST is routed, so GET and DELETE get 405: there is no event stream or session.
fn router(service: Arc<Service>, token: &str) -> Router {
    let bearer: Arc<str> = format!("Bearer {token}").into();
    Router::new()
        .route("/mcp", post(handle))
        // Around everything, unknown paths and methods included.
        .layer(middleware::from_fn_with_state(bearer, registered_only))
        .layer(middleware::from_fn(local_only))
        .with_state(service)
}

/// Keeps web pages out: a browser sends `Origin` with its requests and an agent does not, and a
/// loopback `Host` blocks DNS rebinding.
async fn local_only(request: Request, next: Next) -> Response {
    let headers = request.headers();
    let mut hosts = headers.get_all(HOST).iter();
    let local_host = matches!(
        (hosts.next(), hosts.next()),
        (Some(host), None) if host.to_str().is_ok_and(is_loopback)
    );
    // A request line naming a host overrides the header.
    let local_target = request
        .uri()
        .authority()
        .is_none_or(|a| is_loopback(a.as_str()));
    if headers.contains_key(ORIGIN) || !local_host || !local_target {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

/// Keeps other local processes out: only a registered agent's config has the token.
async fn registered_only(State(bearer): State<Arc<str>>, request: Request, next: Next) -> Response {
    let shown = request.headers().get(AUTHORIZATION);
    if shown.is_none_or(|shown| shown.as_bytes() != bearer.as_bytes()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

/// `127.0.0.1`, `localhost` or `[::1]`, with or without a port.
fn is_loopback(authority: &str) -> bool {
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => (host, Some(port)),
        _ => (authority, None),
    };
    port.is_none_or(|port| port.parse::<u16>().is_ok())
        && (host == "127.0.0.1" || host == "[::1]" || host.eq_ignore_ascii_case("localhost"))
}

async fn handle(State(service): State<Arc<Service>>, body: Bytes) -> Response {
    let Ok(message) = serde_json::from_slice::<Value>(&body) else {
        return Json(reply(Value::Null, Err((-32700, "parse error".into())))).into_response();
    };
    if !message.is_object() {
        return Json(reply(Value::Null, Err((-32600, "invalid request".into())))).into_response();
    }
    // Notifications, and answers to requests, get no reply.
    let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = service.dispatch(method, &message["params"]).await;
    Json(reply(id.clone(), result)).into_response()
}

type RpcResult = Result<Value, (i64, String)>;

fn reply(id: Value, result: RpcResult) -> Value {
    match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }),
    }
}

impl Service {
    async fn dispatch(&self, method: &str, params: &Value) -> RpcResult {
        match method {
            "initialize" => Ok(initialize(params)),
            "ping" => Ok(json!({})),
            "tools/list" => {
                let tools: Vec<Value> = self.offered().map(Tool::describe).collect();
                Ok(json!({ "tools": tools }))
            }
            "tools/call" => self.call(params).await,
            method => Err((-32601, format!("unknown method {method}"))),
        }
    }

    /// The `pool_` tools exist only while the Worker Pool is on.
    fn offered(&self) -> impl Iterator<Item = &Tool> {
        let pool = self.app.settings().worker_pool.enabled;
        self.tools
            .iter()
            .filter(move |tool| pool || !tool.name.starts_with("pool_"))
    }

    async fn call(&self, params: &Value) -> RpcResult {
        let name = params["name"].as_str().unwrap_or_default();
        let Some(tool) = self.offered().find(|tool| tool.name == name) else {
            return Err((-32602, format!("unknown tool {name}")));
        };
        let run = (tool.run)(self.app.clone(), params["arguments"].clone());
        // Detached, so a client that gives up does not leave a wake or pause halfway.
        let tool_name = tool.name;
        let task = tokio::spawn(async move {
            run.await.map_err(|e| {
                let why = redact(&format!("{e:#}"));
                tracing::warn!("the MCP tool {tool_name} failed: {why}");
                why
            })
        });
        let (text, failed) = match tokio::time::timeout(self.wait, task).await {
            Ok(Ok(Ok(text))) => (text, false),
            Ok(Ok(Err(why))) => (why, true),
            Ok(Err(e)) => (format!("{name} stopped unexpectedly: {e}"), true),
            Err(_) => {
                let check = match name {
                    "create_snapshot" => {
                        "Have the user check Snapshots in t3bruny before relying on it."
                    }
                    name if name.starts_with("pool_") => "pool_status shows the Leases.",
                    _ => "list_machines shows the machine's state.",
                };
                let text = format!(
                    "Still running in the background: {name} has not finished, so its outcome is \
                     unknown and it may still fail. Do not assume it worked, and do not call it \
                     again yet. {check}"
                );
                (text, false)
            }
        };
        Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": failed }))
    }
}

fn initialize(params: &Value) -> Value {
    let asked = params["protocolVersion"].as_str().unwrap_or_default();
    let version = PROTOCOL_VERSIONS
        .iter()
        .find(|v| **v == asked)
        .unwrap_or(&DEFAULT_PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": clients::NAME, "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}
