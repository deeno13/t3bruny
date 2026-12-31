//! Integration tests for Git-backed Add Project (`src-tauri/src/projects.rs`):
//! real local Git repositories, fake Transport, and an in-process fake upstream T3 Effect-RPC
//! WebSocket server verifying `projectClone.start`, `subscribeProjectClones`, and `projects.writeFile`.

use crate::connect::tcp_forward_ssh_script;
use crate::provision::{DESKTOP, Desktop, NoTerminal, OLD};
use crate::proxy_cache::A_LOOK;
use crate::support::{KEY, MockBruny, fake_cli, fake_executable, until, vm};
use async_trait::async_trait;
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::DateTime;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::app::App;
use t3bruny_lib::bruny::AuthEnv;
use t3bruny_lib::clock::FakeClock;
use t3bruny_lib::contracts::{NoPoolLeaseGuard, Transport, TransportError, TunnelEndpoint};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::projects::{ProjectError, inspect_local_repo};
use tokio::sync::Semaphore;

const UPSTREAM_TOKEN: &str = "upstream-secret-token";
const VM_ID: &str = "vm-proj-1";
const VM_NAME: &str = "calm-otter";

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("git must run");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_repo(root: &Path, name: &str) -> std::path::PathBuf {
    let repo = root.join(name);
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("README.md"), "# hello\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "initial"]);
    repo
}

/// Creates a local repo whose `origin` points to a real bare remote AND whose `origin/main` ref
/// exists, then optionally rewrites `origin` to a credentialed or SSH URL (purely local, no network).
fn pushed_repo(root: &Path, name: &str, display_origin: &str) -> std::path::PathBuf {
    let bare = root.join(format!("{name}.git"));
    fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);

    let repo = init_repo(root, name);
    git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&repo, &["push", "-u", "origin", "main"]);
    git(&repo, &["remote", "set-url", "origin", display_origin]);
    repo
}

#[derive(Clone)]
struct FakeUpstream {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    active_project_id: Arc<Mutex<String>>,
    clone_outcome: Arc<Mutex<Value>>,
    refuses_switch: Arc<Mutex<bool>>,
    token: Arc<Mutex<String>>,
    /// Closed, a clone does not end.
    finish: Arc<Semaphore>,
}

impl FakeUpstream {
    fn new_done() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            active_project_id: Arc::new(Mutex::new(String::new())),
            clone_outcome: Arc::new(Mutex::new(json!({ "phase": "done" }))),
            refuses_switch: Arc::default(),
            token: Arc::new(Mutex::new(UPSTREAM_TOKEN.into())),
            finish: Arc::new(Semaphore::new(1)),
        }
    }

    fn new_failed(error: &str) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            active_project_id: Arc::new(Mutex::new(String::new())),
            clone_outcome: Arc::new(Mutex::new(json!({
                "phase": "failed",
                "error": error,
            }))),
            refuses_switch: Arc::default(),
            token: Arc::new(Mutex::new(UPSTREAM_TOKEN.into())),
            finish: Arc::new(Semaphore::new(1)),
        }
    }

    async fn start(&self) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = Router::new()
            .route("/ws", get(ws_handler))
            .fallback(async || StatusCode::NOT_FOUND)
            .with_state(self.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        port
    }

    fn calls_for(&self, tag: &str) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == tag)
            .map(|(_, p)| p.clone())
            .collect()
    }
}

async fn ws_handler(
    State(upstream): State<FakeUpstream>,
    upgrade: WebSocketUpgrade,
    req: Request,
) -> Response {
    let auth = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok());
    if auth != Some(&format!("Bearer {}", upstream.token.lock().unwrap())) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    upgrade.on_upgrade(move |socket| handle_rpc(upstream, socket))
}

