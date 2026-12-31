//! End-to-end audit of the 10 hard invariants in `AGENTS.md`.
//!
//! Runs against the repository's real source tree, config files, provisioning script,
//! sync excludes, secret redaction, and localhost MCP/proxy trust boundaries so regressions
//! fail `cargo test` and CI immediately.

use crate::support::{KEY, MockBruny, fake_cli};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use t3bruny_lib::app::{App, AuthState};
use t3bruny_lib::bruny::{AuthEnv, BrunyCli};
use t3bruny_lib::clock::SystemClock;
use t3bruny_lib::contracts::NoPoolLeaseGuard;
use t3bruny_lib::mcp::McpServer;
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::process;
use t3bruny_lib::store::Settings;
use t3bruny_lib::sync::{DEFAULT_EXCLUDES, SyncError, scrub_env_content, stage_and_scan};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("src-tauri lives inside repo root")
        .to_path_buf()
}

fn collect_files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_files(&path, ext, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some(ext) {
            out.push(path);
        }
    }
}

/// Strip `#[cfg(test)] mod tests { ... }` tails when auditing production code under `src/`.
fn production_source(content: &str) -> &str {
    content
        .find("#[cfg(test)]")
        .map_or(content, |idx| &content[..idx])
}

#[test]
fn invariant_1_and_8_provision_script_has_no_bruny_keys_watchdogs_or_docker_bridges() {
    let script = fs::read_to_string(repo_root().join("src-tauri/src/provision/provision.sh"))
        .expect("provision.sh must exist");
    let lower = script.to_lowercase();

    assert!(
        !lower.contains("abx_"),
        "provision.sh must never reference Bruny abx_ tokens"
    );
    assert!(
        !lower.contains("bruny_api_key"),
        "provision.sh must never reference BRUNY_API_KEY"
    );
    assert!(
        !lower.contains("api.bruny.dev"),
        "provision.sh must never install an in-VM Bruny API pause/watchdog script"
    );
    assert!(
        !lower.contains("docker network create"),
        "provision.sh must never create custom Docker bridges (Debian 13 resume-stall guardrail)"
    );
}

#[test]
fn invariant_3_ssh_never_disables_host_key_checking_or_uses_control_master() {
    let mut files = Vec::new();
    collect_files(&repo_root().join("src-tauri/src"), "rs", &mut files);
    assert!(!files.is_empty());

    for file in files {
        let raw = fs::read_to_string(&file).unwrap();
        let prod = production_source(&raw);
        assert!(
            !prod.contains("StrictHostKeyChecking=no"),
            "StrictHostKeyChecking=no is forbidden (found in {})",
            file.display()
        );
        assert!(
            !prod.contains("ControlMaster=yes") && !prod.contains("ControlMaster=auto"),
            "SSH ControlMaster multiplexing is forbidden on managed tunnels (found in {})",
            file.display()
        );
    }

    let tunnel_src = fs::read_to_string(repo_root().join("src-tauri/src/transport/ssh_tunnel.rs"))
        .expect("ssh_tunnel.rs must exist");
    for required in [
        "\"-F\"",
        "\"/dev/null\"",
        "StrictHostKeyChecking=yes",
        "ControlMaster=no",
        "ControlPath=none",
        "BatchMode=yes",
        "ExitOnForwardFailure=yes",
        "IdentitiesOnly=yes",
        "HostKeyAlias=",
        "UserKnownHostsFile=",
        "ProxyCommand=",
    ] {
        assert!(
            tunnel_src.contains(required),
            "ssh_tunnel.rs missing required ADR-0003 hardening option: {required}"
        );
    }

    let cli_src = fs::read_to_string(repo_root().join("src-tauri/src/bruny/cli.rs"))
        .expect("bruny/cli.rs must exist");
    assert!(
        production_source(&cli_src).contains("\"--no-wake\""),
        "bruny/cli.rs must inject --no-wake for background commands"
    );
}

