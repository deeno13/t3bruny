//! T3's linked environments through the proxy: another T3 server, such as T3 Code's own, links to
//! the machine at the proxy's address, and agents there call its tools. The machine's server makes
//! the link and judges its calls; the proxy only remembers which tokens may wake the machine.
//! Adapted from t3boat (see NOTICE).

use super::{Credential, M, MAX_BODY, Relay, auth, forward, relay, target};
use crate::proxy::ProxyMachine;
use crate::store::{LinkToken, Secret};
use axum::Json;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

const SESSION_ID: HeaderName = HeaderName::from_static("mcp-session-id");
/// When the link ends, on the answer to a call that renewed it.
const EXPIRES_AT: &str = "t3-link-expires-at";
/// The token's answer is a small JSON object.
const MAX_TOKEN_ANSWER: usize = 64 * 1024;

/// A step of linking. Anyone may take these, so they never wake the machine: 503 until it is live.
pub(super) async fn step(State(m): M, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    if m.is_client(&parts.headers) {
        return forward(m, parts, body).await;
    }
    let route = Relay {
        target: target(&parts.uri),
        credential: Credential::Caller,
        wake: false,
    };
    relay(&m, parts, body, route).await
}

/// The last step, which gives the other server its token.
pub(super) async fn token(state: M, mut req: Request) -> Response {
    #[derive(Deserialize)]
    struct Issued {
        access_token: String,
        expires_in: u32,
    }
    let State(m) = &state;
    let m = m.clone();
    // The answer is read here.
    req.headers_mut().remove(header::ACCEPT_ENCODING);
    let answer = step(state, req).await;
    if answer.status() != StatusCode::OK {
        return answer;
    }
    let (head, body) = answer.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_TOKEN_ANSWER).await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    if let Ok(issued) = serde_json::from_slice::<Issued>(&body) {
        let now = m.clock().now();
        let link = LinkToken {
            token: Secret(issued.access_token),
            expires_at: now + TimeDelta::seconds(issued.expires_in.into()),
        };
        let kept = m.update(|proxy| {
            proxy.link_tokens.retain(|link| link.expires_at > now);
            proxy.link_tokens.push(link.clone());
        });
        if let Err(e) = kept {
            tracing::error!("could not keep the link to {}: {e:#}", m.vm_id);
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        tracing::info!("a T3 server linked to {}", m.vm_id);
    }
    Response::from_parts(head, Body::from(body))
}

/// The machine's tools. Only a tool call of someone who was let in wakes it and counts as use;
/// what else they send is answered here while it is not live. Anyone else's requests are the
/// machine's to judge, and get 503 until it is live: a linked server takes a 401 for the end of
/// the link.
pub(super) async fn mcp(State(m): M, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let is_client = m.is_client(&parts.headers);
    let link = m.link(&parts.headers);
    let known = is_client || link.is_some();
    let message: Value = if parts.method == Method::POST {
        serde_json::from_slice(&body).unwrap_or_default()
    } else {
        Value::Null
    };
    if known
        && !m.gate.is_live()
        && let Some(answer) = answer_asleep(&parts.method, &message)
    {
        return answer;
    }
    let route = Relay {
        target: target(&parts.uri),
        credential: if is_client {
            Credential::Proxy
        } else {
            Credential::Caller
        },
        wake: known && calls_tool(&message),
    };
    let answer = relay(&m, parts, Body::from(body), route).await;
    if let Some(link) = link {
        m.observe_link(&link, &answer);
    }
    answer
}

fn calls_tool(message: &Value) -> bool {
    let is_call = |message: &Value| message["method"] == "tools/call";
    is_call(message)
        || message
            .as_array()
            .is_some_and(|all| all.iter().any(is_call))
}

/// What opens an MCP session and asks after it, which another server does by itself and gives 3s.
/// The machine answers 404 to a call in the session opened here, and its caller then opens another
/// one there, as after any restart. `None`: only the machine can answer.
fn answer_asleep(method: &Method, message: &Value) -> Option<Response> {
    if *method != Method::POST {
        // As a server without a stream of its own answers.
        return Some(StatusCode::METHOD_NOT_ALLOWED.into_response());
    }
    let result = |result: Value| {
        Json(json!({"jsonrpc": "2.0", "id": message["id"], "result": result})).into_response()
    };
    Some(match message["method"].as_str()? {
        "initialize" => {
            let opened = result(json!({
                "protocolVersion": message["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "t3bruny", "version": env!("CARGO_PKG_VERSION")},
            }));
            ([(SESSION_ID, auth::random_token())], opened).into_response()
        }
        "ping" => result(json!({})),
        method if method.starts_with("notifications/") => StatusCode::ACCEPTED.into_response(),
        _ => return None,
    })
}

impl ProxyMachine {
    /// The link the request comes through, by a token that was issued through this proxy.
    fn link(&self, headers: &HeaderMap) -> Option<LinkToken> {
        let token = auth::bearer(headers)?;
        let now = self.clock().now();
        let mut links = self.record()?.proxy.link_tokens.into_iter();
        links.find(|link| link.token.0 == token && link.expires_at > now)
    }

    /// Takes in what the machine's answer says of the link.
    fn observe_link(&self, link: &LinkToken, answer: &Response) {
        let renewed = answer.headers().get(EXPIRES_AT);
        let renewed = renewed.and_then(|at| at.to_str().ok()?.parse::<DateTime<Utc>>().ok());
        let ended = answer.status() == StatusCode::UNAUTHORIZED;
        let kept = self.update(|proxy| {
            if ended {
                proxy.link_tokens.retain(|kept| kept.token != link.token);
            }
            for kept in &mut proxy.link_tokens {
                if kept.token == link.token {
                    kept.expires_at = renewed.unwrap_or(kept.expires_at);
                }
            }
        });
        if let Err(e) = kept {
            tracing::warn!("could not keep the link to {}: {e:#}", self.vm_id);
        }
    }
}