async fn handle_rpc(upstream: FakeUpstream, mut socket: WebSocket) {
    while let Some(Ok(Message::Text(text))) = socket.next().await {
        let Ok(msg) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if msg["_tag"] != "Request" {
            continue;
        }
        let req_id = msg["id"].clone();
        let tag = msg["tag"].as_str().unwrap_or_default().to_owned();
        let payload = msg["payload"].clone();
        upstream
            .calls
            .lock()
            .unwrap()
            .push((tag.clone(), payload.clone()));

        match tag.as_str() {
            "projectClone.start" => {
                let project_id = payload["projectId"].as_str().unwrap_or_default().to_owned();
                *upstream.active_project_id.lock().unwrap() = project_id.clone();
                let cwd = payload["destinationPath"].as_str().unwrap_or("~/work/repo");
                let reply = json!({
                    "_tag": "Exit",
                    "requestId": req_id,
                    "exit": {
                        "_tag": "Success",
                        "value": {
                            "projectId": project_id,
                            "cwd": cwd,
                        }
                    }
                });
                let _ = socket.send(Message::Text(reply.to_string().into())).await;
            }
            "subscribeProjectClones" => {
                let _finish = upstream.finish.acquire().await.unwrap();
                let active_project_id = upstream.active_project_id.lock().unwrap().clone();
                let mut outcome = upstream.clone_outcome.lock().unwrap().clone();
                outcome["projectId"] = json!(active_project_id);
                let chunk = json!({
                    "_tag": "Chunk",
                    "requestId": req_id,
                    "values": [
                        [
                            {
                                "projectId": active_project_id,
                                "phase": "running",
                                "stage": "receiving",
                                "percent": 50
                            }
                        ],
                        [outcome]
                    ]
                });
                let _ = socket.send(Message::Text(chunk.to_string().into())).await;
            }
            "vcs.switchRef" | "projects.writeFile" => {
                let refused = *upstream.refuses_switch.lock().unwrap() && tag == "vcs.switchRef";
                let exit = if refused {
                    json!({"_tag": "Failure", "cause": [{"error": {"message": "no such ref"}}]})
                } else {
                    json!({"_tag": "Success", "value": {}})
                };
                let reply = json!({
                    "_tag": "Exit",
                    "requestId": req_id,
                    "exit": exit
                });
                let _ = socket.send(Message::Text(reply.to_string().into())).await;
            }
            _ => {
                let reply = json!({
                    "_tag": "Exit",
                    "requestId": req_id,
                    "exit": {
                        "_tag": "Failure",
                        "cause": [{ "error": { "message": format!("unexpected tag {tag}") } }]
                    }
                });
                let _ = socket.send(Message::Text(reply.to_string().into())).await;
            }
        }
    }
}

struct FakeTransport {
    endpoint: TunnelEndpoint,
}

#[async_trait]
impl Transport for FakeTransport {
    async fn ensure_tunnel(&self, _vm_id: &str) -> Result<TunnelEndpoint, TransportError> {
        Ok(self.endpoint)
    }

    async fn close_tunnel(&self, _vm_id: &str) {}

    fn tunnel_endpoint(&self, _vm_id: &str) -> Option<TunnelEndpoint> {
        Some(self.endpoint)
    }
}

async fn setup_app(
    bruny: &MockBruny,
    status: &str,
    register_managed: bool,
    port: u16,
) -> (tempfile::TempDir, Arc<App>) {
    let (root, app, _) = app_of(bruny, status, register_managed);
    app.lifecycle.set_transport(Arc::new(FakeTransport {
        endpoint: TunnelEndpoint { port },
    }));
    (root, app)
}

fn app_of(
    bruny: &MockBruny,
    status: &str,
    register_managed: bool,
) -> (tempfile::TempDir, Arc<App>, Arc<FakeClock>) {
    let root = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(root.path());
    fs::create_dir_all(paths.bruny_cli_config().parent().unwrap()).unwrap();
    fs::write(
        paths.bruny_cli_config(),
        json!({ "url": bruny.url, "api_key": KEY }).to_string(),
    )
    .unwrap();
    fake_cli(&root.path().join("bin"), "exit 0");

    let clock = FakeClock::new(DateTime::UNIX_EPOCH);
    let app = App::new(
        paths,
        AuthEnv::default(),
        clock.clone(),
        Arc::new(NoPoolLeaseGuard),
        Box::new(|_, _| {}),
    )
    .unwrap();

    bruny.on(&format!("/v1/vms/{VM_ID}"), 200, vm(VM_ID, VM_NAME, status));

    if register_managed {
        app.store.add_machine(VM_ID, VM_NAME).unwrap();
        app.store
            .update(|state| {
                state.machines.get_mut(VM_ID).unwrap().proxy.upstream_token =
                    Some(UPSTREAM_TOKEN.into());
                Ok(())
            })
            .unwrap();
    }

    (root, app, clock)
}

