use crate::support::{KEY, MockBruny, fake_cli, until, vm};
use serde_json::json;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use t3bruny_lib::app::{App, AuthState};
use t3bruny_lib::bruny::{AuthEnv, BrunyCli};
use t3bruny_lib::clock::SystemClock;
use t3bruny_lib::contracts::NoPoolLeaseGuard;
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::sync::{
    PullState, SyncError, pull_with_cli, push_staged, scrub_env_content, stage_and_scan,
};
use tokio::task::JoinHandle;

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

    pull_with_cli(
        &cli,
        "calm-otter",
        "work/app/dist",
        dest_dir.path(),
        Arc::default(),
    )
    .await
    .unwrap();

    let argv: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(argv[..4], ["pull", "--no-wake", "--exclude", ".git"]);
    let [vm, remote, to] = &argv[argv.len() - 3..] else {
        unreachable!()
    };
    assert_eq!([vm, remote], ["calm-otter", "work/app/dist"]);
    assert!(
        !Path::new(to).starts_with(dest_dir.path()),
        "bruny pull must not write into the local folder itself"
    );
    assert!(
        !Path::new(to).exists(),
        "the staging folder must be removed"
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
fn a_file_that_cannot_be_staged_is_named() {
    let fixture = tempfile::tempdir().unwrap();
    let locked = write(fixture.path(), "db/data/ibdata1", "x");
    write(fixture.path(), "README.md", "x");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let staged = |excludes: &[String]| stage_and_scan(fixture.path(), Some("work/x"), excludes);

    let error = staged(&[]).err().unwrap().to_string();
    assert!(
        error.starts_with("could not read \"db/data/ibdata1\": Permission denied"),
        "{error}"
    );
    assert_eq!(staged(&["db".into()]).unwrap().file_count, 1);

    let folder = locked.parent().unwrap();
    fs::set_permissions(folder, fs::Permissions::from_mode(0o000)).unwrap();
    let error = staged(&[]).err().unwrap().to_string();
    fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(error.contains("\"db/data\""), "{error}");
}

#[tokio::test]
async fn a_path_that_is_not_full_is_refused_before_anything_wakes() {
    let app_dir = tempfile::tempdir().unwrap();
    let mock = MockBruny::start().await;
    mock.on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "stopped"));
    let app = recording_app(app_dir.path(), &mock, &fake_cli(app_dir.path(), "exit 0"));
    let local = Path::new("Projects/out");

    let pull = app.pull_folder("vm-1", "work/app/", local, false).await;
    let error = pull.unwrap_err().to_string();
    assert!(error.contains("not a full path"), "{error}");
    assert_eq!(app.pulls()["vm-1"], PullState::Failed { error });
    let push = app.push_folder("vm-1", local, None, &[], false).await;
    let error = push.unwrap_err().to_string();
    assert!(error.contains("not a full path"), "{error}");
    assert_eq!(mock.count("POST /v1/vms/vm-1/actions"), 0);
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

/// An app whose Machine answers a pull by running `script` in the folder it pulls to.
async fn pulling_app(dir: &Path, script: &str) -> Arc<App> {
    let mock = MockBruny::start().await;
    mock.on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "running"));
    mock.on("/v1/vms/vm-2", 200, vm("vm-2", "worker-01", "running"));
    let cli = fake_cli(
        &dir.join("cli"),
        &format!(r#"for to in "$@"; do :; done; cd "$to"; {script}"#),
    );
    recording_app(dir, &mock, &cli)
}

/// The id to answer with, after checking which files a pull asks about.
fn asked(outcome: PullState, count: usize, names: &[&str]) -> String {
    match outcome {
        PullState::NeedsConfirmation {
            pull_id,
            replaced_count,
            replaced,
        } => {
            assert_eq!(replaced_count, count);
            assert_eq!(replaced, names);
            pull_id
        }
        other => panic!("expected a question, got {other:?}"),
    }
}

fn pulled(outcome: PullState) -> usize {
    match outcome {
        PullState::Pulled(result) => result.file_count,
        other => panic!("expected a finished pull, got {other:?}"),
    }
}

