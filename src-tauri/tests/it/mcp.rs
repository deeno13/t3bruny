use crate::support::{KEY, MockBruny, fake_cli, fake_executable, page, vm};
use async_trait::async_trait;
use chrono::DateTime;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::app::{App, AuthState};
use t3bruny_lib::bruny::AuthEnv;
use t3bruny_lib::clock::SystemClock;
use t3bruny_lib::contracts::{LeaseCheck, LeaseGuard};
use t3bruny_lib::mcp::clients::{Client, ClientConfigs};
use t3bruny_lib::mcp::tools::Tool;
use t3bruny_lib::mcp::{DEFAULT_PORT, McpServer, endpoint};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::store::{Settings, TrackedBurst};
use t3bruny_lib::worker_pool::host_short;
use t3bruny_lib::worker_pool::lock_store::{Holder, LockStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "mcp-secret";

const EXCLUDED: [&str; 5] = [
    "delete_machine",
    "unlock_delete_lock",
    "host_public",
    "force_unlock",
    "restore_snapshot",
];

/// `worker-01` is leased by another host.
struct Pool;

#[async_trait]
impl LeaseGuard for Pool {
    async fn check_pause_allowed(&self, vm_name: &str) -> LeaseCheck {
        if vm_name != "worker-01" {
            return LeaseCheck::Allowed;
        }
        LeaseCheck::LeasedElsewhere {
            host: "mac-mini".into(),
            label: "ci".into(),
            expires_at: DateTime::UNIX_EPOCH,
        }
    }

    async fn is_leased(&self, vm_name: &str) -> bool {
        vm_name == "worker-01"
    }
}

/// A signed-in app, against a mock Bruny and with its files in a temp dir.
struct Desktop {
    bruny: MockBruny,
    root: tempfile::TempDir,
    app: Arc<App>,
}

impl Desktop {
    async fn new() -> Self {
        let bruny = MockBruny::start().await;
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(root.path());
        fs::create_dir_all(paths.bruny_cli_config().parent().unwrap()).unwrap();
        fs::write(
            paths.bruny_cli_config(),
            json!({ "url": bruny.url, "api_key": KEY }).to_string(),
        )
        .unwrap();
        fake_cli(&root.path().join("bin"), "exit 0");
        // An `ssh` that reaches no lock host.
        fake_executable(&root.path().join("path/ssh"), "exit 255");
        let path = [root.path().join("path"), "/bin".into()];
        let app = App::new(
            paths,
            AuthEnv {
                path: Some(std::env::join_paths(path).unwrap()),
                ..AuthEnv::default()
            },
            Arc::new(SystemClock),
            Arc::new(Pool),
            Box::new(|_, _| {}),
        )
        .unwrap();
        assert_eq!(app.setup().await.auth, AuthState::SignedIn);
        // Any free port.
        app.save_settings(Settings {
            mcp_port: 0,
            ..app.settings()
        })
        .unwrap();
        use_test_token(&app);
        Self { bruny, root, app }
    }

    async fn serve(&self) -> (Arc<McpServer>, SocketAddr) {
        let server = McpServer::new(self.app.clone());
        let address = server.start().await.unwrap();
        (server, address)
    }

    /// Lists the machines, each `(id, name, status)`.
    fn machines(&self, machines: &[(&str, &str, &str)]) {
        let items = machines.iter().map(|(id, name, s)| vm(id, name, s));
        self.bruny.on("/v1/vms", 200, page(items.collect(), None));
    }

    /// Installs a `bruny` that logs its arguments and then runs `body`.
    fn cli(&self, body: &str) {
        let script = format!(
            "printf '%s\\n' \"$*\" >> '{}'\n{body}",
            self.root.path().join("bruny.log").display()
        );
        fake_cli(&self.root.path().join("bin"), &script);
    }

    fn cli_log(&self) -> Vec<String> {
        fs::read_to_string(self.root.path().join("bruny.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn enable_pool(&self, lock_host: &str) {
        let mut settings = self.app.settings();
        settings.worker_pool.enabled = true;
        settings.worker_pool.lock_host = lock_host.to_owned();
        settings.worker_pool.workers = vec!["worker-02".into()];
        self.app.save_settings(settings).unwrap();
    }

    fn locks(&self) -> LockStore {
        LockStore::Local {
            root: AppPaths::under(self.root.path()).pool_lock_dir().to_owned(),
            clock: Arc::new(SystemClock),
        }
    }

    async fn lease(&self, worker: &str, owner: &str) {
        let holder = Holder {
            owner: owner.into(),
            host: host_short(),
            label: "ci".into(),
        };
        self.locks().acquire(worker, &holder, 600).await.unwrap();
    }

    async fn leased(&self, worker: &str) -> bool {
        self.locks()
            .snapshot()
            .await
            .unwrap()
            .live(worker)
            .is_some()
    }

    /// Makes `action` on the machine work, taking it from one status to another.
    fn actionable(&self, id: &str, name: &str, from: &str, to: &str) {
        let path = format!("/v1/vms/{id}");
        self.bruny.then(&path, 200, vm(id, name, from));
        self.bruny.on(&path, 200, vm(id, name, to));
        let operation = |status| json!({ "id": "op-1", "kind": "x", "status": status, "vm_id": id, "error": null });
        self.bruny.on(
            &format!("{path}/actions"),
            200,
            json!({ "vm": vm(id, name, from), "operation": operation("running") }),
        );
        self.bruny
            .on("/v1/operations/op-1?wait=20", 200, operation("succeeded"));
    }
}

/// Gives the app the token that `send` and `call` show.
pub fn use_test_token(app: &App) {
    app.store
        .update(|state| {
            state.mcp_token = Some(TOKEN.into());
            Ok(())
        })
        .unwrap();
}

/// Shows the token, unless `headers` say otherwise.
async fn send(
    address: SocketAddr,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (StatusCode, String) {
    let mut request = reqwest::Client::new()
        .request(method, format!("http://{address}{path}"))
        .body(body.to_owned());
    if !headers.iter().any(|(name, _)| *name == "authorization") {
        request = request.bearer_auth(TOKEN);
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await.unwrap();
    (response.status(), response.text().await.unwrap())
}

async fn rpc(address: SocketAddr, method: &str, params: Value) -> Value {
    let request = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
    let (status, body) = send(address, Method::POST, "/mcp", &[], &request.to_string()).await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_str(&body).unwrap()
}

/// The text a tool answered with, and whether it failed.
pub async fn call(address: SocketAddr, name: &str, arguments: Value) -> (String, bool) {
    let params = json!({ "name": name, "arguments": arguments });
    let result = rpc(address, "tools/call", params).await["result"].clone();
    (
        result["content"][0]["text"].as_str().unwrap().to_owned(),
        result["isError"].as_bool().unwrap(),
    )
}

async fn tool_names(address: SocketAddr) -> Vec<String> {
    let tools = rpc(address, "tools/list", json!({})).await["result"]["tools"].clone();
    let tools = tools.as_array().unwrap().iter();
    tools
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

/// What a tool that succeeded answered with.
async fn answer(address: SocketAddr, name: &str, arguments: Value) -> Value {
    let (text, failed) = call(address, name, arguments).await;
    assert!(!failed, "{name}: {text}");
    serde_json::from_str(&text).unwrap()
}

/// The message of a failure that only the user can get past.
async fn needs_the_user(address: SocketAddr, name: &str, arguments: Value) -> String {
    let (text, failed) = call(address, name, arguments).await;
    assert!(failed, "{name}: {text}");
    let error: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(error["code"], "desktop_confirmation_required");
    error["message"].as_str().unwrap().to_owned()
}

/// The status line of the answer to a request written by hand.
async fn raw(address: SocketAddr, head: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = format!("{head}Content-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response.lines().next().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn any_origin_and_any_foreign_host_are_forbidden() {
    let desktop = Desktop::new().await;
    let (_server, address) = desktop.serve().await;
    assert_eq!(address.ip().to_string(), "127.0.0.1");
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

    for headers in [
        ("origin", "https://evil.com"),
        ("origin", "http://localhost:3000"),
        ("origin", "http://127.0.0.1"),
        ("origin", "null"),
        ("host", "evil.com:42699"),
        ("host", "192.168.1.5:42699"),
        ("host", "localhost.evil.com"),
        ("host", "evil.com@127.0.0.1"),
        ("host", "127.0.0.1:evil.com"),
        ("host", "0.0.0.0:42699"),
    ] {
        for (method, path) in [
            (Method::POST, "/mcp"),
            (Method::GET, "/mcp"),
            (Method::OPTIONS, "/mcp"),
            (Method::GET, "/elsewhere"),
        ] {
            let (status, _) = send(address, method, path, &[headers], ping).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{headers:?} {path}");
        }
    }
    for host in [
        "127.0.0.1",
        "localhost",
        "LocalHost:42699",
        "[::1]",
        "[::1]:42699",
    ] {
        let (status, _) = send(address, Method::POST, "/mcp", &[("host", host)], ping).await;
        assert_eq!(status, StatusCode::OK, "{host}");
    }
    for head in [
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nHost: evil.com\r\n",
        "POST http://evil.com/mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n",
        "POST /mcp HTTP/1.0\r\n",
    ] {
        assert!(raw(address, head).await.contains(" 403 "), "{head}");
    }
    assert_eq!(desktop.bruny.requests(), Vec::<String>::new());
}

#[tokio::test]
async fn only_the_token_opens_it() {
    let desktop = Desktop::new().await;
    let (_server, address) = desktop.serve().await;
    let wake = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"wake_machine","arguments":{"machine":"dev"}}}"#;

    for authorization in [
        "",
        "Bearer",
        "Bearer ",
        "Bearer wrong",
        TOKEN,
        "Basic mcp-secret",
    ] {
        for method in [Method::POST, Method::GET] {
            let headers = [("authorization", authorization)];
            let (status, body) = send(address, method, "/mcp", &headers, wake).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{authorization:?}");
            assert_eq!(body, "");
        }
    }
    let head = "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n";
    assert!(raw(address, head).await.contains(" 401 "));
    assert_eq!(desktop.bruny.requests(), Vec::<String>::new());
}

#[tokio::test]
async fn the_token_is_random_and_outlives_a_restart() {
    let tokens = [(), ()].map(|()| {
        let root = tempfile::tempdir().unwrap();
        let open = || {
            App::new(
                AppPaths::under(root.path()),
                AuthEnv::default(),
                Arc::new(SystemClock),
                Arc::new(Pool),
                Box::new(|_, _| {}),
            )
            .unwrap()
        };
        let token = open().mcp_token().unwrap();
        assert_eq!(open().mcp_token().unwrap(), token);
        token
    });
    assert_eq!(tokens[0].len(), 43);
    assert_ne!(tokens[0], tokens[1]);
}

#[tokio::test]
async fn registers_the_token_without_showing_it() {
    let desktop = Desktop::new().await;
    let (server, _) = desktop.serve().await;

    let status = server.register(Client::ClaudeCode).await.unwrap();

    assert!(status.clients[0].registered);
    assert!(!serde_json::to_string(&status).unwrap().contains(TOKEN));
    let config = desktop.root.path().join("home/.claude.json");
    let config: Value = serde_json::from_slice(&fs::read(config).unwrap()).unwrap();
    let server = &config["mcpServers"]["t3bruny"];
    assert_eq!(server["url"], status.endpoint);
    assert_eq!(server["headers"]["Authorization"], "Bearer mcp-secret");
}

#[tokio::test]
async fn speaks_streamable_http() {
    let desktop = Desktop::new().await;
    let (_server, address) = desktop.serve().await;

    let answer = rpc(
        address,
        "initialize",
        json!({ "protocolVersion": "2025-03-26" }),
    )
    .await;
    assert_eq!(answer["id"], 7);
    assert_eq!(answer["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(answer["result"]["serverInfo"]["name"], "t3bruny");
    assert_eq!(answer["result"]["capabilities"], json!({ "tools": {} }));
    let answer = rpc(
        address,
        "initialize",
        json!({ "protocolVersion": "1999-01-01" }),
    )
    .await;
    assert_eq!(answer["result"]["protocolVersion"], "2025-06-18");

    let initialized = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let (status, body) = send(address, Method::POST, "/mcp", &[], initialized).await;
    assert_eq!((status, body.as_str()), (StatusCode::ACCEPTED, ""));
    assert_eq!(rpc(address, "ping", json!({})).await["result"], json!({}));
    let unknown = rpc(address, "resources/list", json!({})).await;
    assert_eq!(unknown["error"]["code"], -32601);
    for (body, code) in [("{ nope", -32700), ("[]", -32600)] {
        let (_, answer) = send(address, Method::POST, "/mcp", &[], body).await;
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["error"]["code"], code);
    }
    for method in [Method::GET, Method::DELETE] {
        let (status, _) = send(address, method, "/mcp", &[], "").await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    }
}

const TOOLS: [&str; 8] = [
    "list_machines",
    "wake_machine",
    "pause_machine",
    "get_metrics",
    "create_machine",
    "create_snapshot",
    "fork_snapshot",
    "manage_port_links",
];
const POOL_TOOLS: [&str; 3] = ["pool_status", "pool_acquire", "pool_release"];

#[tokio::test]
async fn only_the_safe_tools_exist_and_the_pool_ones_only_while_it_is_on() {
    let desktop = Desktop::new().await;
    desktop.machines(&[("vm-1", "calm-otter", "running")]);
    let (_server, address) = desktop.serve().await;
    let unknown = async |name: &str| {
        let arguments = json!({ "machine": "calm-otter", "worker": "calm-otter" });
        let params = json!({ "name": name, "arguments": arguments });
        let answer = rpc(address, "tools/call", params).await;
        assert_eq!(answer["error"]["code"], -32602, "{name}");
        assert!(rpc(address, name, json!({})).await["error"]["code"] == -32601);
    };

    assert_eq!(tool_names(address).await, TOOLS);
    for name in EXCLUDED.into_iter().chain(POOL_TOOLS) {
        unknown(name).await;
    }

    desktop.enable_pool("");
    assert_eq!(
        tool_names(address).await,
        [&TOOLS[..], &POOL_TOOLS].concat()
    );
    for name in EXCLUDED {
        unknown(name).await;
    }
    assert_eq!(desktop.bruny.requests(), Vec::<String>::new());
}

#[tokio::test]
async fn lists_the_fleet_without_waking_anything() {
    let desktop = Desktop::new().await;
    desktop.machines(&[
        ("vm-1", "calm-otter", "stopped"),
        ("vm-2", "worker-01", "running"),
    ]);
    desktop.app.store.add_machine("vm-1", "calm-otter").unwrap();
    let (_server, address) = desktop.serve().await;

    for _ in 0..2 {
        let (text, failed) = call(address, "list_machines", json!({})).await;
        assert!(!failed, "{text}");
        let fleet: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(fleet["machines"][0]["name"], "calm-otter");
        assert_eq!(fleet["machines"][0]["powerState"], "paused");
        assert_eq!(fleet["machines"][0]["localPort"], 42700);
        assert_eq!(fleet["machines"][1]["powerState"], "running");
    }
    // Asked once: the second answer was still fresh.
    assert_eq!(desktop.bruny.requests(), ["GET /v1/vms", "GET /v1/me"]);
}

#[tokio::test]
async fn wakes_a_machine_by_name() {
    let desktop = Desktop::new().await;
    desktop.machines(&[("vm-1", "calm-otter", "stopped")]);
    desktop.actionable("vm-1", "calm-otter", "running", "running");
    let (_server, address) = desktop.serve().await;

    let (text, failed) = call(address, "wake_machine", json!({ "machine": "calm-otter" })).await;

    assert_eq!((text.as_str(), failed), ("calm-otter is running.", false));
    assert_eq!(
        desktop.bruny.bodies("POST /v1/vms/vm-1/actions"),
        [r#"{"action":"resume"}"#]
    );

    let (text, failed) = call(address, "wake_machine", json!({ "machine": "nope" })).await;
    assert!(
        failed && text.starts_with("no machine is called nope"),
        "{text}"
    );
    let (text, failed) = call(address, "wake_machine", json!({})).await;
    assert!(
        failed && text.starts_with("`machine` is required"),
        "{text}"
    );
}

#[tokio::test]
async fn pauses_a_machine_by_id_but_not_one_leased_elsewhere() {
    let desktop = Desktop::new().await;
    desktop.machines(&[
        ("vm-1", "calm-otter", "running"),
        ("vm-2", "worker-01", "running"),
    ]);
    desktop.actionable("vm-1", "calm-otter", "running", "stopped");
    desktop
        .bruny
        .on("/v1/vms/vm-2", 200, vm("vm-2", "worker-01", "running"));
    let (_server, address) = desktop.serve().await;

    let (text, failed) = call(address, "pause_machine", json!({ "machine": "vm-1" })).await;
    assert!(!failed, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({ "kind": "paused", "vmName": "calm-otter" })
    );

    let (text, failed) = call(address, "pause_machine", json!({ "machine": "worker-01" })).await;
    assert!(!failed, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["kind"],
        "skippedForeignLease"
    );
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-2/actions"), 0);
}

#[tokio::test]
async fn a_slow_tool_answers_early_and_still_finishes() {
    static FINISHED: AtomicBool = AtomicBool::new(false);
    let desktop = Desktop::new().await;
    let slow = |name| Tool {
        name,
        description: "",
        input_schema: json!({ "type": "object" }),
        run: |_, _| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                FINISHED.store(true, Ordering::SeqCst);
                Ok("done".into())
            })
        },
    };
    desktop.enable_pool("");
    let checks = [
        ("slow", "list_machines"),
        ("pool_acquire", "pool_status"),
        ("create_snapshot", "check Snapshots in t3bruny"),
    ];
    let tools = checks.iter().map(|(name, _)| slow(name)).collect();
    let server = McpServer::with_tools(desktop.app.clone(), tools, Duration::from_millis(1));
    let address = server.start().await.unwrap();

    for (name, check) in checks {
        let (text, failed) = call(address, name, json!({})).await;
        assert!(!failed && text.starts_with("Still running"), "{text}");
        assert!(
            text.contains("outcome is unknown") && text.contains(check),
            "{text}"
        );
    }
    crate::support::until("the tool to finish", || FINISHED.load(Ordering::SeqCst)).await;
}

#[tokio::test]
async fn moves_to_another_port_only_if_it_can() {
    let desktop = Desktop::new().await;
    let (server, first) = desktop.serve().await;
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken_port = taken.local_addr().unwrap().port();

    assert!(server.set_port(taken_port).await.is_err());
    assert!(server.set_port(0).await.is_err());
    assert_eq!(server.status().await.unwrap().port, first.port());

    assert_eq!(desktop.app.mcp_token().unwrap(), TOKEN);

    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let status = server.set_port(port).await.unwrap();
    let token = desktop.app.mcp_token().unwrap();
    assert_ne!(token, TOKEN);
    assert_eq!(status.endpoint, endpoint(port));
    assert_eq!(desktop.app.settings().mcp_port, port);
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    for (token, expected) in [
        (token.as_str(), StatusCode::OK),
        (TOKEN, StatusCode::UNAUTHORIZED),
    ] {
        let bearer = format!("Bearer {token}");
        let headers = [("authorization", bearer.as_str())];
        let (status, _) = send(address, Method::POST, "/mcp", &headers, ping).await;
        assert_eq!(status, expected);
    }
    let gone = || std::net::TcpStream::connect(first).is_err();
    crate::support::until("the old port to close", gone).await;
    // The same port again is no conflict with itself.
    server.set_port(port).await.unwrap();
    assert_eq!(desktop.app.mcp_token().unwrap(), token);
}

#[tokio::test]
async fn a_taken_port_is_reported() {
    let desktop = Desktop::new().await;
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    desktop
        .app
        .save_settings(Settings {
            mcp_port: port,
            ..desktop.app.settings()
        })
        .unwrap();
    let server = McpServer::new(desktop.app.clone());

    assert!(server.start().await.is_err());

    let status = server.status().await.unwrap();
    assert_eq!(status.port, port);
    assert!(status.error.unwrap().contains("could not listen"));
    // Whatever has the port would be shown the token.
    assert!(server.register(Client::Codex).await.is_err());
    assert!(!desktop.root.path().join("home/.codex/config.toml").exists());
}

#[test]
fn settings_saved_before_the_server_get_its_default_port() {
    let settings: Settings = serde_json::from_value(json!({ "launchAtLogin": true })).unwrap();
    assert_eq!(settings.mcp_port, DEFAULT_PORT);
}

fn configs() -> (tempfile::TempDir, ClientConfigs) {
    let root = tempfile::tempdir().unwrap();
    let configs = ClientConfigs::new(&AppPaths::under(root.path()), TOKEN.into());
    (root, configs)
}

fn write(configs: &ClientConfigs, client: Client, text: &str) {
    let path = configs.path(client);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(configs: &ClientConfigs, client: Client) -> String {
    fs::read_to_string(configs.path(client)).unwrap()
}

const URL: &str = "http://127.0.0.1:42699/mcp";
/// What Codex is told to send.
const HEADERS: &str = r#"http_headers = { Authorization = "Bearer mcp-secret" }"#;

/// Registers, checks it says so, and that doing it again changes nothing.
fn register(configs: &ClientConfigs, client: Client) -> String {
    assert!(!configs.registered(client, URL).unwrap());
    configs.register(client, URL).unwrap();
    assert!(configs.registered(client, URL).unwrap());
    let text = read(configs, client);
    configs.register(client, URL).unwrap();
    assert_eq!(read(configs, client), text);
    text
}

#[test]
fn every_config_is_below_the_temp_dir() {
    let (root, configs) = configs();
    for client in [Client::ClaudeCode, Client::Codex, Client::Antigravity] {
        assert!(configs.path(client).starts_with(root.path()));
        let text = register(&configs, client);
        assert!(text.contains(URL));
    }
}

#[test]
fn claude_code_keeps_everything_else_in_order() {
    let (_root, configs) = configs();
    write(
        &configs,
        Client::ClaudeCode,
        r#"{
  "zeta": 1,
  "alpha": { "cost": 0.30000000000000004, "big": 9007199254740993 },
  "mcpServers": {
    "other": { "type": "stdio", "command": "other" },
    "t3bruny": { "type": "stdio", "command": "old", "args": [], "timeout": 5 }
  }
}
"#,
    );

    let text = register(&configs, Client::ClaudeCode);

    assert!(text.find("zeta").unwrap() < text.find("alpha").unwrap());
    assert!(text.contains("0.30000000000000004") && text.contains("9007199254740993"));
    assert!(text.ends_with("}\n"));
    let config: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        config["mcpServers"],
        json!({
            "other": { "type": "stdio", "command": "other" },
            "t3bruny": {
                "type": "http",
                "url": URL,
                "headers": { "Authorization": "Bearer mcp-secret" },
                "timeout": 5
            }
        })
    );
}

#[test]
fn codex_keeps_the_other_tables_and_comments() {
    let (_root, configs) = configs();
    let before = r#"# mine
model = "gpt" # pinned

[mcp_servers.other]
command = "other"

[profiles.work]
model = "x"
"#;
    write(&configs, Client::Codex, before);

    let text = register(&configs, Client::Codex);

    for line in before.lines() {
        assert!(text.contains(line), "{line}");
    }
    assert!(text.contains(&format!(
        "[mcp_servers.t3bruny]\nurl = \"{URL}\"\n{HEADERS}"
    )));

    // Another port, and an entry that used to start a command.
    write(
        &configs,
        Client::Codex,
        "[mcp_servers.t3bruny]\ncommand = \"old\"\nargs = []\ntool_timeout_sec = 90\n",
    );
    let text = register(&configs, Client::Codex);
    assert_eq!(
        text,
        format!("[mcp_servers.t3bruny]\ntool_timeout_sec = 90\nurl = \"{URL}\"\n{HEADERS}\n")
    );

    write(
        &configs,
        Client::Codex,
        "mcp_servers = { other = { url = \"u\" } }\n",
    );
    let text = register(&configs, Client::Codex);
    assert!(text.contains("other = { url = \"u\" }"), "{text}");
}

#[test]
fn antigravity_keeps_the_other_servers() {
    let (root, configs) = configs();
    let other = json!({ "command": "driver", "args": ["mcp"], "disabled": true });
    write(
        &configs,
        Client::Antigravity,
        &json!({ "mcpServers": { "cua-driver": other } }).to_string(),
    );

    let text = register(&configs, Client::Antigravity);

    assert!(
        configs
            .path(Client::Antigravity)
            .ends_with(".gemini/config/mcp_config.json")
    );
    let config: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        config["mcpServers"],
        json!({ "cua-driver": other, "t3bruny": {
            "serverUrl": URL,
            "headers": { "Authorization": "Bearer mcp-secret" }
        } })
    );

    // An older install, which has only the former file.
    fs::remove_file(configs.path(Client::Antigravity)).unwrap();
    let former = root.path().join("home/.gemini/antigravity/mcp_config.json");
    fs::create_dir_all(former.parent().unwrap()).unwrap();
    fs::write(&former, "").unwrap();
    assert_eq!(configs.path(Client::Antigravity), former);
    register(&configs, Client::Antigravity);
}

#[test]
fn an_agent_without_the_token_is_not_registered() {
    let (_root, configs) = configs();
    for (client, text) in [
        (
            Client::ClaudeCode,
            json!({ "mcpServers": { "t3bruny": { "type": "http", "url": URL } } }).to_string(),
        ),
        (
            Client::Codex,
            format!("[mcp_servers.t3bruny]\nurl = \"{URL}\"\n"),
        ),
        (
            Client::Antigravity,
            json!({ "mcpServers": { "t3bruny": {
                "serverUrl": URL,
                "headers": { "Authorization": "Bearer old" }
            } } })
            .to_string(),
        ),
    ] {
        write(&configs, client, &text);
        register(&configs, client);
    }
}

#[test]
fn other_headers_are_kept() {
    let (_root, configs) = configs();
    let server = json!({ "headers": { "X-Mine": "1" }, "headersHelper": "old" });
    for client in [Client::ClaudeCode, Client::Antigravity] {
        write(
            &configs,
            client,
            &json!({ "mcpServers": { "t3bruny": server } }).to_string(),
        );
        let config: Value = serde_json::from_str(&register(&configs, client)).unwrap();
        let server = &config["mcpServers"]["t3bruny"];
        assert_eq!(
            server["headers"],
            json!({ "X-Mine": "1", "Authorization": "Bearer mcp-secret" })
        );
        assert!(server.get("headersHelper").is_none());
    }
    write(
        &configs,
        Client::Codex,
        "[mcp_servers.t3bruny]\nbearer_token_env_var = \"OLD\"\n\n[mcp_servers.t3bruny.http_headers]\nX-Mine = \"1\" # mine\n",
    );
    let text = register(&configs, Client::Codex);
    assert!(text.contains("X-Mine = \"1\" # mine\nAuthorization = \"Bearer mcp-secret\"\n"));
    assert!(!text.contains("bearer_token_env_var"), "{text}");
}

#[test]
fn a_broken_config_is_reported_without_the_token() {
    let (_root, configs) = configs();
    write(
        &configs,
        Client::Codex,
        &format!("[mcp_servers.t3bruny]\n{HEADERS} oops\n"),
    );

    let error = configs.status(URL)[1].error.clone().unwrap();

    assert!(
        error.contains("not valid TOML") && !error.contains(TOKEN),
        "{error}"
    );
}

#[test]
fn a_config_that_cannot_be_read_is_left_alone() {
    let (_root, configs) = configs();
    for (client, text) in [
        (Client::ClaudeCode, "{ not json"),
        (Client::ClaudeCode, "[1]"),
        (Client::ClaudeCode, r#"{"mcpServers":[]}"#),
        (Client::Codex, "[not toml"),
        (Client::Codex, "mcp_servers = 3\n"),
        (Client::Antigravity, "{ // comment\n}"),
    ] {
        write(&configs, client, text);
        assert!(configs.register(client, URL).is_err(), "{text}");
        assert_eq!(read(&configs, client), text);
    }
    let statuses = configs.status(URL);
    assert!(statuses[1].error.is_none());
    assert!(
        statuses[2]
            .error
            .as_ref()
            .unwrap()
            .contains("not valid JSON")
    );
}

#[test]
fn hides_the_token_from_other_users_and_writes_through_symlinks() {
    use std::os::unix::fs::PermissionsExt;
    let (root, configs) = configs();
    let real = root.path().join("dotfiles.toml");
    fs::write(&real, "model = \"x\"\n").unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
    let link = configs.path(Client::Codex);
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    // Left by a registration that was cut short.
    let left = root.path().join("dotfiles.toml.t3bruny.tmp");
    fs::write(&left, "").unwrap();
    fs::set_permissions(&left, fs::Permissions::from_mode(0o644)).unwrap();

    register(&configs, Client::Codex);
    register(&configs, Client::ClaudeCode);

    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(fs::read_to_string(&real).unwrap().contains(URL));
    let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(real), 0o600);
    assert_eq!(mode(configs.path(Client::ClaudeCode)), 0o600);
}

#[tokio::test]
async fn reads_metrics_without_waking_a_machine() {
    let desktop = Desktop::new().await;
    desktop.machines(&[
        ("vm-1", "calm-otter", "running"),
        ("vm-2", "idle-yak", "stopped"),
    ]);
    desktop.bruny.on(
        "/v1/vms/vm-1/metrics",
        200,
        json!({ "cpu": [{ "timestamp": "2026-12-24T08:00:00Z", "value": 12.5 }] }),
    );
    let (_server, address) = desktop.serve().await;
    let of = |machine: &str| json!({ "vm_id_or_name": machine });

    for _ in 0..2 {
        let metrics = answer(address, "get_metrics", of("calm-otter")).await;
        assert_eq!(metrics["metrics"]["cpu"][0]["value"], 12.5);
        assert_eq!(metrics["powerState"], "running");
    }
    // The second answer was still fresh.
    assert_eq!(desktop.bruny.count("GET /v1/vms/vm-1/metrics"), 1);

    let (text, failed) = call(address, "get_metrics", of("idle-yak")).await;
    assert!(failed && text.contains("not running"), "{text}");

    desktop.machines(&[("vm-1", "calm-otter", "stopped")]);
    desktop.app.refresh_fleet().await;
    let metrics = answer(address, "get_metrics", of("vm-1")).await;
    assert_eq!(metrics["powerState"], "paused");
    assert_eq!(metrics["metrics"]["cpu"][0]["value"], 12.5);

    assert_eq!(desktop.bruny.count("GET /v1/vms/vm-1/metrics"), 1);
    assert_eq!(desktop.bruny.count("GET /v1/vms/vm-2/metrics"), 0);
    let requests = desktop.bruny.requests();
    assert!(
        requests.iter().all(|r| r.starts_with("GET ")),
        "{requests:?}"
    );
}

#[tokio::test]
async fn creates_a_machine() {
    let desktop = Desktop::new().await;
    desktop.machines(&[]);
    desktop.cli(r#"echo '{"id":"vm-new","name":"fresh"}'"#);
    let (_server, address) = desktop.serve().await;

    let new = json!({
        "region": "kul1", "plan": "medium-8g", "image": "debian-13-desktop",
        "name": "fresh", "starter": "laravel",
    });
    let machine = answer(address, "create_machine", new).await;

    assert_eq!(machine, json!({ "id": "vm-new", "name": "fresh" }));
    assert_eq!(
        desktop.cli_log(),
        [
            "create --starter laravel --no-wait --json --region kul1 --size medium-8g \
          --image debian-13-desktop fresh"
        ]
    );
    let (text, failed) = call(address, "create_machine", json!({ "region": "kul1" })).await;
    assert!(failed && text.contains("invalid arguments"), "{text}");
    assert_eq!(desktop.cli_log().len(), 1);
}

#[tokio::test]
async fn takes_a_snapshot_and_forks_it() {
    let desktop = Desktop::new().await;
    desktop.machines(&[("vm-1", "calm-otter", "running")]);
    desktop
        .bruny
        .on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "running"));
    desktop.cli(
        r#"case "$1" in
  snapshot) echo '{"id":"snap-1","name":"dev-golden"}' ;;
  fork) printf '%s\n' 'copy-1 is running (4s).' 'copy-2 is running (4s).' \
    '[{"id":"vm-2","name":"copy-1"},{"id":"vm-3","name":"copy-2"}]' ;;
esac"#,
    );
    let (_server, address) = desktop.serve().await;

    let taken = json!({
        "vm_id_or_name": "calm-otter", "name": "dev-golden", "description": "clean",
    });
    let snapshot = answer(address, "create_snapshot", taken).await;
    assert_eq!(snapshot["id"], "snap-1");

    let fork = json!({ "snapshot": "dev-golden", "name": "copy", "count": 2 });
    let machines = answer(address, "fork_snapshot", fork).await;
    assert_eq!(machines[1], json!({ "id": "vm-3", "name": "copy-2" }));
    // Still to be given identities of their own.
    desktop.app.store.read(|state| {
        assert!(state.pending_forks.contains("vm-2") && state.pending_forks.contains("vm-3"));
    });
    assert_eq!(
        desktop.cli_log(),
        [
            "snapshot create calm-otter --json --name dev-golden --description clean",
            "fork dev-golden --snapshot --count 2 --json --name copy",
        ]
    );

    let unnamed = json!({ "vm_id_or_name": "calm-otter" });
    let (text, failed) = call(address, "create_snapshot", unnamed).await;
    assert!(failed && text.contains("`name` is required"), "{text}");
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn manages_token_protected_port_links_and_keeps_tokens_out_of_logs() {
    // The test's runtime has one thread, so this sees what the server and its tools log.
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    // With only one subscriber registered, `tracing` lets a test on another thread, which has
    // none, switch a log line off for this one too.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new());

    let desktop = Desktop::new().await;
    desktop.machines(&[("vm-1", "calm-otter", "running")]);
    desktop.cli(
        r#"link='{"id":"lnk-1","port":3000,"url":"https://a.bruny.link?_token=tok_secret","public":false}'
case "$2" in
  list) echo "[$link]" ;;
  rm) ;;
  rename) echo "$link" ;;
  calm-otter)
    case "$3" in
      3000) echo "$link" ;;
      4000) echo "not json https://a.bruny.link?_token=tok_secret" ;;
      *) echo "failed https://a.bruny.link?_token=tok_secret" >&2; exit 1 ;;
    esac ;;