#[tokio::test]
async fn inspect_reports_error_for_unpushed_branch_and_missing_origin() {
    let root = tempfile::tempdir().unwrap();
    let repo = init_repo(root.path(), "no-origin");
    let err = inspect_local_repo(&repo).await.unwrap_err();
    assert!(matches!(err, ProjectError::MissingOrigin), "got {err:?}");

    let bare = root.path().join("remote.git");
    fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);
    git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&repo, &["push", "-u", "origin", "main"]);
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/org/no-origin.git",
        ],
    );
    // Git makes it track `origin/main`, which does not push it.
    git(&repo, &["checkout", "-b", "feat/unpushed", "origin/main"]);
    fs::write(repo.join("file.txt"), "local only\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "local commit"]);

    let err = inspect_local_repo(&repo).await.unwrap_err();
    match err {
        ProjectError::UnpushedBranch { ref branch } => assert_eq!(branch, "feat/unpushed"),
        other => panic!("expected UnpushedBranch, got {other:?}"),
    }
    assert!(err.to_string().contains("git push -u origin feat/unpushed"));
}

#[tokio::test]
async fn inspect_sanitizes_credentials_and_normalizes_ssh_origin() {
    let root = tempfile::tempdir().unwrap();
    let repo = pushed_repo(
        root.path(),
        "demo-app",
        "https://alice:ghp_super_secret@github.com/org/demo-app.git",
    );
    fs::write(repo.join(".env"), "PORT=3000\n").unwrap();
    fs::write(repo.join(".env.local"), "DEBUG=1\n").unwrap();

    let info = inspect_local_repo(&repo).await.unwrap();
    assert_eq!(info.project_name, "demo-app");
    assert_eq!(info.remote_url, "https://github.com/org/demo-app.git");
    assert!(!info.remote_url.contains("ghp_super_secret"));
    assert_eq!(info.branch, "main");
    assert!(info.pushed);
    assert_eq!(info.unpushed_commits, 0);
    assert_eq!(info.destination_path, "~/work/demo-app");
    assert_eq!(info.env_files, vec![".env", ".env.local"]);

    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "ssh://git@gitlab.com:2222/org/demo-app.git",
        ],
    );
    let ssh_info = inspect_local_repo(&repo).await.unwrap();
    assert_eq!(ssh_info.remote_url, "https://gitlab.com/org/demo-app.git");
}

#[tokio::test]
async fn commits_that_were_not_pushed_are_counted_and_do_not_stop_the_clone() {
    let bruny = MockBruny::start().await;
    let upstream = FakeUpstream::new_done();
    let port = upstream.start().await;
    let (root, app) = setup_app(&bruny, "running", true, port).await;
    let repo = pushed_repo(root.path(), "ahead", "git@github.com:org/ahead.git");
    for n in ["1", "2"] {
        git(&repo, &["commit", "--allow-empty", "-m", n]);
    }
    assert_eq!(inspect_local_repo(&repo).await.unwrap().unpushed_commits, 2);
    let added = app.add_project(VM_ID, &repo, false).await.unwrap();
    assert_eq!(added.unpushed_commits, 2);
}

#[tokio::test]
async fn only_a_folder_without_git_is_called_that() {
    let root = tempfile::tempdir().unwrap();
    let plain = root.path().join("plain");
    fs::create_dir(&plain).unwrap();
    let err = inspect_local_repo(&plain).await.unwrap_err();
    assert!(matches!(err, ProjectError::NotGitRepo(_)), "got {err:?}");

    let broken = init_repo(root.path(), "broken");
    fs::write(broken.join(".git/config"), "[core\n").unwrap();
    let err = inspect_local_repo(&broken).await.unwrap_err();
    assert!(matches!(err, ProjectError::Git(_)), "got {err:?}");
    let text = err.to_string();
    assert!(
        text.starts_with("Git could not read this folder: fatal: bad config line"),
        "{text}"
    );
}

/// An app that reaches `upstream` as it does a Machine, with the Machine's proxy up.
async fn proxied(upstream: &FakeUpstream) -> (tempfile::TempDir, Arc<App>, Arc<FakeClock>) {
    let port = upstream.start().await;
    let bruny = MockBruny::start().await;
    let (root, app, clock) = app_of(&bruny, "running", true);
    let ssh = root.path().join("ssh");
    fake_executable(&ssh, &tcp_forward_ssh_script(port));
    app.transport.set_ssh_program(ssh);
    app.store
        .update(|state| {
            state.machines.get_mut(VM_ID).unwrap().local_port = 0;
            Ok(())
        })
        .unwrap();
    app.proxies.start(VM_ID).await.unwrap();
    (root, app, clock)
}