#[test]
fn invariant_4_sync_excludes_and_abx_secret_blocking_and_redaction() {
    for required in [
        ".git",
        "node_modules",
        ".env",
        ".env.*",
        ".envrc",
        "*.key",
        "*.pem",
        "credentials.yml.enc",
        "**/bruny/config.json",
        ".DS_Store",
    ] {
        assert!(
            DEFAULT_EXCLUDES.contains(&required),
            "DEFAULT_EXCLUDES missing required ADR-0002 pattern: {required}"
        );
    }

    // Staging blocks any outgoing non-excluded file containing `abx_` without leaking the secret.
    let src = tempfile::tempdir().unwrap();
    fs::write(src.path().join("README.txt"), "hello\n").unwrap();
    fs::write(
        src.path().join("notes.md"),
        "do not leak abx_super_secret_token_12345\n",
    )
    .unwrap();
    let err = match stage_and_scan(src.path(), None, &[]) {
        Ok(_) => panic!("expected SecretBlocked"),
        Err(err) => err,
    };
    match &err {
        SyncError::SecretBlocked { relative_path } => assert_eq!(relative_path, "notes.md"),
        other => panic!("expected SecretBlocked, got {other:?}"),
    }
    assert!(
        !err.to_string().contains("abx_super_secret_token_12345"),
        "error message must never echo the leaked secret"
    );

    // Explicitly opted-in .env files scrub BRUNY_API_KEY and abx_* lines in memory.
    let (scrubbed, count) =
        scrub_env_content("DATABASE_URL=postgres://x\nBRUNY_API_KEY=abx_123\nOTHER=abx_456\n");
    assert_eq!(count, 2);
    assert!(scrubbed.contains("DATABASE_URL=postgres://x"));
    assert!(!scrubbed.contains("abx_"));
    assert!(!scrubbed.contains("BRUNY_API_KEY"));

    // Process redaction hides both `abx_*` keys and `_token=*` query tokens.
    let redacted = process::redact(
        "curl https://demo.bruny.link?_token=secretTok123 -H 'Authorization: Bearer abx_live999'",
    );
    assert!(!redacted.contains("secretTok123"));
    assert!(!redacted.contains("abx_live999"));
    assert!(redacted.contains("_token=[REDACTED]"));
    assert!(redacted.contains("abx_[redacted]"));
}

#[tokio::test]
async fn invariant_5_and_6_mcp_localhost_only_origin_host_guards_and_excluded_tools() {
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

    let app = App::new(
        paths,
        AuthEnv::default(),
        Arc::new(SystemClock),
        Arc::new(NoPoolLeaseGuard),
        Box::new(|_, _| {}),
    )
    .unwrap();
    assert_eq!(app.setup().await.auth, AuthState::SignedIn);
    app.save_settings(Settings {
        mcp_port: 0,
        ..app.settings()
    })
    .unwrap();

    let token = app.mcp_token().unwrap();
    let server = McpServer::new(app);
    let addr = server.start().await.unwrap();
    assert!(
        addr.ip().is_loopback() && addr.ip().is_ipv4(),
        "MCP server must bind strictly to 127.0.0.1, got {addr}"
    );

    let client = reqwest::Client::new();
    let url = format!("http://{addr}/mcp");
    let list_body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });

    // Any Origin header must be rejected with 403.
    let origin_resp = client
        .post(&url)
        .header("Origin", "https://evil.example")
        .json(&list_body)
        .send()
        .await
        .unwrap();
    assert_eq!(origin_resp.status(), StatusCode::FORBIDDEN);

    // Any non-loopback Host header must be rejected with 403.
    let host_resp = client
        .post(&url)
        .header("Host", "attacker.example:42699")
        .json(&list_body)
        .send()
        .await
        .unwrap();
    assert_eq!(host_resp.status(), StatusCode::FORBIDDEN);

    // A local process without the token must be rejected with 401.
    let no_token = client.post(&url).json(&list_body).send().await.unwrap();
    assert_eq!(no_token.status(), StatusCode::UNAUTHORIZED);

    // Valid loopback request lists tools and never exposes the 5 forbidden destructive tools.
    let ok_resp = client
        .post(&url)
        .bearer_auth(token)
        .json(&list_body)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let payload: Value = ok_resp.json().await.unwrap();
    let names: Vec<&str> = payload["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for forbidden in [
        "delete_machine",
        "unlock_delete_lock",
        "host_public",
        "make_port_link_public",
        "force_unlock",
        "pool_force_unlock",
        "restore_snapshot",
    ] {
        assert!(
            !names.contains(&forbidden),
            "MCP tools/list must never expose destructive tool {forbidden}"
        );
    }

    drop(server);
}

