//! The Worker Pool against `bruny-pool`'s own lock script, both ways over one lock directory.

use crate::support::{KEY, MockBruny, fake_cli, fake_executable, forked, page, vm};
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
use t3bruny_lib::mcp::tools;
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::store::{TrackedBurst, WorkerPoolSettings};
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
    open_with_clock(root, Arc::new(SystemClock))
}

fn open_with_clock(root: &Path, clock: SharedClock) -> Arc<App> {
    let guard = Arc::new(WorkerPoolLeaseGuard::default());
    let env = AuthEnv {
        path: Some(std::env::join_paths([root.join("path"), "/bin".into()]).unwrap()),
        ..AuthEnv::default()
    };
    let app = App::new(
        AppPaths::under(root),
        env,
        clock,
        guard.clone(),
        Box::new(|_, _| {}),
    )
    .unwrap();
    guard.bind(&app);
    app
}

impl Desktop {
    async fn new(lock_host: &str) -> Self {
        Self::with_clock(lock_host, Arc::new(SystemClock)).await
    }

    async fn with_clock(lock_host: &str, clock: SharedClock) -> Self {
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
        let app = open_with_clock(root.path(), clock);
        assert_eq!(app.setup().await.auth, AuthState::SignedIn);
        let desktop = Self { bruny, root, app };
        desktop.configure(|pool| {
            pool.enabled = true;
            pool.lock_host = lock_host.to_owned();
        });
        desktop
    }

    /// Installs a fake `bruny` that logs its argv to `bruny.log` and prints `fork-out.json` for
    /// `fork`.
    fn fake_fork_cli(&self) {
        let log = self.root.path().join("bruny.log");
        let out = self.root.path().join("fork-out.json");
        let script = format!(
            "printf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = fork ]; then cat '{}'; fi\n",
            log.display(),
            out.display(),
        );
        fake_cli(&self.root.path().join("bin"), &script);
    }

    fn fork_answer(&self, machines: &[(&str, &str)]) {
        fs::write(self.root.path().join("fork-out.json"), forked(machines)).unwrap();
    }