#[tokio::test]
async fn the_tunnel_of_a_clone_outlasts_the_idle_teardown() {
    let upstream = FakeUpstream::new_done();
    let (root, app, clock) = proxied(&upstream).await;
    let repo = pushed_repo(root.path(), "large", "git@github.com:org/large.git");
    let closed = upstream.finish.acquire().await.unwrap();
    let adding = tokio::spawn({
        let app = app.clone();
        async move { app.add_project(VM_ID, &repo, false).await }
    });
    until("the clone to start", || {
        !upstream.calls_for("subscribeProjectClones").is_empty()
    })
    .await;

    // T3 Code connects while it goes on, and is then left alone.
    let machine = app.proxies.machine(VM_ID).unwrap();
    machine.server(true).await.unwrap();
    clock.advance(Duration::from_secs(600));
    tokio::time::sleep(A_LOOK).await;
    assert!(app.transport.tunnel_endpoint(VM_ID).is_some());

    drop(closed);
    adding.await.unwrap().unwrap();
    assert!(
        app.transport.tunnel_endpoint(VM_ID).is_some(),
        "T3 Code uses it"
    );
    tokio::time::sleep(A_LOOK).await;
    clock.advance(Duration::from_secs(600));
    until("the teardown", || {
        app.transport.tunnel_endpoint(VM_ID).is_none()
    })
    .await;
}

#[tokio::test]
async fn add_project_closes_a_tunnel_nothing_else_uses() {
    for (upstream, works) in [
        (FakeUpstream::new_done(), true),
        (FakeUpstream::new_failed("no space left"), false),
    ] {
        let (root, app, _) = proxied(&upstream).await;
        let repo = pushed_repo(root.path(), "small", "git@github.com:org/small.git");
        let added = app.add_project(VM_ID, &repo, false).await;
        assert_eq!(added.is_ok(), works, "{added:?}");
        assert_eq!(upstream.calls_for("subscribeProjectClones").len(), 1);
        assert_eq!(app.transport.tunnel_endpoint(VM_ID), None);
    }
}

#[tokio::test]
async fn add_project_uses_the_token_that_waking_a_restored_machine_renews() {
    let desktop = Desktop::new().await;
    desktop.with_t3("vm-1", VM_NAME, DESKTOP, "env-1");
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    // As a restore leaves it.
    desktop
        .app
        .store
        .update(|state| {
            let record = state.machines.get_mut("vm-1").unwrap();
            record.t3_server_version = None;
            record.upstream_token = None;
            Ok(())
        })
        .unwrap();
    desktop.bruny.on("/v1/vms/vm-1/actions", 200, json!({}));
    let paused = vm("vm-1", VM_NAME, "stopped");
    desktop.bruny.then("/v1/vms/vm-1", 200, paused);
    let upstream = FakeUpstream::new_done();
    *upstream.token.lock().unwrap() = "token-2".into();
    let port = upstream.start().await;
    desktop.app.lifecycle.set_transport(Arc::new(FakeTransport {
        endpoint: TunnelEndpoint { port },
    }));

    let root = tempfile::tempdir().unwrap();
    let repo = pushed_repo(root.path(), "public", "git@github.com:org/public.git");
    desktop.app.add_project("vm-1", &repo, false).await.unwrap();
    assert_eq!(desktop.token("vm-1"), "token-2");
}

