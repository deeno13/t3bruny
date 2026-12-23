use crate::support::{KEY, MockBruny, fake_cli, vm};
use serde_json::json;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use t3bruny_lib::app::App;
use t3bruny_lib::bruny::{AuthEnv, BrunyCli};
use t3bruny_lib::clock::SystemClock;
use t3bruny_lib::contracts::NoPoolLeaseGuard;
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::sync::{SyncError, pull_with_cli, push_staged, scrub_env_content, stage_and_scan};

fn write(root: &Path, rel: &str, content: impl AsRef<[u8]>) -> PathBuf {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, content).unwrap();
    path
}

fn collect_files(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, rel: &Path, out: &mut Vec<String>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name();
            let next_rel = rel.join(&name);
            let ft = entry.file_type().unwrap();
            if ft.is_dir() {
                walk(&entry.path(), &next_rel, out);
            } else if ft.is_file() {
                out.push(next_rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, Path::new(""), &mut out);
    out
}

fn recording_app(dir: &Path, mock: &MockBruny, cli_path: &Path) -> Arc<App> {
    let paths = AppPaths::under(dir);
    let config = paths.bruny_cli_config();
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        config,
        json!({ "url": mock.url, "api_key": KEY }).to_string(),
    )
    .unwrap();
    let bin = paths.cli_dirs()[0].join("bruny");
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::copy(cli_path, &bin).unwrap();
    App::new(
        paths,
        AuthEnv::default(),
        Arc::new(SystemClock),
        Arc::new(NoPoolLeaseGuard),
        Box::new(|_, _| {}),
    )
    .unwrap()
}

fn fake_sync_cli(dir: &Path, log: &Path, snapshot_log: Option<&Path>) -> BrunyCli {
    let snapshot = match snapshot_log {
        Some(path) => format!(
            r#"
if [ "$1" = "push" ]; then
  src=""
  for arg in "$@"; do
    case "$arg" in
      push|--no-wake|calm-otter) ;;
      *)
        if [ -z "$src" ]; then src="$arg"; fi
        ;;
    esac
  done
  if [ -d "$src" ]; then
    (cd "$src" && find . -type f | sort) > '{}'
  fi
fi
"#,
            path.display()
        ),
        None => String::new(),
    };
    let script = format!(
        r#"printf '%s\n' "$@" > '{}'
{snapshot}
echo "synced ok"
"#,
        log.display()
    );
    BrunyCli::Native(fake_cli(dir, &script))
}

#[test]
fn stages_clean_tree_omitting_every_default_exclude_and_symlinks() {
    let fixture = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret_outside = write(outside.path(), "outside.txt", "abx_outside_secret");

    // Excluded files covering every ADR-0002 pattern (top-level and nested).
    let excluded_with_secrets = [
        ".git/config",
        ".git/objects/ab/cdef",
        "sub/.git/HEAD",
        "node_modules/pkg/index.js",
        "apps/web/node_modules/react/index.js",
        ".env",
        "apps/web/.env",
        ".env.local",
        "apps/web/.env.production",
        ".envrc",
        "sub/.envrc",
        "id.key",
        "certs/server.key",
        "ca.pem",
        "certs/nested/client.pem",
        "credentials.yml.enc",
        "config/credentials.yml.enc",
        "bruny/config.json",
        "foo/bar/bruny/config.json",
        ".DS_Store",
        "src/.DS_Store",
    ];
    for rel in excluded_with_secrets {
        write(fixture.path(), rel, "abx_excluded_should_not_block");
    }

    // Allowed files (including a non-config file inside a bruny/ folder).
    write(fixture.path(), "README.md", "# hello\n");
    write(fixture.path(), "src/main.rs", "fn main() {}\n");
    write(fixture.path(), "bruny/notes.txt", "safe notes\n");
    write(fixture.path(), "foo/bar/bruny/other.json", "{}\n");
    write(fixture.path(), "debug.log", "ignored via extra_excludes\n");

    // Escaping symlink must be skipped, not followed or copied.
    symlink(&secret_outside, fixture.path().join("escape_link")).unwrap();

    let staged =
        stage_and_scan(fixture.path(), Some("work/my-app"), &["*.log".to_owned()]).unwrap();

    let staged_files = collect_files(staged.dir.path());
    assert_eq!(
        staged_files,
        vec![
            "README.md",
            "bruny/notes.txt",
            "foo/bar/bruny/other.json",
            "src/main.rs",
        ]
    );
    assert_eq!(staged.file_count, 4);
    assert_eq!(staged.skipped_symlinks, 1);
    assert!(staged.excluded_count >= 10);

    let staged_path = staged.dir.path().to_owned();
    assert!(staged_path.exists());
    drop(staged);
    assert!(
        !staged_path.exists(),
        "staging directory must be removed on drop"
    );
}

