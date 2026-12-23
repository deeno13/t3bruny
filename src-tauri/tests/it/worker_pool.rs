//! The Worker Pool against `bruny-pool`'s own lock script, both ways over one lock directory.

use crate::support::{KEY, MockBruny, fake_cli, fake_executable, page, vm};
use chrono::DateTime;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use t3bruny_lib::app::{App, AuthState};
use t3bruny_lib::bruny::AuthEnv;
use t3bruny_lib::clock::{FakeClock, SharedClock, SystemClock};
use t3bruny_lib::lifecycle::{PauseOptions, PauseOutcome};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::store::WorkerPoolSettings;
use t3bruny_lib::worker_pool::lock_store::{Acquire, Holder, LockStore, Release};
use t3bruny_lib::worker_pool::{PoolOutcome, WorkerPoolLeaseGuard, host_short};

const REFERENCE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/bruny_pool_lock_ref.py"
);

/// `bruny-pool`'s lock script, with its locks below `home`.
fn python(home: &Path, args: &[&str]) -> Value {
    let out = Command::new("python3")
        .arg(REFERENCE)
        .args(args)
        .env("HOME", home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// An `ssh` that runs the command here, as a lock host with its home at `home` would.
fn fake_ssh(dir: &Path, home: &Path) -> PathBuf {
    let script = format!(
        "for command; do :; done\nHOME='{}' exec sh -c \"$command\"",
        home.display()
    );
    fake_executable(&dir.join("ssh"), &script)
}

/// Both of the Rust client's stores on the same lock directory.
fn stores(home: &Path, clock: SharedClock) -> [LockStore; 2] {
    let ssh: OsString = fake_ssh(&home.join("fake"), home).into();
    [
        LockStore::Local {
            root: AppPaths::under(home).pool_lock_dir().to_owned(),
            clock,
        },
        LockStore::Remote {
            ssh: vec![ssh],
            host: "lock-host".into(),
        },
    ]
}

fn lock_dir(home: &Path, worker: &str) -> PathBuf {
    AppPaths::under(home)
        .pool_lock_dir()
        .join(format!("{worker}.lock"))
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn clock_at(seconds: i64) -> Arc<FakeClock> {
    FakeClock::new(DateTime::from_timestamp(seconds, 0).unwrap())
}

fn holder(host: &str) -> Holder {
    Holder {
        owner: "t3bruny:test".into(),
        host: host.into(),
        label: "it's a \"test\" \\ ✓".into(),
    }
}

#[tokio::test]
async fn bruny_pool_reads_and_respects_a_rust_lease() {
    let home = tempfile::tempdir().unwrap();
    for store in stores(home.path(), Arc::new(SystemClock)) {
        let before = now();
        let taken = store.acquire("worker-01", &holder("desk"), 7200).await;
        let Acquire::Acquired { lease, reclaimed } = taken.unwrap() else {
            panic!("not acquired");
        };
        assert!(!reclaimed);
        assert!((before..=now()).contains(&lease.acquired_at));

        let listed = python(home.path(), &["list"]);
        assert_eq!(
            listed["worker-01"],
            json!({
                "worker": "worker-01",
                "owner": "t3bruny:test",
                "host": "desk",
                "label": "it's a \"test\" \\ ✓",
                "acquired_at": lease.acquired_at,
                "expires_at": lease.acquired_at + 7200,
                // Added by `list` itself; the file has the six above.
                "stale": false,
            })
        );
        let file = fs::read(lock_dir(home.path(), "worker-01").join("lease.json")).unwrap();
        let file: Value = serde_json::from_slice(&file).unwrap();
        assert_eq!(file.as_object().unwrap().len(), 6);

        let refused = python(home.path(), &["release", "worker-01", "laptop", "0"]);
        assert_eq!(refused["reason"], "owned_by_other_host");
        let again = python(
            home.path(),
            &["acquire", "worker-01", "o", "laptop", "l", "60"],
        );
        assert_eq!(again["acquired"], false);

        let released = store.release("worker-01", "desk", false).await.unwrap();
        assert_eq!(released, Release::Released);
        assert_eq!(python(home.path(), &["list"]), json!({}));
    }
}

#[tokio::test]
async fn rust_reads_and_respects_a_bruny_pool_lease() {
    let home = tempfile::tempdir().unwrap();
    for store in stores(home.path(), Arc::new(SystemClock)) {
        let taken = python(
            home.path(),
            &["acquire", "worker-01", "own", "laptop", "ci", "600"],
        );
        assert_eq!(taken["acquired"], true);

        let snapshot = store.snapshot().await.unwrap();
        let lease = snapshot.foreign("worker-01", "desk").unwrap();
        assert_eq!((lease.owner.as_str(), lease.label.as_str()), ("own", "ci"));
        assert_eq!(lease.expires_at - lease.acquired_at, 600);
        assert_eq!(
            store.release("worker-01", "desk", false).await.unwrap(),
            Release::HeldElsewhere(lease.clone())
        );
        assert_eq!(
            store
                .acquire("worker-01", &holder("desk"), 60)
                .await
                .unwrap(),
            Acquire::Held(lease)
        );
        assert_eq!(
            store.release("worker-01", "desk", true).await.unwrap(),
            Release::Released
        );
        assert_eq!(python(home.path(), &["list"]), json!({}));
    }
}

#[tokio::test]
async fn a_lease_is_stale_only_after_it_expires() {
    let home = tempfile::tempdir().unwrap();
    let taken = python(
        home.path(),
        &["acquire", "worker-01", "own", "laptop", "ci", "600"],
    );
    let expires = taken["lease"]["expires_at"].as_i64().unwrap();
    let clock = clock_at(expires);
    let [local, _] = stores(home.path(), clock.clone());

    let held = local.acquire("worker-01", &holder("desk"), 60).await;
    assert!(matches!(held.unwrap(), Acquire::Held(_)));
    clock.advance(Duration::from_secs(1));
    let snapshot = local.snapshot().await.unwrap();
    assert_eq!(snapshot.foreign("worker-01", "desk"), None);
    let taken = local.acquire("worker-01", &holder("desk"), 60).await;
    assert!(matches!(
        taken.unwrap(),
        Acquire::Acquired {
            reclaimed: true,
            ..
        }
    ));
}

#[tokio::test]
async fn a_stale_foreign_lease_is_released_and_reclaimed_over_ssh_too() {
    let home = tempfile::tempdir().unwrap();
    for store in stores(home.path(), Arc::new(SystemClock)) {
        let expired = || {
            python(
                home.path(),
                &["acquire", "worker-01", "own", "laptop", "ci", "-10"],
            )
        };
        expired();
        assert_eq!(
            store.release("worker-01", "desk", false).await.unwrap(),
            Release::Released
        );
        expired();
        let taken = store.acquire("worker-01", &holder("desk"), 60).await;
        assert!(matches!(
            taken.unwrap(),
            Acquire::Acquired {
                reclaimed: true,
                ..
            }
        ));
        store.release("worker-01", "desk", false).await.unwrap();
    }
}

/// One client at a time: reclaiming is `rm -rf` then `mkdir`, so two that judged the same old lock
/// can race, here as in `bruny-pool` (see `lock_store`).
#[tokio::test]
async fn an_orphan_or_corrupt_lock_is_reclaimed_only_past_30_seconds() {
    for content in [None, Some("{ half a lea"), Some("null"), Some("")] {
        let home = tempfile::tempdir().unwrap();
        let dir = lock_dir(home.path(), "worker-01");
        let orphan = |mtime: i64| {
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            if let Some(content) = content {
                fs::write(dir.join("lease.json"), content).unwrap();
            }
            let at = UNIX_EPOCH + Duration::from_secs(mtime as u64);
            File::open(&dir).unwrap().set_modified(at).unwrap();
        };

        let made = 1_000_000;
        let clock = clock_at(made + 30);
        let [local, remote] = stores(home.path(), clock.clone());
        orphan(made);
        let held = local.acquire("worker-01", &holder("desk"), 60).await;
        assert!(matches!(held.unwrap(), Acquire::Held(_)), "{content:?}");
        clock.advance(Duration::from_secs(1));
        let taken = local.acquire("worker-01", &holder("desk"), 60).await;
        assert!(
            matches!(
                taken.unwrap(),
                Acquire::Acquired {
                    reclaimed: true,
                    ..
                }
            ),
            "{content:?}"
        );

        // The lock host goes by its own clock, not the FakeClock.
        orphan(now() - 5);
        let held = remote.acquire("worker-01", &holder("desk"), 60).await;
        assert!(matches!(held.unwrap(), Acquire::Held(_)), "{content:?}");
        orphan(now() - 40);
        let taken = remote.acquire("worker-01", &holder("desk"), 60).await;
        assert!(
            matches!(
                taken.unwrap(),
                Acquire::Acquired {
                    reclaimed: true,
                    ..
                }
            ),
            "{content:?}"
        );
    }
}

struct Desktop {
    bruny: MockBruny,
    root: tempfile::TempDir,
    app: Arc<App>,
}

/// An app with the real Lease guard, whose `PATH` has a fake `ssh` to the "lock host" and whatever
/// else is put in its `path` directory.
fn open(root: &Path) -> Arc<App> {
    let guard = Arc::new(WorkerPoolLeaseGuard::default());
    let env = AuthEnv {
        path: Some(std::env::join_paths([root.join("path"), "/bin".into()]).unwrap()),
        ..AuthEnv::default()
    };
    let app = App::new(
        AppPaths::under(root),
        env,
        Arc::new(SystemClock),
        guard.clone(),
        Box::new(|_, _| {}),
    )
    .unwrap();
    guard.bind(&app);
    app
}

impl Desktop {
    async fn new(lock_host: &str) -> Self {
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
        let app = open(root.path());
        assert_eq!(app.setup().await.auth, AuthState::SignedIn);
        let desktop = Self { bruny, root, app };
        desktop.configure(|pool| {
            pool.enabled = true;
            pool.lock_host = lock_host.to_owned();
        });
        desktop
    }

    fn configure(&self, change: impl FnOnce(&mut WorkerPoolSettings)) {
        let mut settings = self.app.settings();
        change(&mut settings.worker_pool);
        self.app.save_settings(settings).unwrap();
    }

    fn reachable_lock_host(&self) -> PathBuf {
        let home = self.root.path().join("lock-host");
        fake_ssh(&self.root.path().join("path"), &home);
        home
    }

    fn unreachable_lock_host(&self) {
        fake_executable(&self.root.path().join("path/ssh"), "exit 255");
    }

    fn home(&self) -> &Path {
        self.root.path()
    }

    /// Lists the machines, each running until paused.
    fn machines(&self, names: &[&str], status: &str) {
        let listed = names.iter().map(|n| vm(&format!("vm-{n}"), n, status));
        self.bruny.on("/v1/vms", 200, page(listed.collect(), None));
        for name in names {
            let id = format!("vm-{name}");
            let path = format!("/v1/vms/{id}");
            self.bruny.on(&path, 200, vm(&id, name, status));
        }
    }

    fn pausable(&self, name: &str) {
        let id = format!("vm-{name}");
        let path = format!("/v1/vms/{id}");
        self.bruny.then(&path, 200, vm(&id, name, "running"));
        self.bruny.on(&path, 200, vm(&id, name, "stopped"));
        self.bruny.on(&format!("{path}/actions"), 200, json!({}));
    }

    fn locks(&self) -> Value {
        python(self.home(), &["list"])
    }

    fn leased_by(&self, worker: &str, host: &str) {
        python(self.home(), &["acquire", worker, "own", host, "ci", "600"]);
    }
}

fn leased(worker: &str) -> PoolOutcome {
    PoolOutcome::Leased {
        worker: worker.into(),
        host: "laptop".into(),
        label: "ci".into(),
    }
}

fn acquired(worker: &str) -> PoolOutcome {
    PoolOutcome::Acquired {
        worker: worker.into(),
    }
}

fn released(worker: &str) -> PoolOutcome {
    PoolOutcome::Released {
        worker: worker.into(),
    }
}

#[tokio::test]
async fn the_pool_is_off_with_no_lock_host_until_opted_in() {
    let defaults = WorkerPoolSettings::default();
    assert!(!defaults.enabled);
    assert_eq!(defaults.lock_host, "");
    assert_eq!(defaults.workers, ["worker-01", "worker-02"]);

    let desktop = Desktop::new("").await;
    desktop.configure(|pool| pool.enabled = false);
    desktop.leased_by("worker-01", "laptop");
    let status = desktop.app.pool_status().await.unwrap();
    assert!(!status.enabled && !status.bruny_pool_detected);
    assert!(status.workers.is_empty());
    assert!(desktop.app.pool_acquire(None, None, false).await.is_err());

    // Off, a Lease holds nothing back.
    desktop.pausable("worker-01");
    let outcome = desktop
        .app
        .pause_machine_pipeline("vm-worker-01", PauseOptions::default())
        .await
        .unwrap();
    assert!(matches!(outcome, PauseOutcome::Paused { .. }));

    fake_executable(&desktop.home().join("path/bruny-pool"), "exit 0");
    assert!(desktop.app.pool_status().await.unwrap().bruny_pool_detected);
}

#[tokio::test]
async fn the_owner_survives_a_restart() {
    let desktop = Desktop::new("").await;
    let owner = desktop.app.pool_owner().unwrap();
    assert!(owner.starts_with("t3bruny:"));
    assert_eq!(open(desktop.home()).pool_owner().unwrap(), owner);
}

#[tokio::test]
async fn this_computer_as_lock_host_is_authoritative() {
    for lock_host in ["", "local", "localhost", &host_short().to_uppercase()] {
        let desktop = Desktop::new(lock_host).await;
        desktop.unreachable_lock_host();
        let status = desktop.app.pool_status().await.unwrap();
        assert!(!status.using_fallback, "{lock_host}");
        assert_eq!(status.source.as_deref(), Some("local"));
    }
}

#[tokio::test]
async fn an_unreachable_lock_host_needs_confirmation() {
    let desktop = Desktop::new("lock-host").await;
    desktop.unreachable_lock_host();
    desktop.machines(&["worker-01"], "running");
    let app = &desktop.app;
    let status = app.pool_status().await.unwrap();
    assert!(status.using_fallback);

    let asked = app.pool_acquire(None, None, false).await.unwrap();
    assert_eq!(asked, PoolOutcome::NeedsConfirmation);
    assert_eq!(desktop.locks(), json!({}));
    let taken = app.pool_acquire(None, None, true).await.unwrap();
    assert_eq!(taken, acquired("worker-01"));
    let asked = app.pool_release("worker-01", false, false).await.unwrap();
    assert_eq!(asked, PoolOutcome::NeedsConfirmation);
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-worker-01/actions"), 0);

    desktop.pausable("worker-01");
    let done = app.pool_release("worker-01", false, true).await.unwrap();
    assert_eq!(done, released("worker-01"));
    assert_eq!(desktop.locks(), json!({}));
}

#[tokio::test]
async fn acquire_takes_a_free_worker_on_the_lock_host_and_wakes_it() {
    let desktop = Desktop::new("lock-host").await;
    let lock_host = desktop.reachable_lock_host();
    desktop.machines(&["worker-02"], "running");
    python(
        &lock_host,
        &["acquire", "worker-02", "own", "laptop", "ci", "600"],
    );
    let app = &desktop.app;
    assert_eq!(
        app.pool_acquire(None, None, false).await.unwrap(),
        leased("worker-02")
    );
    python(&lock_host, &["release", "worker-02", "laptop", "0"]);

    // It is paused, so it is resumed.
    let paused = vm("vm-worker-02", "worker-02", "stopped");
    desktop.bruny.on("/v1/vms", 200, page(vec![paused], None));
    desktop
        .bruny
        .on("/v1/vms/vm-worker-02/actions", 200, json!({}));
    let taken = app.pool_acquire(None, Some("tests"), false).await.unwrap();
    assert_eq!(taken, acquired("worker-02"));
    assert_eq!(
        desktop.bruny.bodies("POST /v1/vms/vm-worker-02/actions"),
        [json!({ "action": "resume" }).to_string()]
    );
    let lease = &python(&lock_host, &["list"])["worker-02"];
    assert_eq!(lease["label"], "tests");
    assert_eq!(lease["host"], host_short());
    assert_eq!(lease["owner"], app.pool_owner().unwrap());
}

#[tokio::test]
async fn a_failed_wake_gives_the_lease_back() {
    let desktop = Desktop::new("").await;
    desktop.machines(&["worker-01"], "stopped");
    desktop
        .bruny
        .on("/v1/vms/vm-worker-01/actions", 400, json!({}));
    let taken = desktop
        .app
        .pool_acquire(Some("worker-01"), None, false)
        .await;
    assert!(taken.is_err());
    assert_eq!(desktop.locks(), json!({}));
}

#[tokio::test]
async fn release_unlocks_only_a_machine_seen_paused_and_leaves_foreign_ones() {
    let desktop = Desktop::new("").await;
    desktop.machines(&["worker-01"], "running");
    let app = &desktop.app;
    desktop.leased_by("worker-01", "laptop");
    let refused = app.pool_release("worker-01", false, false).await.unwrap();
    assert_eq!(refused, leased("worker-01"));
    assert!(desktop.bruny.requests().is_empty());

    desktop
        .bruny
        .on("/v1/vms/vm-worker-01/actions", 400, json!({}));
    assert!(app.pool_release("worker-01", true, false).await.is_err());
    assert_eq!(desktop.locks()["worker-01"]["host"], "laptop");

    desktop.pausable("worker-01");
    let done = app.pool_release("worker-01", true, false).await.unwrap();
    assert_eq!(done, released("worker-01"));
    assert_eq!(desktop.locks(), json!({}));
    assert!(
        desktop
            .bruny
            .requests()
            .iter()
            .all(|r| !r.starts_with("DELETE"))
    );
}

#[tokio::test]
async fn force_unlock_needs_confirmation_and_touches_no_machine() {
    let desktop = Desktop::new("").await;
    desktop.leased_by("worker-01", "laptop");
    let app = &desktop.app;
    assert!(app.pool_force_unlock("worker-01", false).await.is_err());
    assert_eq!(desktop.locks()["worker-01"]["host"], "laptop");
    assert!(app.pool_force_unlock("../worker-01", true).await.is_err());

    let done = app.pool_force_unlock("worker-01", true).await.unwrap();
    assert_eq!(done, released("worker-01"));
    assert_eq!(desktop.locks(), json!({}));
    assert!(desktop.bruny.requests().is_empty());
}

#[tokio::test]
async fn pause_and_pause_all_skip_a_foreign_leased_worker() {
    let desktop = Desktop::new("").await;
    desktop.machines(&["worker-01", "worker-02"], "running");
    desktop.leased_by("worker-01", "laptop");
    desktop.leased_by("worker-02", &host_short());
    desktop.pausable("worker-02");
    let app = &desktop.app;

    let outcome = app
        .pause_machine_pipeline("vm-worker-01", PauseOptions::default())
        .await
        .unwrap();
    assert!(matches!(outcome, PauseOutcome::SkippedForeignLease(l) if l.host == "laptop"));
    let summary = app.pause_all(false).await.unwrap();
    assert_eq!(summary.paused, ["worker-02"]);
    assert_eq!(summary.skipped_foreign.len(), 1);
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-worker-01/actions"), 0);
}
