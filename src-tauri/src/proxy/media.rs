//! WebSockets and streams relayed to the machine, with a media ticket the proxy issues itself in
//! the URL (an image or a WebSocket cannot send a header) or its bearer token. Adapted from
//! t3boat (see NOTICE).
//!
//! Device and browser-preview streams are live pictures of what runs on the machine, so they
//! exist only while it runs. T3 Code keeps retrying one while it is on screen, so they never wake
//! the machine: a Paused one answers 503. So does any socket T3 adds, which needs the bearer token
//! until it is known. Dictation is opened by a person and wakes it.

use super::auth::TicketUse;
use super::upstream::{PING, SILENCE, Upstream};
use super::{
    Credential, M, ProxyMachine, Relay, Unreachable, answer_head, query_param, query_without,
    relay, unauthorized,
};
use crate::process::redact;
use axum::body::Body;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame as DownClose, Message as DownMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderName, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use tokio_tungstenite::tungstenite::http::Response as UpResponse;
use tokio_tungstenite::tungstenite::protocol::CloseFrame as UpClose;
use tokio_tungstenite::tungstenite::{Error as UpError, Message as UpMsg};

/// T3's mark on a tunnel refusal: the machine was reached and nothing listens on the port.
const TUNNEL_PORT_REFUSED: HeaderName = HeaderName::from_static("x-t3-tunnel-port-refused");

/// What a socket gets while the machine does not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asleep {
    /// Opened by a person: the machine wakes for it.
    Wakes,
    /// 503, until the machine runs.
    Unavailable,
    /// The preview tunnel: nothing listens on a Paused machine, so it is refused as T3 refuses a
    /// port nothing listens on.
    PortRefused,
}

/// `/api/device-hub/*` and `/api/preview-stream/*`: plain requests (snapshots, MJPEG and event
/// streams, uploads) and WebSockets alike.
pub(super) async fn stream(
    State(m): M,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let Some(target) = ticketed_target(&m, &parts) else {
        return unauthorized();
    };
    if let Ok(upgrade) = upgrade {
        return socket(m, upgrade, target, Asleep::Unavailable).await;
    }
    let route = Relay {
        target,
        credential: Credential::Proxy,
        wake: false,
    };
    relay(&m, parts, body, route).await
}

/// `/ws/voice`: dictation, opened by a person with a mic click.
pub(super) async fn voice(State(m): M, upgrade: WebSocketUpgrade, req: Request) -> Response {
    match ticketed_target(&m, &req.into_parts().0) {
        Some(target) => socket(m, upgrade, target, Asleep::Wakes).await,
        None => unauthorized(),
    }
}

/// `/api/preview/tunnel`: a TCP connection to a loopback port on the machine, for preview pages.
/// T3 Code's desktop app also opens one on its own with every connection, retrying until it
/// learns whether the machine shares this computer's loopback, so it never wakes the machine.
pub(super) async fn tunnel(State(m): M, upgrade: WebSocketUpgrade, req: Request) -> Response {
    match ticketed_target(&m, &req.into_parts().0) {
        Some(target) => socket(m, upgrade, target, Asleep::PortRefused).await,
        None => unauthorized(),
    }
}

/// Relays a WebSocket the caller may open to `target` on the machine.
pub(super) async fn socket(
    m: Arc<ProxyMachine>,
    upgrade: WebSocketUpgrade,
    target: String,
    asleep: Asleep,
) -> Response {
    let server = match m.server_apart(asleep == Asleep::Wakes).await {
        Ok(server) => server,
        Err(Unreachable::Asleep) if asleep == Asleep::PortRefused => {
            let refused = [(TUNNEL_PORT_REFUSED, "1")];
            return (StatusCode::FORBIDDEN, refused, "The machine is asleep").into_response();
        }
        Err(e) => return e.into_response(),
    };
    match server.connect(&target).await {
        Ok(up) => upgrade.on_upgrade(move |down| async move {
            // Dictation is use for as long as it goes on. A preview page that someone clicks
            // through opens tunnel after tunnel; one left open may send heartbeats through its own.
            let mut is_new = true;
            let used = || {
                let first = std::mem::take(&mut is_new);
                if asleep == Asleep::Wakes || asleep == Asleep::PortRefused && first {
                    m.gate.used();
                }
            };
            tokio::select! {
                () = pump(down, up, used) => {}
                () = m.stopped() => {}
            }
        }),
        Err(e) => match e.downcast_ref() {
            Some(UpError::Http(res)) => machine_refusal(res),
            _ => (StatusCode::BAD_GATEWAY, redact(&format!("{e:#}"))).into_response(),
        },
    }
}