#[tokio::test]
async fn pull_brings_only_safe_files_and_asks_before_replacing_any() {
    let app_dir = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let app = pulling_app(
        app_dir.path(),
        r#"mkdir -p .git/hooks sub/.GIT node_modules/pkg dist
echo theirs > .git/hooks/post-checkout
echo theirs > sub/.GIT/config
echo theirs > node_modules/pkg/index.js
echo theirs > .env
echo theirs > sub/.ENV
ln -s /etc/hosts link
echo theirs > README.md
printf same > same.txt
echo new > dist/run.sh
chmod 755 dist/run.sh
touch -t 202001020304 dist/run.sh"#,
    )
    .await;
    write(local.path(), ".env", "mine");
    write(local.path(), "README.md", "mine");
    write(local.path(), "same.txt", "same");
    write(local.path(), "only-here.txt", "mine");
    let before = [".env", "README.md", "only-here.txt", "same.txt"];

    let outcome = app
        .pull_folder("vm-1", "work/app/", local.path(), false)
        .await
        .unwrap();
    let id = asked(outcome, 1, &["README.md"]);
    assert_eq!(collect_files(local.path()), before);
    let read = |path: &str| fs::read_to_string(local.path().join(path)).unwrap();
    assert_eq!(read("README.md"), "mine");

    assert!(app.confirm_pull("vm-1", "another").await.is_err());
    match app.confirm_pull("vm-1", &id).await.unwrap() {
        PullState::Pulled(result) => {
            assert_eq!((result.file_count, result.skipped_symlinks), (2, 1));
            // `.git`, `node_modules`, `.env`, `sub/.GIT` and `sub/.ENV`.
            assert_eq!(result.excluded_count, 5);
        }
        other => panic!("expected a finished pull, got {other:?}"),
    }
    assert_eq!(
        collect_files(local.path()),
        [
            ".env",
            "README.md",
            "dist/run.sh",
            "only-here.txt",
            "same.txt"
        ]
    );
    assert_eq!(
        (read(".env"), read("README.md")),
        ("mine".into(), "theirs\n".into())
    );
    assert!(fs::symlink_metadata(local.path().join("link")).is_err());

    let script = fs::metadata(local.path().join("dist/run.sh")).unwrap();
    assert_eq!(script.permissions().mode() & 0o777, 0o755);
    let age = script.modified().unwrap().elapsed().unwrap();
    assert!(age.as_secs() > 5 * 365 * 24 * 3600, "lost its mtime");

    assert!(
        app.confirm_pull("vm-1", &id).await.is_err(),
        "a yes counts once"
    );
}

#[tokio::test]
async fn pull_of_a_new_file_asks_nothing() {
    let app_dir = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let local = parent.path().join("not/there/yet");
    let app = pulling_app(app_dir.path(), "echo new > app.log").await;
    let pull = || app.pull_folder("vm-1", "work/app/app.log", &local, false);

    assert_eq!(pulled(pull().await.unwrap()), 1);
    assert_eq!(collect_files(&local), ["app.log"]);
    // The same again changes nothing, so there is nothing to ask either.
    assert_eq!(pulled(pull().await.unwrap()), 0);
}

#[tokio::test]
async fn pull_never_writes_through_a_local_symlink() {
    let app_dir = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let app = pulling_app(
        app_dir.path(),
        "echo new > a.txt; mkdir dist; echo theirs > dist/app.js",
    )
    .await;
    let link = local.path().join("dist");
    symlink(outside.path(), &link).unwrap();
    let pull = || app.pull_folder("vm-1", "work/app/", local.path(), false);

    let error = pull().await.unwrap_err().to_string();
    assert!(error.contains("\"dist\""), "{error}");

    fs::remove_file(&link).unwrap();
    fs::create_dir(&link).unwrap();
    let target = write(outside.path(), "target.js", "mine");
    symlink(&target, link.join("app.js")).unwrap();
    let error = pull().await.unwrap_err().to_string();
    assert!(error.contains("\"dist/app.js\""), "{error}");

    assert_eq!(fs::read_to_string(target).unwrap(), "mine");
    assert_eq!(collect_files(outside.path()), ["target.js"]);
    assert!(collect_files(local.path()).is_empty());
}

