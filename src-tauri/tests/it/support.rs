use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::bruny::{AuthSource, BrunyRestClient, Credentials};

pub const KEY: &str = "abx_test";

#[derive(Default)]
struct Mock {
    answers: Mutex<HashMap<String, (u16, String)>>,
    /// Given before `answers`, one request each.
    next: Mutex<HashMap<String, VecDeque<(u16, String)>>>,
    requests: Mutex<Vec<String>>,
    bodies: Mutex<Vec<(String, String)>>,
}

/// Bruny over real HTTP. It accepts only `KEY` and answers only what it was told to.
pub struct MockBruny {
    pub url: String,
    mock: Arc<Mock>,
}

impl MockBruny {
    pub async fn start() -> Self {
        let mock = Arc::new(Mock::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new().fallback(answer).with_state(mock.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { url, mock }
    }

    /// Sets the answer to `path`, query included, such as `/v1/events?cursor=2`.
    pub fn on(&self, path: &str, status: u16, body: Value) {
        let mut answers = self.mock.answers.lock().unwrap();
        answers.insert(path.to_owned(), (status, body.to_string()));
    }

    /// Adds an answer to give once, before the one set with `on`.
    pub fn then(&self, path: &str, status: u16, body: Value) {
        let mut next = self.mock.next.lock().unwrap();
        let answers = next.entry(path.to_owned()).or_default();
        answers.push_back((status, body.to_string()));
    }

    /// The bodies sent with `request`.
    pub fn bodies(&self, request: &str) -> Vec<String> {
        let bodies = self.mock.bodies.lock().unwrap();
        let sent = bodies.iter().filter(|(r, _)| r == request);
        sent.map(|(_, body)| body.clone()).collect()
    }

    /// Requests so far, such as `GET /v1/vms`.
    pub fn requests(&self) -> Vec<String> {
        self.mock.requests.lock().unwrap().clone()
    }

    pub fn count(&self, request: &str) -> usize {
        self.requests().iter().filter(|r| *r == request).count()
    }

    pub fn client(&self) -> BrunyRestClient {
        BrunyRestClient::new(Credentials {
            api_key: KEY.into(),
            base_url: self.url.clone(),
            source: AuthSource::CliConfig,
        })
        .unwrap()
    }
}

async fn answer(State(mock): State<Arc<Mock>>, request: Request) -> Response {
    let path = request.uri().path_and_query().unwrap().to_string();
    let line = format!("{} {path}", request.method());
    mock.requests.lock().unwrap().push(line.clone());
    let authorization = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = axum::body::to_bytes(request.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = String::from_utf8_lossy(&body).into_owned();
    mock.bodies.lock().unwrap().push((line, body));
    if authorization.as_deref() != Some(&format!("Bearer {KEY}")) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let once = mock
        .next
        .lock()
        .unwrap()
        .get_mut(&path)
        .and_then(|a| a.pop_front());
    let answer = once.or_else(|| mock.answers.lock().unwrap().get(&path).cloned());
    let (status, body) = answer.unwrap_or((404, "{}".into()));
    let status = StatusCode::from_u16(status).unwrap();
    if status == StatusCode::TOO_MANY_REQUESTS {
        return (status, [("retry-after", "90")], body).into_response();
    }
    (status, body).into_response()
}

pub fn page(items: Vec<Value>, next_cursor: Option<&str>) -> Value {
    json!({ "items": items, "next_cursor": next_cursor })
}

/// A machine as `GET /v1/vms` really answers it.
pub fn vm(id: &str, name: &str, status: &str) -> Value {
    json!({
        "account_id": "a0000000-0000-0000-0000-000000000000",
        "id": id,
        "name": name,
        "region": "kul1",
        "plan": "medium-8g",
        "image": "debian-13-desktop",
        "desired_state": status,
        "status": status,
        "created_at": "2026-12-22T08:00:00.123456Z",
        "updated_at": "2026-12-23T08:00:00.123456Z",
        "deleted_at": null,
        "locked": false,
        "idle_pause_minutes": null,
        "auto_wake": null,
        "effective_idle_pause_minutes": 0,
        "effective_auto_wake": true,
        "effective_deep_sleep": { "mode": "off" },
        "paused_reason": if status == "stopped" { json!("user") } else { Value::Null },
        "deep_sleep_until": null
    })
}

/// An executable `bruny` in `dir` that runs `script`.
#[cfg(unix)]
pub fn fake_cli(dir: &Path, script: &str) -> std::path::PathBuf {
    fake_executable(&dir.join("bruny"), script)
}

#[cfg(unix)]
pub fn fake_executable(path: &Path, script: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_owned()
}

/// Waits, in real time, for what real sockets are about to bring.
pub async fn until(what: &str, condition: impl Fn() -> bool) {
    for _ in 0..500 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

/// What `bruny 0.6.8` prints for `fork --json`: a line for each machine, then one object or an
/// array of them.
pub fn forked(machines: &[(&str, &str)]) -> String {
    let lines: String = machines
        .iter()
        .map(|(_, name)| format!("{name} is running (4s).\n"))
        .collect();
    let machines: Vec<Value> = machines
        .iter()
        .map(|(id, name)| vm(id, name, "running"))
        .collect();
    let json = match &machines[..] {
        [machine] => serde_json::to_string_pretty(machine),
        machines => serde_json::to_string_pretty(machines),
    };
    format!("{lines}{}\n", json.unwrap())
}