/// The machine's own refusal (no device hub, a tunnel port nothing listens on) reaches T3 Code as
/// it was, headers included: they say what it means.
fn machine_refusal(res: &UpResponse<Option<Vec<u8>>>) -> Response {
    let mut answer = answer_head(res.status(), res.headers())
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
    // Its body, maybe read only in part, is not passed on.
    answer.headers_mut().remove(header::CONTENT_LENGTH);
    answer
}

/// Path and query on the machine, minus the proxy's ticket; `None` if the caller holds neither a
/// media ticket nor a token of this proxy.
fn ticketed_target(m: &ProxyMachine, parts: &Parts) -> Option<String> {
    let path = parts.uri.path();
    let query = parts.uri.query().unwrap_or_default();
    // A ticket opens media routes only, and the request goes on with the proxy's full token.
    let ticketed = !leaves_its_route(path)
        && query_param(query, "wsTicket")
            .is_some_and(|ticket| m.auth.check_ticket(&ticket, TicketUse::Media));
    if !ticketed && !m.is_client(&parts.headers) {
        return None;
    }
    Some(match query_without(query, &["wsTicket"]) {
        query if query.is_empty() => path.to_owned(),
        query => format!("{path}?{query}"),
    })
}

/// Whether the path has `..` or `.` segments, however spelled, which the machine's server could
/// resolve to another route.
fn leaves_its_route(path: &str) -> bool {
    urlencoding::decode(path).map_or(true, |path| {
        path.split(['/', '\\'])
            .any(|segment| matches!(segment, "." | ".."))
    })
}

/// Passes frames both ways until either side ends, close code and reason included: T3 Code reads
/// them to tell a closed tab from a stream to reopen.
/// `used` is told of every message from T3 Code.
async fn pump(down: WebSocket, up: Upstream, mut used: impl FnMut()) {
    let (mut to_client, mut from_client) = down.split();
    let (mut to_machine, mut from_machine) = up.split();
    let upward = async {
        let mut ping = tokio::time::interval(PING);
        loop {
            let msg = tokio::select! {
                msg = from_client.next() => match msg {
                    Some(Ok(msg)) => {
                        used();
                        machine_message(msg)
                    }
                    _ => break,
                },
                _ = ping.tick() => Some(UpMsg::Ping(Default::default())),
            };
            if let Some(msg) = msg
                && to_machine.send(msg).await.is_err()
            {
                break;
            }
        }
    };
    let downward = async {
        // Pongs count: only a machine that stopped answering falls silent.
        while let Ok(Some(Ok(msg))) = tokio::time::timeout(SILENCE, from_machine.next()).await {
            if let Some(msg) = client_message(msg)
                && to_client.send(msg).await.is_err()
            {
                break;
            }
        }
    };
    tokio::select! {
        () = upward => {}
        () = downward => {}
    }
}

/// Each side answers its own pings; the rest crosses over as it is.
fn machine_message(msg: DownMsg) -> Option<UpMsg> {
    Some(match msg {
        DownMsg::Text(text) => UpMsg::text(text.as_str()),
        DownMsg::Binary(bytes) => UpMsg::Binary(bytes),
        DownMsg::Close(frame) => UpMsg::Close(frame.map(|f| UpClose {
            code: f.code.into(),
            reason: f.reason.as_str().into(),
        })),
        DownMsg::Ping(_) | DownMsg::Pong(_) => return None,
    })
}

fn client_message(msg: UpMsg) -> Option<DownMsg> {
    Some(match msg {
        UpMsg::Text(text) => DownMsg::text(text.as_str()),
        UpMsg::Binary(bytes) => DownMsg::Binary(bytes),
        UpMsg::Close(frame) => DownMsg::Close(frame.map(|f| DownClose {
            code: f.code.into(),
            reason: f.reason.as_str().into(),
        })),
        UpMsg::Ping(_) | UpMsg::Pong(_) | UpMsg::Frame(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_cannot_climb_out_of_its_route() {
        for path in [
            "/api/device-hub/../projects/mutate",
            "/api/device-hub/%2E%2e/projects/mutate",
            "/api/device-hub/.%2e\\projects",
            "/api/device-hub/..%2Fprojects",
        ] {
            assert!(leaves_its_route(path), "{path}");
        }
        assert!(!leaves_its_route("/api/preview-stream/tab-1/app..v2.js"));
    }
}