#[tokio::test]
async fn blocks_transfer_when_text_file_contains_abx_prefix_without_leaking_secret() {
    let fixture = tempfile::tempdir().unwrap();
    let cli_dir = tempfile::tempdir().unwrap();
    let log = cli_dir.path().join("argv.log");
    let cli = fake_sync_cli(cli_dir.path(), &log, None);

    write(fixture.path(), "clean.txt", "hello world");
    write(fixture.path(), "src/leak.txt", "token=abx_test123\n");

    let err = push_staged(&cli, "calm-otter", fixture.path(), Some("work/app"), &[])
        .await
        .unwrap_err();
    match &err {
        SyncError::SecretBlocked { relative_path } => {
            assert_eq!(relative_path, "src/leak.txt");
        }
        other => panic!("expected SecretBlocked, got: {other}"),
    }
    assert!(!err.to_string().contains("abx_test123"));
    assert!(err.to_string().contains("src/leak.txt"));
    assert!(
        !log.exists(),
        "fake bruny must never be invoked when blocked"
    );
}

#[tokio::test]
async fn blocks_transfer_when_binary_file_contains_abx_prefix() {
    let fixture = tempfile::tempdir().unwrap();
    let cli_dir = tempfile::tempdir().unwrap();
    let log = cli_dir.path().join("argv.log");
    let cli = fake_sync_cli(cli_dir.path(), &log, None);

    let mut payload = vec![0x00, 0xff, 0x80, 0x7f];
    payload.extend_from_slice(b"abx_bin999");
    payload.extend_from_slice(&[0xfe, 0x01, 0x00]);
    write(fixture.path(), "assets/blob.bin", payload);

    let err = push_staged(&cli, "calm-otter", fixture.path(), Some("work/app"), &[])
        .await
        .unwrap_err();
    match &err {
        SyncError::SecretBlocked { relative_path } => {
            assert_eq!(relative_path, "assets/blob.bin");
        }
        other => panic!("expected SecretBlocked, got: {other}"),
    }
    assert!(!err.to_string().contains("abx_bin999"));
    assert!(
        !log.exists(),
        "fake bruny must never be invoked when blocked"
    );
}

#[tokio::test]
async fn pushes_verified_staged_dir_with_no_wake_and_cleans_up_afterward() {
    let fixture = tempfile::tempdir().unwrap();
    let cli_dir = tempfile::tempdir().unwrap();
    let log = cli_dir.path().join("argv.log");
    let snapshot_log = cli_dir.path().join("snapshot.log");
    let cli = fake_sync_cli(cli_dir.path(), &log, Some(&snapshot_log));

    write(fixture.path(), "src/app.ts", "export const ok = true;\n");
    write(fixture.path(), ".env.local", "SECRET=abx_ignored\n");
    write(
        fixture.path(),
        "nested/bruny/config.json",
        r#"{"api_key":"abx_ignored"}"#,
    );

    let result = push_staged(&cli, "calm-otter", fixture.path(), Some("work/app"), &[])
        .await
        .unwrap();

    assert_eq!(result.vm_name, "calm-otter");
    assert_eq!(result.remote_path, "work/app");
    assert_eq!(result.file_count, 1);

    let argv: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(argv.len(), 5, "unexpected argv: {argv:?}");
    assert_eq!(argv[0], "push");
    assert_eq!(argv[1], "--no-wake");
    assert_eq!(argv[2], "calm-otter");
    assert_eq!(argv[4], "work/app");

    let passed_src = PathBuf::from(&argv[3]);
    assert!(
        !passed_src.starts_with(fixture.path()),
        "bruny push must receive the staged directory, not the source tree"
    );
    assert!(
        argv[3].ends_with('/'),
        "directory push with explicit remote path should pass trailing slash"
    );
    assert!(
        !passed_src.exists(),
        "staged directory must be cleaned up after push completes"
    );

    let pushed_files: Vec<String> = fs::read_to_string(&snapshot_log)
        .unwrap()
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(pushed_files, vec!["./src/app.ts"]);
}