esac"#,
    );
    let (_server, address) = desktop.serve().await;
    let links = |action: &str, more: Value| {
        let mut arguments = json!({ "action": action, "vm_id_or_name": "calm-otter" });
        let more = more.as_object().unwrap().clone();
        arguments.as_object_mut().unwrap().extend(more);
        arguments
    };

    for arguments in [
        links("public", json!({ "port": 3000 })),
        links("create", json!({ "port": 3000, "public": true })),
        links(
            "rename",
            json!({ "port": 3000, "name": "abc", "public": "true" }),
        ),
    ] {
        let (text, failed) = call(address, "manage_port_links", arguments).await;
        assert!(failed && text.contains("cannot be made public"), "{text}");
    }
    for arguments in [
        links("protect", json!({ "port": 3000 })),
        links("rename", json!({ "port": 3000, "name": "--public" })),
    ] {
        assert!(call(address, "manage_port_links", arguments).await.1);
    }
    assert_eq!(desktop.cli_log(), Vec::<String>::new());

    let url = "https://a.bruny.link?_token=tok_secret";
    let listed = answer(address, "manage_port_links", links("list", json!({}))).await;
    assert_eq!(listed[0]["url"], url);
    let new = links("create", json!({ "port": 3000 }));
    let created = answer(address, "manage_port_links", new).await;
    assert_eq!(created["url"], url);
    let renamed = links("rename", json!({ "port": "lnk-1", "name": "preview" }));
    answer(address, "manage_port_links", renamed).await;
    let gone = links("delete", json!({ "port": 3000 }));
    let (text, failed) = call(address, "manage_port_links", gone).await;
    assert!(!failed, "{text}");
    assert_eq!(
        desktop.cli_log(),
        [
            "host list calm-otter --json",
            "host calm-otter 3000 --json",
            "host list calm-otter --json",
            "host rename calm-otter 3000 preview --json",
            "host rm calm-otter 3000",
        ]
    );

    for port in [4000, 5000] {
        let new = links("create", json!({ "port": port }));
        let (text, failed) = call(address, "manage_port_links", new).await;
        assert!(failed && !text.contains("tok_secret"), "{text}");
    }
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("the MCP tool manage_port_links failed"),
        "{logs}"
    );
    assert!(logs.contains("_token=[REDACTED]"), "{logs}");
    assert!(!logs.contains("tok_secret"), "{logs}");
}

