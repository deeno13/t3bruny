//! The T3 server on the machine, reached through its tunnel with the proxy's own token. Adapted
//! from t3boat (see NOTICE).

use super::query_without;
use crate::contracts::TunnelEndpoint;
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, header};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub type Upstream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How often the proxy pings an open socket, and how long silence means it is dead: the tunnel
/// of a machine that was paused elsewhere stays open without a word.
pub const PING: Duration = Duration::from_secs(10);
pub const SILENCE: Duration = Duration::from_secs(30);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// The most one message may hold in all its parts.
const MAX_MESSAGE: usize = 128 * 1024 * 1024;
/// Marks every part of a message but the last.
const PART: char = '\u{1e}';

/// Where the machine's T3 server is, and the proxy's credential there.
#[derive(Clone)]
pub struct Server {
    pub endpoint: TunnelEndpoint,
    pub(super) token: String,
}

impl Server {
    pub fn new(endpoint: TunnelEndpoint, token: String) -> Self {
        Self { endpoint, token }
    }

    /// `target` is a path and query.
    pub(super) fn url(&self, target: &str) -> String {
        format!("{}{target}", self.endpoint)
    }

    pub(super) fn bearer(&self) -> Result<HeaderValue> {
        let mut value = HeaderValue::from_str(&format!("Bearer {}", self.token))?;
        value.set_sensitive(true);
        Ok(value)
    }

    /// Opens `target` as a WebSocket.
    pub async fn connect(&self, target: &str) -> Result<Upstream> {
        let url = format!("ws://127.0.0.1:{}{target}", self.endpoint.port);
        let mut request = url.into_client_request()?;
        let headers = request.headers_mut();
        headers.insert(header::AUTHORIZATION, self.bearer()?);
        let connecting = tokio_tungstenite::connect_async(request);
        let (socket, _) = tokio::time::timeout(CONNECT_TIMEOUT, connecting)
            .await
            .context("the T3 server did not answer in time")??;
        Ok(socket)
    }

    /// One unary request, as a T3 client makes it: its value, or the server's own failure message.
    pub async fn call(&self, tag: &str, payload: Value) -> Result<Value> {
        let (_, value) = self
            .subscribe_until(tag, payload, CALL_TIMEOUT, |_| None::<()>)
            .await?;
        Ok(value)
    }

    /// Several unary requests on one short-lived connection. Answers in request order, each the
    /// success value or the server's failure message.
    pub async fn call_many(
        &self,
        requests: Vec<(String, Value)>,
    ) -> Result<Vec<Result<Value, String>>> {
        let mut calls = Calls::open(self, CALL_TIMEOUT).await?;
        let mut results = vec![Ok(Value::Null); requests.len()];
        let mut pending = HashMap::new();
        for (i, (tag, payload)) in requests.into_iter().enumerate() {
            calls.request(i, &tag, payload).await?;
            pending.insert(i.to_string(), i);
        }
        while !pending.is_empty() {
            for mut message in calls.next().await? {
                if message["_tag"] == "Exit"
                    && let Some(i) = pending.remove(&id_key(&message["requestId"]))
                {
                    results[i] = exit_value(&mut message["exit"]);
                }
            }
        }
        Ok(results)
    }

    /// Opens `tag` and hands every streamed item to `on_item` until it returns a result, or the
    /// request ends: `(Some(result), Null)` or `(None, exit value)`. Acks each chunk, as T3's
    /// clients do, so the server keeps sending.
    pub async fn subscribe_until<T>(
        &self,
        tag: &str,
        payload: Value,
        timeout: Duration,
        mut on_item: impl FnMut(&Value) -> Option<T>,
    ) -> Result<(Option<T>, Value)> {
        let mut calls = Calls::open(self, timeout).await?;
        calls.request(0, tag, payload).await?;
        loop {
            for mut message in calls.next().await.with_context(|| tag.to_owned())? {
                match message["_tag"].as_str().unwrap_or_default() {
                    "Chunk" => {
                        let items = message["values"].as_array();
                        if let Some(found) = items.into_iter().flatten().find_map(&mut on_item) {
                            return Ok((Some(found), Value::Null));
                        }
                        calls
                            .send(json!({"_tag": "Ack", "requestId": message["requestId"]}))
                            .await?;
                    }
                    "Exit" => match exit_value(&mut message["exit"]) {
                        Ok(value) => return Ok((None, value)),
                        Err(failure) => bail!(failure),
                    },
                    _ => {}
                }
            }
        }
    }
}

/// The RPC socket. `client_query` carries the desktop's client* parameters through, minus its
/// proxy ticket. Parts are asked for so that a large message shows life as it comes in.
pub fn rpc_target(client_query: &str) -> String {
    let client = query_without(
        client_query,
        &["wsTicket", "orchestrationProtocol", "frameParts"],
    );
    let separator = if client.is_empty() { "" } else { "&" };
    format!("/ws?orchestrationProtocol=2&frameParts=1{separator}{client}")
}