#[tokio::test]
async fn a_yes_covers_only_the_files_it_was_asked_about() {
    let app_dir = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let app = pulling_app(app_dir.path(), "echo theirs > a.txt; echo theirs > b.txt").await;
    let read = |path: &str| fs::read_to_string(local.path().join(path)).unwrap();
    let pull = || app.pull_folder("vm-1", "work/app/", local.path(), false);

    write(local.path(), "a.txt", "mine");
    let id = asked(pull().await.unwrap(), 1, &["a.txt"]);
    write(local.path(), "b.txt", "made meanwhile");
    let id = asked(
        app.confirm_pull("vm-1", &id).await.unwrap(),
        2,
        &["a.txt", "b.txt"],
    );
    write(local.path(), "a.txt", "edited meanwhile");
    let id = asked(
        app.confirm_pull("vm-1", &id).await.unwrap(),
        2,
        &["a.txt", "b.txt"],
    );
    assert_eq!(read("a.txt"), "edited meanwhile");
    assert_eq!(read("b.txt"), "made meanwhile");

    app.cancel_pull("vm-1");
    assert!(app.confirm_pull("vm-1", &id).await.is_err());
    assert_eq!(read("a.txt"), "edited meanwhile");
}

#[tokio::test]
async fn each_machine_keeps_its_latest_pull() {
    let app_dir = tempfile::tempdir().unwrap();
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let app = pulling_app(app_dir.path(), "echo theirs > a.txt").await;
    write(first.path(), "a.txt", "mine");
    write(second.path(), "a.txt", "mine");

    let pull = |vm_id, local| app.pull_folder(vm_id, "work/app/", local, false);
    let id = asked(pull("vm-1", first.path()).await.unwrap(), 1, &["a.txt"]);
    let other = asked(pull("vm-2", second.path()).await.unwrap(), 1, &["a.txt"]);
    assert_eq!(asked(app.pulls()["vm-1"].clone(), 1, &["a.txt"]), id);

    assert!(app.confirm_pull("vm-2", &id).await.is_err());
    assert_eq!(pulled(app.confirm_pull("vm-1", &id).await.unwrap()), 1);
    assert_eq!(pulled(app.pulls()["vm-1"].clone()), 1);
    assert_eq!(asked(app.pulls()["vm-2"].clone(), 1, &["a.txt"]), other);
    app.cancel_pull("vm-2");
    assert!(!app.pulls().contains_key("vm-2"));

    let error = app
        .pull_folder("vm-2", "work/app/.ENV", second.path(), false)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("default excludes"), "{error}");
    assert_eq!(app.pulls()["vm-2"], PullState::Failed { error });
}

#[tokio::test]
async fn a_failed_write_names_the_file_and_what_was_already_replaced() {
    let app_dir = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let app = pulling_app(
        app_dir.path(),
        "mkdir z; echo theirs > a.txt; echo new > b.txt; echo theirs > z/c.txt",
    )
    .await;
    write(local.path(), "a.txt", "mine");
    write(local.path(), "z/c.txt", "mine");
    let locked = local.path().join("z");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();

    let outcome = app
        .pull_folder("vm-1", "work/app/", local.path(), false)
        .await
        .unwrap();
    let id = asked(outcome, 2, &["a.txt", "z/c.txt"]);
    let error = app.confirm_pull("vm-1", &id).await.unwrap_err().to_string();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(error.contains("could not write \"z/c.txt\""), "{error}");
    assert!(
        error.contains("2 files were written, 1 of them over"),
        "{error}"
    );
}

/// An app that pulls from vm-1 without end, once something has arrived. Also the folder it
/// arrives in and the id of the `bruny` process.
async fn endless_pull(dir: &Path, local: &Path) -> (Arc<App>, JoinHandle<()>, PathBuf, String) {
    let log = dir.join("started");
    let script = format!(
        "mkdir sub; echo theirs > sub/a.txt; (pwd; echo $$) > '{0}.part'; mv '{0}.part' '{0}'; exec sleep 60",
        log.display()
    );
    let app = pulling_app(dir, &script).await;
    let (pulling, local) = (app.clone(), local.to_owned());
    let pull = tokio::spawn(async move {
        let result = pulling.pull_folder("vm-1", "/", &local, false).await;
        assert!(matches!(result, Err(SyncError::Cancelled)), "{result:?}");
    });
    until("the pull to start", || log.exists()).await;
    let started = fs::read_to_string(log).unwrap();
    let (folder, pid) = started.trim().split_once('\n').unwrap();
    (app, pull, folder.into(), pid.to_owned())
}

fn is_running(pid: &str) -> bool {
    let mut kill = std::process::Command::new("kill");
    kill.args(["-0", pid]).output().unwrap().status.success()
}