#[tokio::test]
async fn leaves_the_local_lock_fallback_to_the_user() {
    let desktop = Desktop::new().await;
    desktop.machines(&[("vm-1", "worker-02", "running")]);
    desktop.enable_pool("lock-host");
    fake_executable(
        &desktop.root.path().join("path/ssh"),
        "echo 'Warning: something' >&2; echo 'Host key verification failed.' >&2; exit 255",
    );
    let (_server, address) = desktop.serve().await;

    let status = answer(address, "pool_status", json!({})).await;
    assert_eq!(status["source"], "local");
    assert_eq!(status["usingFallback"], true);
    assert_eq!(status["fallbackReason"], "Host key verification failed.");
    assert_eq!(
        status["workers"][0],
        json!({ "name": "worker-02", "configured": true, "lease": null })
    );

    let why = needs_the_user(address, "pool_acquire", json!({ "burst": true })).await;
    assert!(why.contains("unreachable"), "{why}");
    assert!(why.contains("Host key verification failed."), "{why}");
    assert!(!desktop.leased("worker-02").await);

    desktop.lease("worker-02", "someone").await;
    let worker = json!({ "worker": "worker-02" });
    needs_the_user(address, "pool_release", worker).await;
    assert!(desktop.leased("worker-02").await);
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-1/actions"), 0);
}

