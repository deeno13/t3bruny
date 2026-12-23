//! Sleep-Aware Proxy: the localhost server T3 Code knows a T3-Managed Machine by, one per machine
//! on its permanent port. Adapted from t3boat (see NOTICE).
//!
//! It pairs with T3 Code itself and relays everything else to the T3 server on the machine, which
//! it reaches through the `Transport` with a token of its own.

pub mod auth;
pub mod classify;
pub mod machine;
pub mod manager;
pub mod media;
pub mod session;
pub mod upstream;

pub use machine::{ProxyContext, ProxyMachine, Unreachable};
pub use manager::ProxyManager;

use anyhow::{Context, Result};
use auth::TicketUse;
use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Form, Json, Router};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use upstream::Server;

type M = State<Arc<ProxyMachine>>;

const TOKEN_EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
/// Ten years: the proxy's own tokens never make T3 Code pair again.
const CLIENT_TOKEN_TTL: TimeDelta = TimeDelta::days(3650);
/// A T3 server linked to the machine gives its descriptor 3s on loopback. A refresh gets half of
/// that; the last one seen answers after it.
const DESCRIPTOR_REFRESH: Duration = Duration::from_millis(1500);
/// With none seen yet, as long as T3 Code waits (10s), less a margin.
const FIRST_DESCRIPTOR: Duration = Duration::from_secs(8);
/// T3's largest request: a 100 MB file into the preview browser.
const MAX_BODY: usize = 128 * 1024 * 1024;

/// Serves the machine on `127.0.0.1:<port>` until it is stopped, and answers the port taken: with
/// 0, any free one.
pub async fn serve(machine: Arc<ProxyMachine>, port: u16) -> Result<(u16, JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| format!("could not listen on 127.0.0.1:{port}"))?;
    let port = listener.local_addr()?.port();
    let stopped = machine.stopped();
    let server = axum::serve(listener, router(machine)).with_graceful_shutdown(stopped);
    let task = tokio::spawn(async move {
        if let Err(e) = server.await {
            tracing::error!("the proxy on port {port} ended: {e}");
        }
    });
    Ok((port, task))
}

fn router(machine: Arc<ProxyMachine>) -> Router {
    Router::new()
        .route("/.well-known/t3/environment", get(descriptor))
        .route("/oauth/token", post(oauth_token))
        .route("/api/auth/session", get(auth_session))
        .route("/api/auth/websocket-ticket/{opens}", post(ticket))
        .route("/ws", get(ws))
        .route("/api/device-hub/{*path}", any(media::stream))
        .route("/api/preview-stream/{*path}", any(media::stream))
        .route("/api/preview/tunnel", get(media::tunnel))
        .route("/ws/voice", get(media::voice))
        .route("/api/observability/v1/traces", post(traces))
        .fallback(fallback)
        .layer(middleware::from_fn(cors))
        .layer(middleware::from_fn(local_host_only))
        .with_state(machine)
}

/// Web pages can reach 127.0.0.1 too, through DNS rebinding; only requests addressed to this
/// computer by name are T3 Code's.
async fn local_host_only(req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST);
    if !host.and_then(|h| h.to_str().ok()).is_some_and(is_loopback) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

fn is_loopback(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    name.eq_ignore_ascii_case("localhost") || matches!(name, "127.0.0.1" | "[::1]")
}