    fn cli_log(&self) -> Vec<String> {
        fs::read_to_string(self.root.path().join("bruny.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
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
    assert!(
        desktop
            .app
            .pool_acquire(None, None, false, false)
            .await
            .is_err()
    );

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

    let asked = app.pool_acquire(None, None, false, false).await.unwrap();
    assert_eq!(asked, PoolOutcome::NeedsConfirmation);
    assert_eq!(desktop.locks(), json!({}));
    let taken = app.pool_acquire(None, None, true, false).await.unwrap();
    assert_eq!(taken, acquired("worker-01"));
    let asked = app
        .pool_release("worker-01", false, false, false)
        .await
        .unwrap();
    assert_eq!(asked, PoolOutcome::NeedsConfirmation);
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-worker-01/actions"), 0);

    desktop.pausable("worker-01");
    let done = app
        .pool_release("worker-01", false, true, false)
        .await
        .unwrap();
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
        app.pool_acquire(None, None, false, false).await.unwrap(),
        leased("worker-02")
    );
    python(&lock_host, &["release", "worker-02", "laptop", "0"]);

    // It is paused, so it is resumed.
    let paused = vm("vm-worker-02", "worker-02", "stopped");
    desktop.bruny.on("/v1/vms", 200, page(vec![paused], None));
    desktop
        .bruny
        .on("/v1/vms/vm-worker-02/actions", 200, json!({}));
    let taken = app
        .pool_acquire(None, Some("tests"), false, false)
        .await
        .unwrap();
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
        .pool_acquire(Some("worker-01"), None, false, false)
        .await;
    assert!(taken.is_err());
    assert_eq!(desktop.locks(), json!({}));
}

#[tokio::test]
async fn an_unnamed_acquire_passes_over_a_worker_that_cannot_wake() {
    let desktop = Desktop::new("").await;
    desktop.fake_fork_cli();
    desktop.machines(&["worker-01", "worker-02"], "stopped");
    let actions = |name: &str| format!("/v1/vms/vm-{name}/actions");
    desktop.bruny.on(&actions("worker-01"), 400, json!({}));
    desktop.bruny.on(&actions("worker-02"), 400, json!({}));

    // None wakes: the first Worker's failure, and no Burst Fork.
    let failed = desktop.app.pool_acquire(None, None, false, true).await;
    let why = format!("{:#}", failed.unwrap_err());
    assert!(why.starts_with("could not wake worker-01: "), "{why}");
    assert_eq!(desktop.locks(), json!({}));
    assert!(desktop.cli_log().is_empty());

    desktop.bruny.on(&actions("worker-02"), 200, json!({}));
    let running = vm("vm-worker-02", "worker-02", "running");
    desktop.bruny.on("/v1/vms/vm-worker-02", 200, running);
    let taken = desktop.app.pool_acquire(None, None, false, false).await;
    assert_eq!(taken.unwrap(), acquired("worker-02"));
    assert!(desktop.locks().get("worker-01").is_none());
}

#[tokio::test]
async fn a_half_made_burst_fork_is_named_in_the_error() {
    let desktop = Desktop::new("lock-host").await;
    desktop.reachable_lock_host();
    desktop.machines(&["worker-01"], "running");
    fake_cli(
        &desktop.home().join("bin"),
        "if [ \"$1\" = fork ]; then echo 'gave up' >&2; exit 1; fi",
    );
    let failed = desktop.app.pool_burst_fork(None, false).await;
    let why = format!("{:#}", failed.unwrap_err());
    assert!(why.starts_with("could not finish forking burst-"), "{why}");
    assert!(why.contains("it may be running"), "{why}");
    assert!(why.ends_with("gave up"), "{why}");

    // An answer that lists no Machine says none was made; one that cannot be read does not.
    desktop.fake_fork_cli();
    desktop.fork_answer(&[]);
    let failed = desktop.app.pool_burst_fork(None, false).await;
    let why = format!("{:#}", failed.unwrap_err());
    assert!(why.starts_with("Bruny made no Machine"), "{why}");
    fs::write(desktop.home().join("fork-out.json"), "Forked.").unwrap();
    let failed = desktop.app.pool_burst_fork(None, false).await;
    let why = format!("{:#}", failed.unwrap_err());
    assert!(why.starts_with("could not finish forking burst-"), "{why}");

    // Made, but the lock host is lost before it can be leased.
    let ssh = desktop.home().join("path/ssh");
    let real = desktop.home().join("real-ssh");
    fs::rename(&ssh, &real).unwrap();
    let answered = desktop.home().join("answered");
    fake_executable(
        &ssh,
        &format!(
            "[ -e '{answered}' ] && exit 255\n: > '{answered}'\nexec '{real}' \"$@\"",
            answered = answered.display(),
            real = real.display(),
        ),
    );
    desktop.fork_answer(&[("vm-burst-1", "burst-1224-020000")]);
    let failed = desktop.app.pool_burst_fork(None, false).await;
    let why = format!("{:#}", failed.unwrap_err());
    assert!(
        why.starts_with("burst-1224-020000 is running but could not be leased"),
        "{why}"
    );
}

#[tokio::test]
async fn release_unlocks_only_a_machine_seen_paused_and_leaves_foreign_ones() {
    let desktop = Desktop::new("").await;
    desktop.machines(&["worker-01"], "running");
    let app = &desktop.app;
    desktop.leased_by("worker-01", "laptop");
    let refused = app
        .pool_release("worker-01", false, false, false)
        .await
        .unwrap();
    assert_eq!(refused, leased("worker-01"));
    assert!(desktop.bruny.requests().is_empty());

    desktop
        .bruny
        .on("/v1/vms/vm-worker-01/actions", 400, json!({}));
    assert!(
        app.pool_release("worker-01", true, false, false)
            .await
            .is_err()
    );
    assert_eq!(desktop.locks()["worker-01"]["host"], "laptop");

    desktop.pausable("worker-01");
    let done = app
        .pool_release("worker-01", true, false, false)
        .await
        .unwrap();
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
    assert!(
        matches!(outcome, PauseOutcome::SkippedForeignLease(l) if l.host.as_deref() == Some("laptop"))
    );
    let summary = app.pause_all(false).await.unwrap();
    assert_eq!(summary.paused, ["worker-02"]);
    assert_eq!(summary.skipped_foreign.len(), 1);
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-worker-01/actions"), 0);
}

/// Calls an MCP tool as an agent would.
async fn agent(app: &Arc<App>, name: &str, arguments: Value) -> anyhow::Result<String> {
    let tool = tools::core().into_iter().find(|tool| tool.name == name);
    (tool.unwrap().run)(app.clone(), arguments).await
}

/// The `code` of a failure that only the user can get past.
fn code(error: anyhow::Error) -> String {
    let error: Value = serde_json::from_str(&error.to_string()).unwrap();
    error["code"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn an_unreachable_lock_host_leaves_shared_machines_running_unless_included() {
    let burst = "burst-1224-020000";
    let desktop = Desktop::new("lock-host").await;
    desktop.unreachable_lock_host();
    desktop.machines(&["worker-01", burst, "calm-otter"], "running");
    desktop.pausable("calm-otter");
    let app = &desktop.app;
    app.refresh_fleet().await;

    // Another computer may hold either, so neither is paused unasked.
    let listed = app.foreign_leases().await;
    let listed: Vec<_> = listed.iter().map(|l| l.vm_name.as_str()).collect();
    assert_eq!(listed, ["worker-01", burst]);

    let outcome = app
        .pause_machine_pipeline("vm-worker-01", PauseOptions::default())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(outcome).unwrap(),
        json!({
            "kind": "skippedForeignLease",
            "vmId": "vm-worker-01",
            "vmName": "worker-01",
            "host": null,
            "label": "",
        })
    );
    for name in ["worker-01", burst] {
        let refused = agent(app, "pause_machine", json!({ "machine": name })).await;
        assert_eq!(code(refused.unwrap_err()), "desktop_confirmation_required");
        assert!(app.leases.is_leased(name).await, "{name}");
    }
    assert!(!app.leases.is_leased("calm-otter").await);

    let summary = app.pause_all(false).await.unwrap();
    assert_eq!(summary.paused, ["calm-otter"]);
    let skipped: Vec<_> = summary.skipped_foreign.iter().map(|l| &l.vm_name).collect();
    assert_eq!(skipped, ["worker-01", burst]);
    for name in ["worker-01", burst] {
        let action = format!("POST /v1/vms/vm-{name}/actions");
        assert_eq!(desktop.bruny.count(&action), 0, "{name}");
        desktop.pausable(name);
    }

    let summary = app.pause_all(true).await.unwrap();
    assert!(summary.skipped_foreign.is_empty() && summary.failed.is_empty());
    assert!(summary.paused.contains(&"worker-01".to_owned()));
    assert!(summary.paused.contains(&burst.to_owned()));
}

#[tokio::test]
async fn leases_that_cannot_be_read_hold_back_only_the_workers() {
    let desktop = Desktop::new("").await;
    let locks = AppPaths::under(desktop.home()).pool_lock_dir().to_owned();
    fs::create_dir_all(locks.parent().unwrap()).unwrap();
    fs::write(&locks, "not a directory").unwrap();
    desktop.machines(&["worker-01", "calm-otter"], "running");
    desktop.pausable("calm-otter");
    let app = &desktop.app;

    let refused = agent(app, "pause_machine", json!({ "machine": "worker-01" })).await;
    assert_eq!(code(refused.unwrap_err()), "desktop_confirmation_required");
    assert!(app.leases.is_leased("worker-01").await);

    let paused = agent(app, "pause_machine", json!({ "machine": "calm-otter" })).await;
    assert!(paused.unwrap().contains("paused"));
    assert!(!app.leases.is_leased("calm-otter").await);

    // With the pool off the Workers are Machines like any other.
    desktop.configure(|pool| pool.enabled = false);
    assert!(!app.leases.is_leased("worker-01").await);
    desktop.pausable("worker-01");
    let paused = agent(app, "pause_machine", json!({ "machine": "worker-01" })).await;
    assert!(paused.unwrap().contains("paused"));
}

#[tokio::test]
async fn release_asks_again_when_the_lock_host_is_lost_before_the_pause() {
    let desktop = Desktop::new("lock-host").await;
    let lock_host = desktop.reachable_lock_host();
    let ssh = desktop.home().join("path/ssh");
    let answered = desktop.home().join("answered");
    fs::rename(&ssh, desktop.home().join("real-ssh")).unwrap();
    fake_executable(
        &ssh,
        &format!(
            "[ -e '{answered}' ] && exit 255\n: > '{answered}'\nexec '{real}' \"$@\"",
            answered = answered.display(),
            real = desktop.home().join("real-ssh").display(),
        ),
    );
    python(
        &lock_host,
        &["acquire", "worker-01", "own", &host_short(), "ci", "600"],
    );
    desktop.machines(&["worker-01"], "running");

    let outcome = desktop
        .app
        .pool_release("worker-01", false, false, false)
        .await
        .unwrap();
    assert_eq!(outcome, PoolOutcome::NeedsConfirmation);
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-worker-01/actions"), 0);
}

#[tokio::test]
async fn an_agent_cannot_lease_a_burst_fork_to_have_release_delete_it() {
    let burst = "burst-1224-020000";
    let desktop = Desktop::new("").await;
    desktop.machines(&[burst], "running");
    let app = &desktop.app;
    // This install's own Burst Fork, whose Lease is gone.
    let owner = app.pool_owner().unwrap();
    app.store
        .update(|state| {
            state.tracked_bursts.insert(
                burst.into(),
                TrackedBurst {
                    vm_name: burst.into(),
                    vm_id: format!("vm-{burst}"),
                    owner,
                    created_at: DateTime::UNIX_EPOCH,
                },
            );
            Ok(())
        })
        .unwrap();

    let taken = agent(app, "pool_acquire", json!({ "worker": burst })).await;
    assert!(taken.is_err(), "{taken:?}");
    assert_eq!(desktop.locks(), json!({}));

    let refused = agent(app, "pool_release", json!({ "worker": burst })).await;
    assert_eq!(code(refused.unwrap_err()), "desktop_confirmation_required");
    let delete = format!("DELETE /v1/vms/vm-{burst}");
    assert_eq!(desktop.bruny.count(&delete), 0);
}

#[tokio::test]
async fn burst_fork_enforces_max_vm_cap_without_calling_bruny_fork() {
    let desktop = Desktop::new("").await;
    desktop.fake_fork_cli();
    desktop.configure(|pool| pool.max_vms = 2);
    desktop.machines(&["worker-01", "worker-02"], "running");

    let err = desktop
        .app
        .pool_burst_fork(Some("ci"), false)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("2/2"), "{err:#}");
    assert!(desktop.cli_log().is_empty());
    assert!(desktop.locks().as_object().unwrap().is_empty());
}

#[tokio::test]
async fn burst_fork_needs_confirmation_under_local_fallback() {
    let desktop = Desktop::new("lock-host").await;
    desktop.unreachable_lock_host();
    desktop.fake_fork_cli();
    desktop.machines(&["worker-01"], "running");
    let burst_name = "burst-1224-020000";
    desktop.fork_answer(&[("vm-burst-1", burst_name)]);

    let outcome = desktop
        .app
        .pool_burst_fork(Some("ci"), false)
        .await
        .unwrap();
    assert_eq!(outcome, PoolOutcome::NeedsConfirmation);
    assert!(desktop.cli_log().is_empty());
    assert_eq!(desktop.locks(), json!({}));

    let outcome = desktop.app.pool_burst_fork(Some("ci"), true).await.unwrap();
    assert_eq!(outcome, acquired(burst_name));
    assert_eq!(desktop.cli_log().len(), 1);
}

#[tokio::test]
async fn burst_fork_tracks_owner_pending_forks_and_acquires_lease_via_pool_acquire() {
    let stamp = DateTime::from_timestamp(now(), 0).unwrap();
    let expected_name = format!("burst-{}", stamp.format("%m%d-%H%M%S"));
    let expected_name = expected_name.as_str();
    let desktop = Desktop::with_clock("", FakeClock::new(stamp)).await;
    desktop.fake_fork_cli();
    desktop.configure(|pool| {
        pool.workers = vec!["worker-01".into()];
        pool.golden_snapshot = "dev-golden".into();
        pool.max_vms = 3;
    });
    desktop.machines(&["worker-01"], "running");
    desktop.leased_by("worker-01", "laptop");
    desktop.fork_answer(&[("vm-burst-1", expected_name)]);

    let outcome = desktop
        .app
        .pool_acquire(None, Some("agent-run"), false, true)
        .await
        .unwrap();
    assert_eq!(outcome, acquired(expected_name));
    assert_eq!(
        desktop.cli_log(),
        [format!(
            "fork dev-golden --snapshot --name {expected_name} --no-agent-logins --json"
        )]
    );

    let owner = desktop.app.pool_owner().unwrap();
    desktop.app.store.read(|state| {
        assert!(state.pending_forks.contains("vm-burst-1"));
        let tracked = state.tracked_bursts.get(expected_name).unwrap();
        assert_eq!(tracked.vm_id, "vm-burst-1");
        assert_eq!(tracked.vm_name, expected_name);
        assert_eq!(tracked.owner, owner);
        assert_eq!(tracked.created_at, stamp);
    });
    let lease = &desktop.locks()[expected_name];
    assert_eq!(lease["owner"], owner);
    assert_eq!(lease["host"], host_short());
    assert_eq!(lease["label"], "agent-run");
}

#[tokio::test]
async fn release_auto_deletes_tracked_owned_burst_fork_after_restart() {
    let stamp = DateTime::from_timestamp(now(), 0).unwrap();
    let burst_name = format!("burst-{}", stamp.format("%m%d-%H%M%S"));
    let burst_name = burst_name.as_str();
    let desktop = Desktop::with_clock("", FakeClock::new(stamp)).await;
    desktop.fake_fork_cli();
    desktop.machines(&["worker-01"], "running");
    desktop.fork_answer(&[("vm-burst-1", burst_name)]);

    let created = desktop
        .app
        .pool_burst_fork(Some("ci"), false)
        .await
        .unwrap();
    assert_eq!(created, acquired(burst_name));

    // Simulate an app restart by reopening Store/App from disk.
    let restarted = open(desktop.home());
    assert_eq!(restarted.setup().await.auth, AuthState::SignedIn);
    let burst_vm = vm("vm-burst-1", burst_name, "running");
    desktop
        .bruny
        .then("/v1/vms", 200, page(vec![burst_vm.clone()], None));
    desktop.bruny.on("/v1/vms", 200, page(vec![], None));
    desktop.bruny.on("/v1/vms/vm-burst-1", 200, burst_vm);

    let released_outcome = restarted
        .pool_release(burst_name, false, false, false)
        .await
        .unwrap();
    assert_eq!(released_outcome, released(burst_name));
    assert_eq!(desktop.bruny.count("DELETE /v1/vms/vm-burst-1"), 1);
    assert_eq!(desktop.locks(), json!({}));
    restarted.store.read(|state| {
        assert!(!state.tracked_bursts.contains_key(burst_name));
        assert!(!state.pending_forks.contains("vm-burst-1"));
        assert!(state.pending_deletes.is_empty());
    });
}

#[tokio::test]
async fn release_requires_confirmation_for_untracked_or_foreign_burst_machines() {
    let desktop = Desktop::new("").await;
    let this_host = host_short();
    let this_owner = desktop.app.pool_owner().unwrap();

    // 1. Untracked Machine named `burst-manual` leased by THIS install's owner.
    desktop.machines(&["burst-manual"], "running");
    python(
        desktop.home(),
        &[
            "acquire",
            "burst-manual",
            &this_owner,
            &this_host,
            "ci",
            "600",
        ],
    );
    let outcome = desktop
        .app
        .pool_release("burst-manual", false, false, false)
        .await
        .unwrap();
    assert!(
        matches!(&outcome, PoolOutcome::ConfirmBurstDelete { worker, .. } if worker == "burst-manual"),
        "{outcome:?}"
    );
    assert_eq!(desktop.bruny.count("DELETE /v1/vms/vm-burst-manual"), 0);
    assert_eq!(desktop.locks()["burst-manual"]["owner"], this_owner);

    // 2. Tracked Burst Fork whose Lease `owner` belongs to another caller on the same host.
    let burst_foreign = "burst-1224-030000";
    desktop
        .app
        .store
        .update(|state| {
            state.tracked_bursts.insert(
                burst_foreign.into(),
                t3bruny_lib::store::TrackedBurst {
                    vm_name: burst_foreign.into(),
                    vm_id: format!("vm-{burst_foreign}"),
                    owner: this_owner.clone(),
                    created_at: DateTime::UNIX_EPOCH,
                },
            );
            Ok(())
        })
        .unwrap();
    desktop.machines(&["burst-manual", burst_foreign], "running");
    python(
        desktop.home(),
        &[
            "acquire",
            burst_foreign,
            "other-owner",
            &this_host,
            "cli",
            "600",
        ],
    );
    let outcome = desktop
        .app
        .pool_release(burst_foreign, false, false, false)
        .await
        .unwrap();
    assert!(
        matches!(&outcome, PoolOutcome::ConfirmBurstDelete { worker, .. } if worker == burst_foreign),
        "{outcome:?}"
    );
    assert_eq!(
        desktop
            .bruny
            .count(&format!("DELETE /v1/vms/vm-{burst_foreign}")),
        0
    );

    // 3. Tracked Burst Fork whose persisted tracking owner differs from caller owner.
    let burst_other_owner = "burst-1224-040000";
    desktop
        .app
        .store
        .update(|state| {
            state.tracked_bursts.insert(
                burst_other_owner.into(),
                t3bruny_lib::store::TrackedBurst {
                    vm_name: burst_other_owner.into(),
                    vm_id: format!("vm-{burst_other_owner}"),
                    owner: "t3bruny:different".into(),
                    created_at: DateTime::UNIX_EPOCH,
                },
            );
            Ok(())
        })
        .unwrap();
    desktop.machines(
        &["burst-manual", burst_foreign, burst_other_owner],
        "running",
    );
    python(
        desktop.home(),
        &[
            "acquire",
            burst_other_owner,
            &this_owner,
            &this_host,
            "ci",
            "600",
        ],
    );
    let outcome = desktop
        .app
        .pool_release(burst_other_owner, false, false, false)
        .await
        .unwrap();
    assert!(
        matches!(&outcome, PoolOutcome::ConfirmBurstDelete { worker, .. } if worker == burst_other_owner),
        "{outcome:?}"
    );
    assert_eq!(
        desktop
            .bruny
            .count(&format!("DELETE /v1/vms/vm-{burst_other_owner}")),
        0
    );

    // 4. Tracked Burst Fork with no active Lease.
    let burst_unleased = "burst-1224-050000";
    desktop
        .app
        .store
        .update(|state| {
            state.tracked_bursts.insert(
                burst_unleased.into(),
                t3bruny_lib::store::TrackedBurst {
                    vm_name: burst_unleased.into(),
                    vm_id: format!("vm-{burst_unleased}"),
                    owner: this_owner.clone(),
                    created_at: DateTime::UNIX_EPOCH,
                },
            );
            Ok(())
        })
        .unwrap();
    desktop.machines(
        &[
            "burst-manual",
            burst_foreign,
            burst_other_owner,
            burst_unleased,
        ],
        "running",
    );
    let outcome = desktop
        .app
        .pool_release(burst_unleased, false, false, false)
        .await
        .unwrap();
    assert!(
        matches!(&outcome, PoolOutcome::ConfirmBurstDelete { worker, .. } if worker == burst_unleased),
        "{outcome:?}"
    );
    assert_eq!(
        desktop
            .bruny
            .count(&format!("DELETE /v1/vms/vm-{burst_unleased}")),
        0
    );

    // 5. Explicit confirmation deletes the untracked `burst-manual` and releases its Lease.
    let manual_vm = vm("vm-burst-manual", "burst-manual", "running");
    desktop
        .bruny
        .then("/v1/vms", 200, page(vec![manual_vm.clone()], None));
    desktop.bruny.on("/v1/vms", 200, page(vec![], None));
    desktop.bruny.on("/v1/vms/vm-burst-manual", 200, manual_vm);
    let confirmed = desktop
        .app
        .pool_release("burst-manual", false, false, true)
        .await
        .unwrap();
    assert_eq!(confirmed, released("burst-manual"));
    assert_eq!(desktop.bruny.count("DELETE /v1/vms/vm-burst-manual"), 1);
    assert!(desktop.locks().get("burst-manual").is_none());
}