#[tokio::test]
async fn acquires_and_releases_a_worker() {
    let desktop = Desktop::new().await;
    desktop.machines(&[("vm-1", "worker-02", "running")]);
    desktop.actionable("vm-1", "worker-02", "running", "stopped");
    desktop.enable_pool("");
    let (_server, address) = desktop.serve().await;

    let taken = answer(address, "pool_acquire", json!({ "label": "agent" })).await;
    assert_eq!(taken, json!({ "kind": "acquired", "worker": "worker-02" }));
    let status = answer(address, "pool_status", json!({})).await;
    assert_eq!(status["workers"][0]["lease"]["label"], "agent");

    let worker = json!({ "worker": "worker-02" });
    let done = answer(address, "pool_release", worker).await;
    assert_eq!(done, json!({ "kind": "released", "worker": "worker-02" }));
    assert!(!desktop.leased("worker-02").await);
}

#[tokio::test]
async fn releases_by_id_but_never_a_machine_that_does_not_exist() {
    let desktop = Desktop::new().await;
    desktop.machines(&[("vm-1", "worker-02", "running")]);
    desktop.actionable("vm-1", "worker-02", "running", "stopped");
    desktop.enable_pool("");
    let (_server, address) = desktop.serve().await;
    answer(address, "pool_acquire", json!({})).await;

    for wrong in ["worker-2", "vm-9"] {
        let (text, failed) = call(address, "pool_release", json!({ "worker": wrong })).await;
        assert!(
            failed && text.contains("There is no Machine named"),
            "{text}"
        );
    }
    assert!(desktop.leased("worker-02").await);
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-1/actions"), 0);

    let done = answer(address, "pool_release", json!({ "worker": "vm-1" })).await;
    assert_eq!(done, json!({ "kind": "released", "worker": "worker-02" }));
    assert!(!desktop.leased("worker-02").await);
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-1/actions"), 1);

    // A Machine that is gone leaves its Lease, which its name still clears.
    let owner = desktop.app.pool_owner().unwrap();
    desktop.lease("worker-09", &owner).await;
    let done = answer(address, "pool_release", json!({ "worker": "worker-09" })).await;
    assert_eq!(done["kind"], "released");
    assert!(!desktop.leased("worker-09").await);
}