#[tokio::test]
async fn cancelling_stops_a_running_pull_and_leaves_nothing() {
    let app_dir = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let (app, pull, folder, pid) = endless_pull(app_dir.path(), local.path()).await;
    assert!(folder.exists());
    assert_eq!(app.pulls()["vm-1"], PullState::Running);

    app.cancel_pull("vm-1");
    assert!(app.pulls().is_empty());
    let stopped = tokio::time::timeout(Duration::from_secs(5), pull).await;
    stopped.expect("the pull should stop at once").unwrap();
    assert!(!folder.exists());
    until("bruny to end", || !is_running(&pid)).await;
    assert!(app.pulls().is_empty());
    assert!(collect_files(local.path()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_ends_running_and_waiting_pulls() {
    let app_dir = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let (app, _pull, folder, pid) = endless_pull(app_dir.path(), local.path()).await;
    app.close_pulls();
    assert!(!folder.exists());
    until("bruny to end", || !is_running(&pid)).await;

    let app_dir = tempfile::tempdir().unwrap();
    let log = app_dir.path().join("folder");
    let script = format!("echo theirs > a.txt; pwd > '{}'", log.display());
    let app = pulling_app(app_dir.path(), &script).await;
    write(local.path(), "a.txt", "mine");
    let outcome = app.pull_folder("vm-1", "work/app/", local.path(), false);
    asked(outcome.await.unwrap(), 1, &["a.txt"]);
    let folder = PathBuf::from(fs::read_to_string(log).unwrap().trim());
    assert!(folder.exists());
    app.close_pulls();
    assert!(!folder.exists());
}

#[tokio::test]
async fn deleting_the_machine_or_changing_account_forgets_its_pull() {
    let app_dir = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let mock = MockBruny::start().await;
    mock.on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "running"));
    mock.on("/v1/vms/vm-2", 200, vm("vm-2", "worker-01", "running"));
    let cli = fake_cli(
        &app_dir.path().join("cli"),
        r#"for to in "$@"; do :; done; cd "$to" && echo theirs > a.txt"#,
    );
    let app = recording_app(app_dir.path(), &mock, &cli);
    write(local.path(), "a.txt", "mine");
    for id in ["vm-1", "vm-2"] {
        let outcome = app.pull_folder(id, "work/app/", local.path(), false).await;
        asked(outcome.unwrap(), 1, &["a.txt"]);
    }

    app.delete_machine("vm-1", true).await.unwrap();
    assert_eq!(app.pulls().into_keys().collect::<Vec<_>>(), ["vm-2"]);

    mock.on("/v1/vms", 401, json!({}));
    app.refresh_fleet().await;
    assert_eq!(app.setup().await.auth, AuthState::Rejected);
    let other = json!({ "url": mock.url, "api_key": "abx_other" });
    fs::write(app.paths.bruny_cli_config(), other.to_string()).unwrap();
    app.recheck_setup().await;
    assert!(app.pulls().is_empty());
}

#[tokio::test]
async fn the_bruny_config_is_left_out_of_a_root_named_bruny_both_ways() {
    let app_dir = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let app = pulling_app(
        app_dir.path(),
        "echo theirs > config.json; echo x > notes.txt",
    )
    .await;
    for remote in ["work/bruny/", "~/.config/bruny/"] {
        let outcome = app.pull_folder("vm-1", remote, local.path(), false).await;
        outcome.unwrap();
        assert_eq!(collect_files(local.path()), ["notes.txt"]);
    }

    let root = local.path().join("bruny");
    let config = write(&root, "config.json", "{}");
    write(&root, "notes.txt", "x");
    let staged = stage_and_scan(&root, Some("work/x"), &[]).unwrap();
    assert_eq!(collect_files(staged.dir.path()), ["notes.txt"]);
    let staged = stage_and_scan(&config, Some("work/x"), &[]).unwrap();
    assert_eq!((staged.file_count, staged.excluded_count), (0, 1));

    // Chosen on purpose, as before.
    let modules = local.path().join("node_modules");
    let script = write(&modules, "pkg/index.js", "x");
    let staged = stage_and_scan(&modules, None, &[]).unwrap();
    assert_eq!(staged.file_count, 1);
    let staged = stage_and_scan(&script, None, &[]).unwrap();
    assert_eq!(staged.file_count, 1);
}