/// Puts messages the server sent in parts together again.
#[derive(Default)]
pub struct FrameParts(String);

impl FrameParts {
    /// The whole message once `frame` completes it.
    pub fn join(&mut self, frame: &str) -> Result<Option<String>> {
        let part = frame.strip_prefix(PART);
        let text = part.unwrap_or(frame);
        ensure!(
            self.0.len() + text.len() <= MAX_MESSAGE,
            "the T3 server sent too large a message"
        );
        self.0.push_str(text);
        Ok(part.is_none().then(|| std::mem::take(&mut self.0)))
    }
}

/// Effect RPC accepts one message or an array of them per frame.
pub(super) fn messages(text: &str) -> Result<Vec<Value>> {
    Ok(match serde_json::from_str(text)? {
        Value::Array(messages) => messages,
        message => vec![message],
    })
}

/// A request id to look up by, whether it came as a number or a string.
pub(super) fn id_key(id: &Value) -> String {
    match id {
        Value::String(id) => id.clone(),
        id => id.to_string(),
    }
}

/// A short-lived RPC connection of the proxy's own.
pub(super) struct Calls {
    socket: Upstream,
    parts: FrameParts,
    deadline: Instant,
}

impl Calls {
    /// For calls made one after the other with `call`.
    pub async fn one_by_one(server: &Server) -> Result<Self> {
        Self::open(server, CALL_TIMEOUT).await
    }

    /// Answers once the server has: the success value or its failure message.
    pub async fn call(&mut self, tag: &str, payload: Value) -> Result<Result<Value, String>> {
        self.deadline = Instant::now() + CALL_TIMEOUT;
        self.request(0, tag, payload).await?;
        loop {
            let messages = self.next().await.with_context(|| tag.to_owned())?;
            if let Some(mut exit) = messages.into_iter().find(|m| m["_tag"] == "Exit") {
                return Ok(exit_value(&mut exit["exit"]));
            }
        }
    }

    async fn open(server: &Server, timeout: Duration) -> Result<Self> {
        Ok(Self {
            deadline: Instant::now() + timeout,
            socket: server.connect(&rpc_target("")).await?,
            parts: FrameParts::default(),
        })
    }

    async fn request(&mut self, id: usize, tag: &str, payload: Value) -> Result<()> {
        let id = id.to_string();
        self.send(
            json!({"_tag": "Request", "id": id, "tag": tag, "payload": payload, "headers": []}),
        )
        .await
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        Ok(self.socket.send(Message::text(message.to_string())).await?)
    }

    /// What the next whole frame holds.
    async fn next(&mut self) -> Result<Vec<Value>> {
        loop {
            let frame = tokio::time::timeout_at(self.deadline, self.socket.next())
                .await
                .context("the T3 server did not answer in time")?
                .context("the T3 server closed the connection")??;
            if let Message::Text(text) = frame
                && let Some(text) = self.parts.join(&text)?
            {
                return messages(&text);
            }
        }
    }
}

fn exit_value(exit: &mut Value) -> Result<Value, String> {
    if exit["_tag"] == "Success" {
        Ok(exit["value"].take())
    } else {
        Err(failure_message(exit))
    }
}

/// What a failed request's cause says: the typed error's message, else its tag or the defect.
fn failure_message(exit: &Value) -> String {
    let cause = &exit["cause"][0];
    let error = &cause["error"];
    [
        &error["message"],
        &error["detail"],
        &error["_tag"],
        &cause["defect"],
    ]
    .into_iter()
    .find_map(Value::as_str)
    .unwrap_or("the request failed")
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_target_keeps_the_client_parameters_only() {
        assert_eq!(rpc_target(""), "/ws?orchestrationProtocol=2&frameParts=1");
        assert_eq!(
            rpc_target(
                "wsTicket=t&clientOs=mac%20os&orchestrationProtocol=1&frameParts=1&clientSurface=desktop"
            ),
            "/ws?orchestrationProtocol=2&frameParts=1&clientOs=mac%20os&clientSurface=desktop"
        );
    }

    #[test]
    fn parts_join_into_one_message_and_the_next_starts_afresh() {
        let mut parts = FrameParts::default();
        assert_eq!(parts.join("\u{1e}{\"a\":").unwrap(), None);
        assert_eq!(parts.join("\u{1e}1").unwrap(), None);
        assert_eq!(parts.join("}").unwrap().as_deref(), Some("{\"a\":1}"));
        assert_eq!(parts.join("[]").unwrap().as_deref(), Some("[]"));
    }
}