#[tokio::test]
async fn deletes_only_a_burst_fork_this_install_tracked_and_owns() {
    let desktop = Desktop::new().await;
    let names = ["burst-mine", "burst-manual", "burst-theirs"];
    let machines = names.map(|name| (format!("vm-{name}"), name));
    let listed = machines
        .each_ref()
        .map(|(id, name)| (id.as_str(), *name, "running"));
    desktop.machines(&listed);
    for (id, name) in &machines {
        let path = format!("/v1/vms/{id}");
        desktop.bruny.on(&path, 200, vm(id, name, "running"));
    }
    desktop.enable_pool("");
    let owner = desktop.app.pool_owner().unwrap();
    desktop
        .app
        .store
        .update(|state| {
            for name in ["burst-mine", "burst-theirs"] {
                let tracked = TrackedBurst {
                    vm_name: name.into(),
                    vm_id: format!("vm-{name}"),
                    owner: owner.clone(),
                    created_at: DateTime::UNIX_EPOCH,
                };
                state.tracked_bursts.insert(name.into(), tracked);
            }
            Ok(())
        })
        .unwrap();
    desktop.lease("burst-mine", &owner).await;
    desktop.lease("burst-manual", &owner).await;
    desktop.lease("burst-theirs", "someone-else").await;
    let (_server, address) = desktop.serve().await;

    for name in ["burst-manual", "burst-theirs"] {
        let why = needs_the_user(address, "pool_release", json!({ "worker": name })).await;
        assert!(why.contains(name), "{why}");
        assert_eq!(desktop.bruny.count(&format!("DELETE /v1/vms/vm-{name}")), 0);
        assert!(desktop.leased(name).await);
    }
    let mine = json!({ "worker": "burst-mine" });
    let done = answer(address, "pool_release", mine).await;
    assert_eq!(done["kind"], "released");
    assert_eq!(desktop.bruny.count("DELETE /v1/vms/vm-burst-mine"), 1);
    assert!(!desktop.leased("burst-mine").await);
}
