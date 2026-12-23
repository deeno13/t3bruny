use crate::support::{KEY, MockBruny, page, vm};
use async_trait::async_trait;
use chrono::DateTime;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use t3bruny_lib::app::{App, AuthState};
use t3bruny_lib::bruny::AuthEnv;
use t3bruny_lib::clock::SystemClock;
use t3bruny_lib::contracts::{LeaseCheck, LeaseGuard};
use t3bruny_lib::mcp::clients::{Client, ClientConfigs};
use t3bruny_lib::mcp::tools::Tool;
use t3bruny_lib::mcp::{DEFAULT_PORT, McpServer, endpoint};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::store::Settings;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
    _root: tempfile::TempDir,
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
        crate::support::fake_cli(&root.path().join("bin"), "exit 0");
        let app = App::new(
            paths,
            AuthEnv::default(),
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
        Self {
            bruny,
            _root: root,
            app,
        }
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
async fn call(address: SocketAddr, name: &str, arguments: Value) -> (String, bool) {
    let params = json!({ "name": name, "arguments": arguments });
    let result = rpc(address, "tools/call", params).await["result"].clone();
    (
        result["content"][0]["text"].as_str().unwrap().to_owned(),
        result["isError"].as_bool().unwrap(),
    )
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

#[tokio::test]
async fn only_the_safe_tools_exist() {
    let desktop = Desktop::new().await;
    desktop.machines(&[("vm-1", "calm-otter", "running")]);
    let (_server, address) = desktop.serve().await;

    let tools = rpc(address, "tools/list", json!({})).await["result"]["tools"].clone();
    let names: Vec<&str> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["list_machines", "wake_machine", "pause_machine"]);
    for name in EXCLUDED {
        let params = json!({ "name": name, "arguments": { "machine": "calm-otter" } });
        let answer = rpc(address, "tools/call", params).await;
        assert_eq!(answer["error"]["code"], -32602, "{name}");
        assert!(rpc(address, name, json!({})).await["error"]["code"] == -32601);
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
    assert_eq!(desktop.bruny.requests(), ["GET /v1/vms"]);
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
    let slow = Tool {
        name: "slow",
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
    let server = McpServer::with_tools(desktop.app.clone(), vec![slow], Duration::from_millis(1));
    let address = server.start().await.unwrap();

    let (text, failed) = call(address, "slow", json!({})).await;

    assert!(!failed && text.starts_with("Still running"), "{text}");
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
    assert_eq!(server.status().await.port, first.port());

    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let status = server.set_port(port).await.unwrap();
    assert_eq!(status.endpoint, endpoint(port));
    assert_eq!(desktop.app.settings().mcp_port, port);
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    assert_eq!(rpc(address, "ping", json!({})).await["result"], json!({}));
    let gone = || std::net::TcpStream::connect(first).is_err();
    crate::support::until("the old port to close", gone).await;
    // The same port again is no conflict with itself.
    server.set_port(port).await.unwrap();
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

    let status = server.status().await;
    assert_eq!(status.port, port);
    assert!(status.error.unwrap().contains("could not listen"));
}

#[test]
fn settings_saved_before_the_server_get_its_default_port() {
    let settings: Settings = serde_json::from_value(json!({ "launchAtLogin": true })).unwrap();
    assert_eq!(settings.mcp_port, DEFAULT_PORT);
}

fn configs() -> (tempfile::TempDir, ClientConfigs) {
    let root = tempfile::tempdir().unwrap();
    let configs = ClientConfigs::new(&AppPaths::under(root.path()));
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
            "t3bruny": { "type": "http", "url": URL, "timeout": 5 }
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
    assert!(text.contains(&format!("[mcp_servers.t3bruny]\nurl = \"{URL}\"")));

    // Another port, and an entry that used to start a command.
    write(
        &configs,
        Client::Codex,
        "[mcp_servers.t3bruny]\ncommand = \"old\"\nargs = []\ntool_timeout_sec = 90\n",
    );
    let text = register(&configs, Client::Codex);
    assert_eq!(
        text,
        format!("[mcp_servers.t3bruny]\ntool_timeout_sec = 90\nurl = \"{URL}\"\n")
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
        json!({ "cua-driver": other, "t3bruny": { "serverUrl": URL } })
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
fn keeps_permissions_and_writes_through_symlinks() {
    use std::os::unix::fs::PermissionsExt;
    let (root, configs) = configs();
    let real = root.path().join("dotfiles.toml");
    fs::write(&real, "model = \"x\"\n").unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
    let link = configs.path(Client::Codex);
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();

    register(&configs, Client::Codex);
    register(&configs, Client::ClaudeCode);

    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(fs::read_to_string(&real).unwrap().contains(URL));
    let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(real), 0o640);
    assert_eq!(mode(configs.path(Client::ClaudeCode)), 0o600);
}