#[tokio::test]
async fn add_project_waits_for_an_update_that_goes_on_in_the_background() {
    let desktop = Desktop::new().await;
    desktop.set_version(OLD);
    let machine = desktop.with_t3("vm-1", VM_NAME, OLD, "env-1");
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    // A restore, and a newer T3 Code Desktop.
    desktop
        .app
        .store
        .update(|state| {
            let record = state.machines.get_mut("vm-1").unwrap();
            record.t3_server_version = None;
            record.upstream_token = None;
            Ok(())
        })
        .unwrap();
    desktop.set_version(DESKTOP);
    machine.hold_downloads();
    desktop.app.launchers.set_runner(Arc::new(NoTerminal));
    desktop.bruny.on("/v1/vms/vm-1/actions", 200, json!({}));
    let paused = vm("vm-1", VM_NAME, "stopped");
    desktop.bruny.then("/v1/vms/vm-1", 200, paused);
    let upstream = FakeUpstream::new_done();
    *upstream.token.lock().unwrap() = "token-2".into();
    let port = upstream.start().await;
    desktop.app.lifecycle.set_transport(Arc::new(FakeTransport {
        endpoint: TunnelEndpoint { port },
    }));
    let root = tempfile::tempdir().unwrap();
    let repo = pushed_repo(root.path(), "public", "git@github.com:org/public.git");

    desktop.app.launch_bruny_desktop("vm-1").await.unwrap();
    until("the update to start", || {
        let told = desktop.told.lock().unwrap();
        told.last().unwrap()["machines"][0]["step"] == "installing"
    })
    .await;
    let adding = tokio::spawn({
        let app = desktop.app.clone();
        async move { app.add_project("vm-1", &repo, false).await }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!adding.is_finished());

    machine.write("go", "");
    adding.await.unwrap().unwrap();
    let version = desktop.record("vm-1").t3_server_version;
    assert_eq!(version.as_deref(), Some(DESKTOP));
}

#[tokio::test]
async fn add_project_does_not_wait_for_an_update_that_was_cut_off() {
    let desktop = Desktop::new().await;
    desktop.set_version(OLD);
    let machine = desktop.with_t3("vm-1", VM_NAME, OLD, "env-1");
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    desktop.set_version(DESKTOP);
    machine.hold_downloads();
    desktop.bruny.on("/v1/vms/vm-1/actions", 200, json!({}));
    let upstream = FakeUpstream::new_done();
    *upstream.token.lock().unwrap() = desktop.token("vm-1");
    let port = upstream.start().await;
    desktop.app.lifecycle.set_transport(Arc::new(FakeTransport {
        endpoint: TunnelEndpoint { port },
    }));
    let root = tempfile::tempdir().unwrap();
    let repo = pushed_repo(root.path(), "public", "git@github.com:org/public.git");
    let told = || desktop.told.lock().unwrap().last().unwrap()["machines"][0].clone();

    // As the proxy's wake is when T3 Code closes the connection that asked for it.
    let waking = tokio::spawn({
        let app = desktop.app.clone();
        async move { app.wake_machine("vm-1").await }
    });
    until("the update to start", || told()["step"] == "installing").await;
    waking.abort();
    assert!(waking.await.unwrap_err().is_cancelled());
    machine.write("go", "");

    let adding = desktop.app.add_project("vm-1", &repo, false);
    let added = tokio::time::timeout(Duration::from_secs(20), adding).await;
    added.expect("nothing is under way").unwrap();
    assert!(told()["error"].is_string(), "{}", told());
}

#[tokio::test]
async fn add_project_clones_and_writes_scrubbed_env_without_mutating_local_file() {
    let bruny = MockBruny::start().await;
    let upstream = FakeUpstream::new_done();
    let port = upstream.start().await;
    let (root, app) = setup_app(&bruny, "running", true, port).await;

    let repo = pushed_repo(
        root.path(),
        "my-service",
        "git@github.com:org/my-service.git",
    );
    let env_path = repo.join(".env");
    let raw_env = "APP_ENV=dev\nBRUNY_API_KEY=abx_real_secret_key\nOTHER=abx_another\nPORT=8080\n";
    fs::write(&env_path, raw_env).unwrap();

    let result = app.add_project(VM_ID, &repo, true).await.unwrap();
    assert_eq!(result.project_name, "my-service");
    assert_eq!(result.remote_url, "https://github.com/org/my-service.git");
    assert_eq!(result.branch, "main");
    assert_eq!(result.cwd, "~/work/my-service");
    assert_eq!(result.env_files_written, vec![".env"]);
    assert_eq!(result.env_lines_scrubbed, 2);
    assert!(result.failed_env_files.is_empty());

    let starts = upstream.calls_for("projectClone.start");
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["title"], "my-service");
    assert_eq!(
        starts[0]["remoteUrl"],
        "https://github.com/org/my-service.git"
    );
    assert_eq!(starts[0]["destinationPath"], "~/work/my-service");
    assert!(
        starts[0]["projectId"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        starts[0]["createdAt"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    let writes = upstream.calls_for("projects.writeFile");
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["cwd"], "~/work/my-service");
    assert_eq!(writes[0]["relativePath"], ".env");
    let sent_env = writes[0]["contents"].as_str().unwrap();
    assert_eq!(sent_env, "APP_ENV=dev\nPORT=8080\n");
    assert!(!sent_env.contains("BRUNY_API_KEY"));
    assert!(!sent_env.contains("abx_"));

    // Local .env on disk must remain 100% untouched byte-for-byte.
    assert_eq!(fs::read_to_string(&env_path).unwrap(), raw_env);
}

#[tokio::test]
async fn add_project_checks_out_the_local_branch_before_it_copies_env_files() {
    let bruny = MockBruny::start().await;
    let upstream = FakeUpstream::new_done();
    let port = upstream.start().await;
    let (root, app) = setup_app(&bruny, "running", true, port).await;

    let repo = pushed_repo(root.path(), "branched", "git@github.com:org/branched.git");
    git(&repo, &["checkout", "-b", "feat/title"]);
    git(
        &repo,
        &["update-ref", "refs/remotes/origin/feat/title", "HEAD"],
    );
    fs::write(repo.join(".env"), "PORT=8080\n").unwrap();

    let result = app.add_project(VM_ID, &repo, true).await.unwrap();
    assert_eq!(result.branch, "feat/title");
    let switch = json!({"cwd": "~/work/branched", "refName": "origin/feat/title"});
    assert_eq!(upstream.calls_for("vcs.switchRef"), [switch]);
    let tags: Vec<_> = upstream
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.0.clone())
        .collect();
    assert_eq!(tags[2..], ["vcs.switchRef", "projects.writeFile"]);

    *upstream.refuses_switch.lock().unwrap() = true;
    let err = app.add_project(VM_ID, &repo, true).await.unwrap_err();
    assert!(
        matches!(err, ProjectError::BranchNotCheckedOut { .. }),
        "got {err:?}"
    );
    assert!(err.to_string().contains("feat/title"));
    assert_eq!(upstream.calls_for("projects.writeFile").len(), 1);
}

#[tokio::test]
async fn add_project_skips_write_file_when_include_env_is_false() {
    let bruny = MockBruny::start().await;
    let upstream = FakeUpstream::new_done();
    let port = upstream.start().await;
    let (root, app) = setup_app(&bruny, "running", true, port).await;

    let repo = pushed_repo(
        root.path(),
        "no-env-copy",
        "https://user:ghp_tok@github.com/org/no-env-copy.git",
    );
    fs::write(repo.join(".env"), "BRUNY_API_KEY=abx_never_sent\n").unwrap();

    let result = app.add_project(VM_ID, &repo, false).await.unwrap();
    assert!(result.env_files_written.is_empty());
    assert_eq!(result.env_lines_scrubbed, 0);
    assert_eq!(upstream.calls_for("projectClone.start").len(), 1);
    assert!(upstream.calls_for("projects.writeFile").is_empty());
}

#[tokio::test]
async fn add_project_surfaces_gh_auth_login_guidance_on_auth_failure() {
    let bruny = MockBruny::start().await;
    let upstream = FakeUpstream::new_failed(
        "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
    );
    let port = upstream.start().await;
    let (root, app) = setup_app(&bruny, "running", true, port).await;

    let repo = pushed_repo(root.path(), "priv-repo", "git@github.com:org/priv-repo.git");
    let err = app.add_project(VM_ID, &repo, false).await.unwrap_err();
    assert!(
        matches!(err, ProjectError::AuthRequired { .. }),
        "got {err:?}"
    );
    let text = err.to_string();
    assert!(text.contains("gh auth login"));
    assert!(text.contains(VM_NAME));
    assert!(text.contains("never copies host ~/.ssh"));
}

#[tokio::test]
async fn add_project_rejects_plain_vm_without_waking() {
    let bruny = MockBruny::start().await;
    let upstream = FakeUpstream::new_done();
    let port = upstream.start().await;
    let (root, app) = setup_app(&bruny, "stopped", false, port).await;

    let repo = pushed_repo(
        root.path(),
        "plain-test",
        "git@github.com:org/plain-test.git",
    );
    let err = app.add_project(VM_ID, &repo, false).await.unwrap_err();
    assert!(matches!(err, ProjectError::NotT3Managed), "got {err:?}");
    assert_eq!(bruny.count(&format!("POST /v1/vms/{VM_ID}/actions")), 0);
}