#[tokio::test]
async fn pull_with_cli_always_passes_no_wake() {
    let cli_dir = tempfile::tempdir().unwrap();
    let dest_dir = tempfile::tempdir().unwrap();
    let log = cli_dir.path().join("argv.log");
    let cli = fake_sync_cli(cli_dir.path(), &log, None);

    let result = pull_with_cli(&cli, "calm-otter", "work/app/dist", dest_dir.path())
        .await
        .unwrap();
    assert_eq!(result.vm_name, "calm-otter");
    assert_eq!(result.remote_path, "work/app/dist");

    let argv: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(
        argv,
        vec![
            "pull",
            "--no-wake",
            "calm-otter",
            "work/app/dist",
            &dest_dir.path().to_string_lossy(),
        ]
    );
}

#[tokio::test]
async fn background_sync_never_wakes_paused_vm_and_user_sync_wakes_explicitly() {
    let app_dir = tempfile::tempdir().unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let cli_dir = tempfile::tempdir().unwrap();
    let log = cli_dir.path().join("argv.log");
    let cli_path = fake_cli(
        cli_dir.path(),
        &format!(r#"printf '%s\n' "$@" > '{}'"#, log.display()),
    );

    write(fixture.path(), "hello.txt", "clean");

    let mock = MockBruny::start().await;
    mock.on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "stopped"));
    mock.on(
        "/v1/vms/vm-1/actions",
        200,
        json!({ "id": "op-1", "type": "resume", "status": "succeeded" }),
    );
    let app = recording_app(app_dir.path(), &mock, &cli_path);

    // Background push MUST NOT call resume and MUST pass --no-wake.
    app.push_folder("vm-1", fixture.path(), Some("work/app"), &[], true)
        .await
        .unwrap();
    assert_eq!(mock.count("POST /v1/vms/vm-1/actions"), 0);
    let argv: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(argv[0], "push");
    assert_eq!(argv[1], "--no-wake");

    // Background pull MUST NOT call resume and MUST pass --no-wake.
    app.pull_folder("vm-1", "work/app/dist", fixture.path(), true)
        .await
        .unwrap();
    assert_eq!(mock.count("POST /v1/vms/vm-1/actions"), 0);
    let argv: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(argv[0], "pull");
    assert_eq!(argv[1], "--no-wake");

    // User-triggered push on a Paused Machine MUST wake explicitly via REST first.
    mock.then("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "stopped"));
    mock.on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "running"));
    app.push_folder("vm-1", fixture.path(), Some("work/app"), &[], false)
        .await
        .unwrap();
    assert_eq!(mock.count("POST /v1/vms/vm-1/actions"), 1);
    assert_eq!(
        mock.bodies("POST /v1/vms/vm-1/actions"),
        vec![r#"{"action":"resume"}"#]
    );
}

#[tokio::test]
async fn blocked_user_push_does_not_wake_paused_machine() {
    let app_dir = tempfile::tempdir().unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let cli_dir = tempfile::tempdir().unwrap();
    let log = cli_dir.path().join("argv.log");
    let cli_path = fake_cli(
        cli_dir.path(),
        &format!(r#"printf '%s\n' "$@" > '{}'"#, log.display()),
    );

    write(fixture.path(), "leak.txt", "abx_do_not_wake");

    let mock = MockBruny::start().await;
    mock.on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "stopped"));
    let app = recording_app(app_dir.path(), &mock, &cli_path);

    let err = app
        .push_folder("vm-1", fixture.path(), Some("work/app"), &[], false)
        .await
        .unwrap_err();
    assert!(matches!(err, SyncError::SecretBlocked { .. }));
    assert_eq!(mock.count("POST /v1/vms/vm-1/actions"), 0);
    assert!(!log.exists());
}

#[test]
fn scrub_env_leaves_source_file_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let env_file = write(
        dir.path(),
        ".env",
        "PORT=3000\nBRUNY_API_KEY=abx_secret123\nNODE_ENV=test\n",
    );
    let original = fs::read_to_string(&env_file).unwrap();
    let (scrubbed, removed) = scrub_env_content(&original);
    assert_eq!(removed, 1);
    assert_eq!(scrubbed, "PORT=3000\nNODE_ENV=test\n");
    assert_eq!(fs::read_to_string(&env_file).unwrap(), original);
}