/// The renderer runs at `t3code://app`; the real server allows any origin, so does the proxy.
async fn cors(req: Request, next: Next) -> Response {
    let mut res = if req.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    for (name, value) in [
        ("access-control-allow-origin", "*"),
        ("access-control-allow-methods", "GET, POST, OPTIONS"),
        (
            "access-control-allow-headers",
            "authorization, b3, traceparent, content-type, dpop, x-t3-orchestration-protocol",
        ),
        ("access-control-max-age", "600"),
    ] {
        res.headers_mut().insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    res
}

fn unauthorized() -> Response {
    let error = Json(json!({"error": "unauthorized"}));
    (StatusCode::UNAUTHORIZED, error).into_response()
}

fn iso(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Who the machine's T3 server is, as last seen while it cannot be asked.
async fn descriptor(State(m): M) -> Response {
    let seen = m.record().is_some_and(|r| r.proxy.descriptor.is_some());
    let patience = if seen {
        DESCRIPTOR_REFRESH
    } else {
        FIRST_DESCRIPTOR
    };
    // On its own, as opening a tunnel can outlast this request.
    let refresh = tokio::spawn({
        let m = m.clone();
        async move {
            if let Err(e) = m.refresh_identity().await {
                tracing::warn!("could not ask {} who it is: {e:#}", m.vm_id);
            }
        }
    });
    let _ = tokio::time::timeout(patience, refresh).await;
    let known = m
        .record()
        .and_then(|r| r.proxy.descriptor.map(|d| (r.name, d)));
    match known {
        Some((name, mut descriptor)) => {
            // T3 Code's sidebar shows the machine's name, not its hostname.
            descriptor["label"] = Value::String(name);
            Json(descriptor).into_response()
        }
        // Passing, so T3 Code keeps trying instead of giving up on the connection.
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// The session the proxy has on the machine, which its clients act with.
async fn known_session(m: &ProxyMachine) -> Option<Value> {
    let known = || m.record()?.proxy.auth_session;
    if known().is_none()
        && let Err(e) = m.refresh_identity().await
    {
        tracing::warn!("could not ask {} for its session: {e:#}", m.vm_id);
    }
    known()
}

/// Trades a pairing code for a token of this proxy.
async fn oauth_token(State(m): M, Form(form): Form<HashMap<String, String>>) -> Response {
    let refuse = |error| (StatusCode::BAD_REQUEST, Json(json!({"error": error}))).into_response();
    let field = |name| form.get(name).map(String::as_str).unwrap_or_default();
    if field("grant_type") != TOKEN_EXCHANGE {
        return refuse("unsupported_grant_type");
    }
    // Before the code is spent, as it works only once.
    let Some(session) = known_session(&m).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if !m.auth.redeem_pairing_code(field("subject_token")) {
        return refuse("invalid_grant");
    }
    let token = auth::random_token();
    if let Err(e) = m.update(|proxy| proxy.client_tokens.push(token.clone())) {
        tracing::error!("could not save T3 Code's token: {e:#}");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let scopes = session["scopes"].as_array().into_iter().flatten();
    let scopes: Vec<_> = scopes.filter_map(Value::as_str).collect();
    let mut body = json!({
        "access_token": token,
        "issued_token_type": "urn:ietf:params:oauth:token-type:access_token",
        "token_type": "Bearer",
        "expires_in": CLIENT_TOKEN_TTL.num_seconds(),
        "scope": scopes.join(" "),
    });
    if let Some(permissions) = session.get("permissions") {
        body["permissions"] = permissions.clone();
    }
    tracing::info!("T3 Code paired with {}", m.vm_id);
    Json(body).into_response()
}

async fn auth_session(State(m): M, headers: HeaderMap) -> Response {
    if !m.is_client(&headers) {
        return unauthorized();
    }
    match known_session(&m).await {
        Some(mut session) => {
            session["expiresAt"] = Value::String(iso(m.clock().now() + CLIENT_TOKEN_TTL));
            Json(session).into_response()
        }
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// The proxy's own tickets, for the RPC socket and for media streams alike: asking for one never
/// reaches the machine.
async fn ticket(State(m): M, Path(opens): Path<TicketUse>, headers: HeaderMap) -> Response {
    if !m.is_client(&headers) {
        return unauthorized();
    }
    let (ticket, expires) = m.auth.issue_ticket(opens);
    Json(json!({"ticket": ticket, "expiresAt": iso(expires)})).into_response()
}

async fn ws(
    State(m): M,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let query = query.unwrap_or_default();
    if query_param(&query, "orchestrationProtocol").as_deref() != Some("2") {
        let error = json!({
            "code": "orchestration_protocol_incompatible",
            "message": "This machine speaks orchestration protocol 2.",
        });
        return (StatusCode::UPGRADE_REQUIRED, Json(error)).into_response();
    }
    let ticketed = query_param(&query, "wsTicket")
        .is_some_and(|ticket| m.auth.check_ticket(&ticket, TicketUse::Rpc));
    if !ticketed && !m.is_client(&headers) {
        return unauthorized();
    }
    upgrade.on_upgrade(move |socket| session::run(m, socket, query))
}

/// Renderer traces: periodic, so forwarding them would keep the machine from pausing.
async fn traces() -> Response {
    StatusCode::OK.into_response()
}

/// Request headers that end at the proxy. Cookies are shared by every server on this computer's
/// loopback, and `dpop` proves a token the machine never sees.
const NOT_FORWARDED: &[&str] = &["authorization", "content-length", "cookie", "dpop", "host"];

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Routes whose URL carries its own one-time token instead of a bearer header.
const URL_TOKEN_ROUTES: &[&str] = &["/api/assets/", "/api/attachments/upload/"];

fn query_param(query: &str, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// `query` without the parameters named in `drop`, the rest byte for byte.
fn query_without(query: &str, drop: &[&str]) -> String {
    let kept = |pair: &&str| {
        let name = pair.split('=').next().unwrap_or_default();
        !pair.is_empty() && !drop.contains(&name)
    };
    query.split('&').filter(kept).collect::<Vec<_>>().join("&")
}

fn target(uri: &Uri) -> String {
    let target = uri.path_and_query().map_or("/", |target| target.as_str());
    target.to_owned()
}

/// How a request goes on to the T3 server on the machine.
struct Relay {
    /// Path and query there.
    target: String,
    /// Whether it carries the proxy's token. The caller's own never goes on.
    authorized: bool,
    /// Whether it may wake a Paused machine. If not, it is answered 503 meanwhile.
    wake: bool,
}

/// Everything without a route of its own. Its sockets are whatever T3 adds: one T3 Code opens on
/// its own and retries would keep the machine from pausing, so they never wake it.
async fn fallback(
    State(m): M,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    match upgrade {
        Ok(_) if !m.is_client(&parts.headers) => unauthorized(),
        Ok(upgrade) => {
            media::socket(m, upgrade, target(&parts.uri), media::Asleep::Unavailable).await
        }
        Err(_) => forward(m, parts, body).await,
    }
}

/// Plain requests go to the machine with the proxy's token. Reads never wake it. Neither do
/// URL-token requests without a bearer, which may come from any web page.
async fn forward(m: Arc<ProxyMachine>, parts: Parts, body: Body) -> Response {
    let authorized = m.is_client(&parts.headers);
    let url_token = URL_TOKEN_ROUTES
        .iter()
        .any(|route| parts.uri.path().starts_with(route));
    let anonymous = url_token && !parts.headers.contains_key(header::AUTHORIZATION);
    if !authorized && !anonymous {
        return unauthorized();
    }
    let route = Relay {
        target: target(&parts.uri),
        authorized,
        wake: authorized && !is_read(&parts.method),
    };
    relay(&m, parts, body, route).await
}

fn is_read(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
}

/// Sends the request to the machine's server and streams its answer back, unbuffered.
async fn relay(m: &ProxyMachine, parts: Parts, body: Body, route: Relay) -> Response {
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let send = async |server: Server| -> Result<reqwest::Response> {
        let url = server.url(&route.target);
        let mut request = m.http.request(parts.method.clone(), url).body(body.clone());
        for (name, value) in &parts.headers {
            if !HOP_BY_HOP.contains(&name.as_str()) && !NOT_FORWARDED.contains(&name.as_str()) {
                request = request.header(name, value);
            }
        }
        if route.authorized {
            request = request.header(header::AUTHORIZATION, server.bearer()?);
        }
        // Its URL may hold a token.
        Ok(request.send().await.map_err(reqwest::Error::without_url)?)
    };
    let unsent = |e: &anyhow::Error| {
        e.downcast_ref()
            .is_some_and(|e: &reqwest::Error| e.is_connect())
    };
    let mut answer = match m.server(route.wake).await {
        Ok(server) => send(server).await,
        Err(e) => return e.into_response(),
    };
    // The tunnel has just closed: nothing reached the machine, so once more through a new one.
    if answer.as_ref().is_err_and(unsent) {
        answer = match m.server(route.wake).await {
            Ok(server) => send(server).await,
            Err(e) => return e.into_response(),
        };
    }
    match answer {
        Ok(answer) => {
            let head = answer_head(answer.status(), answer.headers());
            let body = answer.bytes_stream().take_until(m.stopped());
            head.body(Body::from_stream(body))
                .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
        }
        Err(e) => (StatusCode::BAD_GATEWAY, format!("{e:#}")).into_response(),
    }
}

/// The machine's answer as T3 Code gets it: its status and end-to-end headers.
fn answer_head(status: StatusCode, headers: &HeaderMap) -> axum::http::response::Builder {
    let mut answer = Response::builder().status(status);
    for (name, value) in headers {
        if !HOP_BY_HOP.contains(&name.as_str()) {
            answer = answer.header(name, value);
        }
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_names_are_this_computer() {
        for host in [
            "localhost",
            "LocalHost:42700",
            "127.0.0.1:42700",
            "[::1]",
            "[::1]:42700",
        ] {
            assert!(is_loopback(host), "{host}");
        }
        for host in [
            "",
            "evil.com:42700",
            "localhost.evil.com",
            "127.0.0.1.evil.com:42700",
            "localhost:42700@evil.com",
            "0.0.0.0:42700",
            "192.168.1.5",
        ] {
            assert!(!is_loopback(host), "{host}");
        }
    }
}