#[test]
fn invariant_5_servers_bind_strictly_to_loopback() {
    let proxy_raw = fs::read_to_string(repo_root().join("src-tauri/src/proxy/mod.rs")).unwrap();
    let proxy_src = production_source(&proxy_raw);
    assert!(
        proxy_src.contains("TcpListener::bind((Ipv4Addr::LOCALHOST, port))"),
        "proxy must bind strictly to 127.0.0.1"
    );
    assert_eq!(
        proxy_src.matches("TcpListener::bind(").count(),
        1,
        "proxy must listen nowhere else"
    );

    let mcp_raw = fs::read_to_string(repo_root().join("src-tauri/src/mcp/mod.rs")).unwrap();
    let mcp_src = production_source(&mcp_raw);
    assert!(
        mcp_src.contains("127.0.0.1") || mcp_src.contains("Ipv4Addr::LOCALHOST"),
        "MCP server must bind strictly to 127.0.0.1"
    );
    assert!(
        !mcp_src.contains("0.0.0.0"),
        "MCP server must never bind to 0.0.0.0"
    );
}

#[test]
fn invariant_9_wsl_cli_shim_adds_no_wake_to_background_commands() {
    let wsl = BrunyCli::Wsl {
        wsl: PathBuf::from("wsl.exe"),
        distro: "Debian".into(),
        program: "/home/dev/.local/bin/bruny".into(),
    };
    let cmd = wsl.background_command("exec", ["worker-01", "--", "true"]);
    let args: Vec<String> = cmd
        .as_std()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.contains(&"exec".to_owned()));
    assert!(args.contains(&"--no-wake".to_owned()));

    // Windows URL opening must never go through `cmd /C start` (where `&` injects shell commands).
    let launchers_raw = fs::read_to_string(repo_root().join("src-tauri/src/launchers.rs")).unwrap();
    let launchers_src = production_source(&launchers_raw);
    assert!(
        !launchers_src.contains("PathBuf::from(\"cmd\")"),
        "launchers.rs must not open URLs through cmd.exe"
    );
}

#[test]
fn invariant_10_mit_attribution_notice_bundle_resources_and_disclaimer() {
    let root = repo_root();

    let license = fs::read_to_string(root.join("LICENSE")).expect("LICENSE must exist");
    assert!(
        license.contains("Copyright (c) 2026 Pau Kraft"),
        "LICENSE must preserve Pau Kraft copyright verbatim"
    );

    let notice = fs::read_to_string(root.join("NOTICE")).expect("NOTICE must exist");
    assert!(notice.contains("paukraft/t3boat"));
    assert!(notice.contains("Copyright (c) 2026 Pau Kraft"));
    assert!(notice.contains("Maideasy Sdn. Bhd."));

    let conf: Value =
        serde_json::from_str(&fs::read_to_string(root.join("src-tauri/tauri.conf.json")).unwrap())
            .unwrap();
    let resources = conf["bundle"]["resources"]
        .as_object()
        .expect("bundle.resources must be configured");
    assert_eq!(
        resources.get("../LICENSE").and_then(Value::as_str),
        Some("LICENSE"),
        "tauri.conf.json must bundle LICENSE"
    );
    assert_eq!(
        resources.get("../NOTICE").and_then(Value::as_str),
        Some("NOTICE"),
        "tauri.conf.json must bundle NOTICE"
    );

    let disclaimer = fs::read_to_string(root.join("src/components/Disclaimer.tsx"))
        .expect("Disclaimer.tsx must exist");
    assert!(disclaimer.contains("Unofficial"));
    assert!(disclaimer.contains("Not affiliated"));
    assert!(disclaimer.contains("Maideasy Sdn. Bhd."));
}
