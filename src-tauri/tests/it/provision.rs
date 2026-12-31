//! `provision.sh` really runs here, in a folder that stands for the machine: its home, and a PATH
//! with nothing but fakes and harmless tools.

use crate::support::{KEY, MockBruny, fake_cli, fake_executable, until, vm};
use async_trait::async_trait;
use chrono::DateTime;
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::app::{App, AuthState};
use t3bruny_lib::bruny::{AuthEnv, Vm};
use t3bruny_lib::catalog::StarterPackage;
use t3bruny_lib::clock::FakeClock;
use t3bruny_lib::contracts::NoPoolLeaseGuard;
use t3bruny_lib::launchers::{LaunchSpec, LauncherError, LauncherRunner};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::provision::NewMachine;
use t3bruny_lib::store::MachineRecord;

pub(crate) const OLD: &str = "0.1.17";
pub(crate) const DESKTOP: &str = "0.1.18-nightly.20261223.6670";
const NEWER: &str = "0.1.18-nightly.20261224.10001";

/// `exec` runs in the machine's folder, which a machine must have to be reached.
const BRUNY: &str = r#"
    root=$(dirname "$(dirname "$0")")
    echo "$*" | head -n 1 >> "$root/bruny.log"
    case "$1" in
    create) cat "$root/created.json" ;;
    snapshot) cat "$root/snapshot-$2.json" ;;
    fork) cat "$root/forked.json" ;;
    restore) [ ! -e "$root/restore-fails" ] || { echo "no such snapshot" >&2; exit 1; } ;;
    exec)
        [ "$2" = --no-wake ] && [ "$4" = -- ] || exit 64
        export M="$root/machines/$3"
        cd "$M" || exit 1
        case "$5" in *ssh_host_*) echo "ssh-ed25519 AAAAkey-of-$3 root@$3"; exit ;; esac
        exec env -i HOME="$M/home" M="$M" PATH="$M/bin" XDG_RUNTIME_DIR="$M" sh -c "$5" ;;
    esac"#;

const TOOLS: [&str; 22] = [
    "awk", "bash", "cat", "chmod", "cmp", "cp", "cut", "dirname", "env", "grep", "head", "id",
    "mkdir", "mktemp", "rm", "sed", "seq", "sh", "tail", "tar", "touch", "wc",
];

/// Starting gives a server without an id a new one, as T3 does.
const SYSTEMCTL: &str = r#"
    [ "$2" = is-active ] && { [ -e "$M/active" ]; exit; }
    [ "$2" = daemon-reload ] && exit
    echo "$2" >> "$M/log"
    rm -f "$M/active"
    [ "$2" = stop ] && exit
    id="$HOME/.t3/userdata/environment-id"
    mkdir -p "$(dirname "$id")"
    [ -e "$id" ] || echo "env-of-$(dirname "$HOME" | sed 's#.*/##')-$(wc -l < "$M/log" | sed 's/ //g')" > "$id"
    cp "$M/cli-version" "$M/running"
    if grep -q '^T3CODE_HOST=127.0.0.1$' "$HOME/.t3/service.env"; then echo 127.0.0.1 > "$M/host"; fi
    touch "$M/active""#;

const T3: &str = r#"
    case "$*" in
    --version) echo "t3 v$(cat "$M/cli-version")" ;;
    "service install"*) echo "t3 $*" >> "$M/log" ;;
    *t3bruny-probe*) echo probe-token ;;
    "auth session issue"*) echo "$*" >> "$M/tokens"; echo "token-$(wc -l < "$M/tokens" | sed 's/ //g')" ;;
    *) echo "t3 $*" >> "$M/log"; exit 1 ;;
    esac"#;

const CURL: &str = r#"
    case "$*" in
    *install.sh*)
        while [ "$1" != -o ]; do shift; done
        cat > "$2" <<'INSTALL'
echo "download $T3CODE_VERSION" >> "$M/log"
mkdir -p "$T3CODE_INSTALL_BIN_DIR"
cp "$M/t3" "$T3CODE_INSTALL_BIN_DIR/t3"
case "$T3CODE_INSTALL_BIN_DIR" in */.local/bin) echo "${T3CODE_VERSION:-0.2.0}" > "$M/cli-version" ;; esac
[ ! -e "$M/busy-after-download" ] || cp "$M/busy-after-download" "$M/shell"
INSTALL
        ;;
    *.well-known*)
        [ -e "$M/active" ] || exit 7
        printf '{"environmentId":"%s","serverVersion":"%s","label":"x"}' \
            "$(cat "$HOME/.t3/userdata/environment-id")" "$(cat "$M/running")" ;;
    *orchestration/shell*) grep -q probe-token && cat "$M/shell" ;;
    esac"#;

/// apt's lock is held for as many tries as `$M/apt-locked` has lines.
const SUDO: &str = r#"
    case "$*" in
    "install -m 644 "*) cat "$4" > "$M/machine-info" ;;
    *apt-get*)
        echo apt >> "$M/apt"
        [ "$(wc -l < "$M/apt")" -gt "$(wc -l < "$M/apt-locked")" ] || { echo "Could not get lock" >&2; exit 100; }
        case "$*" in *"install -y"*) cp "$M/curl" "$M/bin/curl" ;; esac ;;
    *) exit 1 ;;
    esac"#;

pub(crate) struct Desktop {
    pub(crate) bruny: MockBruny,
    pub(crate) root: tempfile::TempDir,
    pub(crate) clock: Arc<FakeClock>,
    pub(crate) app: Arc<App>,
    /// What the UI was told of `provisioning`.
    pub(crate) told: Arc<Mutex<Vec<Value>>>,
}

impl Desktop {
    pub(crate) async fn new() -> Self {
        let bruny = MockBruny::start().await;
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(root.path());
        std::fs::create_dir_all(paths.bruny_cli_config().parent().unwrap()).unwrap();
        let config = json!({ "url": bruny.url, "api_key": KEY });
        std::fs::write(paths.bruny_cli_config(), config.to_string()).unwrap();
        fake_cli(&root.path().join("bin"), BRUNY);
        let clock = FakeClock::new(DateTime::UNIX_EPOCH);
        let told = Arc::new(Mutex::new(Vec::new()));
        let telling = told.clone();
        let app = App::new(
            paths,
            AuthEnv::default(),
            clock.clone(),
            Arc::new(NoPoolLeaseGuard),
            Box::new(move |topic, value| {
                if topic == "provisioning" {
                    telling.lock().unwrap().push(value);
                }
            }),
        )
        .unwrap();
        assert_eq!(app.setup().await.auth, AuthState::SignedIn);
        let desktop = Self {
            bruny,
            root,
            clock,
            app,
            told,
        };
        desktop.set_version(DESKTOP);
        desktop
    }

    pub(crate) fn set_version(&self, version: &str) {
        let t3 = AppPaths::under(self.root.path()).t3_desktop_cli();
        fake_executable(&t3, &format!("echo 't3 v{version}'"));
    }

    /// A running machine with nothing of T3 Code.
    pub(crate) fn plain(&self, id: &str, name: &str) -> Machine {
        self.bruny
            .on(&format!("/v1/vms/{id}"), 200, vm(id, name, "running"));
        let dir = self.root.path().join("machines").join(name);
        for (tool, script) in [
            ("systemctl", SYSTEMCTL),
            ("sudo", SUDO),
            ("curl", CURL),
            ("sleep", "exit 0"),
            (
                "ss",
                r#"[ ! -e "$M/active" ] || echo "LISTEN 0 511 $(cat "$M/host"):3773 0.0.0.0:*""#,
            ),
        ] {
            fake_executable(&dir.join("bin").join(tool), script);
        }
        for tool in TOOLS {
            let real = ["/bin", "/usr/bin"]
                .map(|dir| Path::new(dir).join(tool))
                .into_iter()
                .find(|path| path.exists())
                .unwrap_or_else(|| panic!("no {tool}"));
            std::os::unix::fs::symlink(real, dir.join("bin").join(tool)).unwrap();
        }
        fake_executable(&dir.join("t3"), T3);
        fake_executable(&dir.join("curl"), CURL);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let machine = Machine {
            vm: serde_json::from_value(vm(id, name, "running")).unwrap(),
            dir,
        };
        machine.write("shell", r#"{"threads":[]}"#);
        machine.write("host", "0.0.0.0\n");
        machine.write("apt-locked", "");
        machine
    }

    /// A running machine whose T3 server someone set up by hand, open to the network.
    pub(crate) fn with_t3(
        &self,
        id: &str,
        name: &str,
        version: &str,
        environment_id: &str,
    ) -> Machine {
        let machine = self.plain(id, name);
        fake_executable(&machine.dir.join("home/.local/bin/t3"), T3);
        for (file, contents) in [
            ("cli-version", version),
            ("running", version),
            ("active", ""),
            ("home/.t3/service.env", "# mine\nT3CODE_LOG_LEVEL=Debug\n"),
            ("home/.t3/userdata/environment-id", environment_id),
            ("home/.t3/userdata/secrets/server-signing-key.bin", "key"),
            ("home/.t3/userdata/secrets/cloud-relay-url.bin", "relay"),
            ("home/.t3/userdata/secrets/other.bin", "other"),
        ] {
            machine.write(file, contents);
        }
        machine
    }

    pub(crate) fn record(&self, vm_id: &str) -> MachineRecord {
        self.app.store.read(|state| state.machines[vm_id].clone())
    }

    pub(crate) fn token(&self, vm_id: &str) -> String {
        self.record(vm_id).upstream_token.unwrap().0
    }

    pub(crate) fn bruny_log(&self) -> String {
        std::fs::read_to_string(self.root.path().join("bruny.log")).unwrap_or_default()
    }

    pub(crate) fn known_hosts(&self) -> String {
        std::fs::read_to_string(self.app.transport.identity.known_hosts_file()).unwrap()
    }

    /// Puts a recording in the cache and answers whether one is there.
    pub(crate) fn recording(&self, vm_id: &str) -> PathBuf {
        let file = AppPaths::under(self.root.path())
            .recordings_dir(vm_id)
            .join("shell.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{}").unwrap();
        file
    }
}

pub(crate) struct Machine {
    pub(crate) vm: Vm,
    pub(crate) dir: PathBuf,
}

impl Machine {
    pub(crate) fn write(&self, file: &str, contents: &str) {
        let file = self.dir.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, contents).unwrap();
    }

    pub(crate) fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.dir.join(file)).unwrap_or_default()
    }

    pub(crate) fn has(&self, file: &str) -> bool {
        self.dir.join(file).exists()
    }

    pub(crate) fn work(&self) {
        self.write("shell", r#"{"threads":[{"id":"t","activeRunId":"run-1"}]}"#);
    }

    /// Downloads wait until the test writes `go`.
    pub(crate) fn hold_downloads(&self) {
        let wait = r#"case "$*" in *install.sh*)
            while [ ! -e "$M/go" ]; do /bin/sleep 0.02; done ;; esac"#;
        fake_executable(&self.dir.join("bin/curl"), &format!("{wait}\n{CURL}"));
    }

    fn rest(&self) {
        self.write("shell", r#"{"threads":[]}"#);
    }

    /// Every file in it that has `text`.
    fn files_with(&self, text: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut dirs = vec![self.dir.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_symlink() {
                    continue;
                }
                if path.is_dir() {
                    dirs.push(path);
                } else if String::from_utf8_lossy(&std::fs::read(&path).unwrap()).contains(text) {
                    found.push(path);
                }
            }
        }
        found
    }
}

#[tokio::test]
async fn enabling_t3_code_leaves_the_machine_as_bruny_has_it() {
    let desktop = Desktop::new().await;
    let machine = desktop.plain("vm-1", "calm-otter");
    let mut own = vm("vm-1", "calm-otter", "running");
    own["idle_pause_minutes"] = json!(25);
    own["auto_wake"] = json!(false);
    desktop.bruny.on("/v1/vms/vm-1", 200, own);

    desktop.app.enable_t3_code("vm-1", false).await.unwrap();

    let record = desktop.record("vm-1");
    assert_eq!(record.local_port, 42700);
    assert_eq!(record.t3_server_version.as_deref(), Some(DESKTOP));
    assert!(record.environment_id.unwrap().starts_with("env-of-"));
    assert_eq!(desktop.token("vm-1"), "token-1");
    assert_eq!(
        machine.read("log"),
        format!("download {DESKTOP}\nt3 service install\nrestart\n")
    );
    assert_eq!(
        machine.read("home/.t3/service.env"),
        "T3CODE_HOST=127.0.0.1\nT3CODE_PORT=3773\nT3CODE_LAN=false\n"
    );
    assert_eq!(
        machine.read("machine-info"),
        "PRETTY_HOSTNAME=\"calm-otter\"\n"
    );
    assert!(
        machine
            .read("home/.ssh/authorized_keys")
            .ends_with(" t3bruny\n")
    );
    assert_eq!(
        desktop.known_hosts(),
        "t3bruny-vm-1 ssh-ed25519 AAAAkey-of-calm-otter\n"
    );
    assert_eq!(machine.files_with("abx_"), [] as [PathBuf; 0]);
    // Bruny was only read from, and nothing could have woken the machine.
    assert!(
        desktop
            .bruny
            .requests()
            .iter()
            .all(|r| r.starts_with("GET "))
    );
    assert!(
        desktop
            .bruny_log()
            .lines()
            .all(|l| l.starts_with("exec --no-wake "))
    );

    let told = desktop.told.lock().unwrap().clone();
    let steps: Vec<_> = told.iter().map(|t| &t["machines"][0]["step"]).collect();
    assert_eq!(steps.first().unwrap(), &&json!("connecting"));
    assert_eq!(told.last().unwrap()["machines"], json!([]));
    assert_eq!(told.last().unwrap()["desktopVersion"], json!(DESKTOP));
    // The token stays in the backend.
    assert!(
        !serde_json::to_string(&desktop.app.fleet())
            .unwrap()
            .contains("token-1")
    );
    assert!(!format!("{:?}", desktop.record("vm-1")).contains("token-1"));

    // Again: same port, token and identity.
    let before = desktop.record("vm-1");
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    assert_eq!(desktop.record("vm-1"), before);
    assert_eq!(machine.read("log").matches("download").count(), 1);
}

#[tokio::test]
async fn t3_code_can_reach_the_machine_as_soon_as_it_is_set_up() {
    let desktop = Desktop::new().await;
    desktop.plain("vm-1", "calm-otter");
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let store = &desktop.app.store;
    store.add_machine("vm-1", "calm-otter").unwrap();
    let set_port = |state: &mut t3bruny_lib::store::State| {
        state.machines.get_mut("vm-1").unwrap().local_port = port;
        Ok(())
    };
    store.update(set_port).unwrap();

    desktop.app.enable_t3_code("vm-1", false).await.unwrap();

    assert!(desktop.app.proxies.machine("vm-1").is_some());
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
}

#[tokio::test]
async fn without_the_desktop_app_the_latest_release_is_installed() {
    let desktop = Desktop::new().await;
    desktop.plain("vm-1", "calm-otter");
    std::fs::remove_file(AppPaths::under(desktop.root.path()).t3_desktop_cli()).unwrap();
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    let version = desktop.record("vm-1").t3_server_version;
    assert_eq!(version.as_deref(), Some("0.2.0"));
}

#[tokio::test]
async fn setup_outlasts_a_starter_package_holding_apt() {
    let desktop = Desktop::new().await;
    let machine = desktop.plain("vm-1", "calm-otter");
    std::fs::remove_file(machine.dir.join("bin/curl")).unwrap();
    // Only probing runs before `ensure_tools`, and does without curl.
    machine.write("apt-locked", "1\n2\n3\n");
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    assert_eq!(machine.read("apt").lines().count(), 5);
    assert!(desktop.record("vm-1").t3_server_version.is_some());
}

#[tokio::test]
async fn a_paused_machine_is_neither_woken_nor_touched() {
    let desktop = Desktop::new().await;
    let machine = desktop.plain("vm-1", "calm-otter");
    let paused = vm("vm-1", "calm-otter", "stopped");
    desktop.bruny.on("/v1/vms/vm-1", 200, paused);
    let error = desktop.app.enable_t3_code("vm-1", false).await.unwrap_err();
    assert_eq!(error.to_string(), "calm-otter is not running");
    assert_eq!(
        (desktop.bruny_log(), machine.read("log")),
        Default::default()
    );
    let told = desktop.told.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        told["machines"][0]["error"],
        json!("calm-otter is not running")
    );
    assert!(desktop.app.store.read(|state| state.machines.is_empty()));
}

#[tokio::test]
async fn a_setup_given_up_halfway_can_be_tried_again() {
    let desktop = Desktop::new().await;
    desktop.plain("vm-1", "calm-otter");
    let setup = desktop.app.enable_t3_code("vm-1", false);
    assert!(setup.now_or_never().is_none(), "dropped at its first wait");
    let told = desktop.told.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        told["machines"][0]["error"],
        json!("T3 Code setup was interrupted. Try again.")
    );
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
}

#[tokio::test]
async fn a_newer_server_is_replaced_only_when_asked() {
    let desktop = Desktop::new().await;
    let machine = desktop.with_t3("vm-1", "calm-otter", NEWER, "env-1");
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    let record = desktop.record("vm-1");
    assert_eq!(record.t3_server_version.as_deref(), Some(NEWER));
    assert_eq!(record.environment_id.as_deref(), Some("env-1"));
    assert!(!machine.read("log").contains("download"));
    // It listened on the network before, and its other settings are kept.
    assert_eq!(machine.read("host"), "127.0.0.1\n");
    assert!(
        machine
            .read("home/.t3/service.env")
            .starts_with("# mine\nT3CODE_LOG_LEVEL=Debug\n")
    );

    desktop.app.enable_t3_code("vm-1", true).await.unwrap();
    let version = desktop.record("vm-1").t3_server_version;
    assert_eq!(version.as_deref(), Some(DESKTOP));
    assert!(
        machine
            .read("log")
            .contains("t3 service install --allow-downgrade\n")
    );
}

#[tokio::test]
async fn waking_updates_t3_once_no_agent_works_and_drops_recordings() {
    let desktop = Desktop::new().await;
    desktop.set_version(OLD);
    let machine = desktop.with_t3("vm-1", "calm-otter", OLD, "env-1");
    desktop.bruny.on("/v1/vms/vm-1/actions", 200, json!({}));
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    let token = desktop.token("vm-1");
    let recording = desktop.recording("vm-1");
    let log = machine.read("log");

    // The same version: nothing to do, and the machine is not even asked.
    let asked = desktop.bruny_log();
    desktop.app.wake_machine("vm-1").await.unwrap();
    assert_eq!(desktop.bruny_log(), asked);

    desktop.set_version(DESKTOP);
    machine.work();
    desktop.app.wake_machine("vm-1").await.unwrap();
    assert_eq!(machine.read("log"), log, "the agent was interrupted");
    let error = desktop.app.enable_t3_code("vm-1", true).await.unwrap_err();
    assert!(error.to_string().contains("An agent is working"));
    assert_eq!(machine.read("log"), log);
    assert_eq!(
        desktop.record("vm-1").t3_server_version.as_deref(),
        Some(OLD)
    );
    assert!(recording.exists());

    // An agent that starts during the download is not interrupted either.
    machine.rest();
    let busy = r#"{"threads":[{"id":"t","status":"running"}]}"#;
    machine.write("busy-after-download", busy);
    desktop.app.wake_machine("vm-1").await.unwrap();
    assert_eq!(machine.read("log"), format!("{log}download {DESKTOP}\n"));
    assert_eq!(machine.read("running"), OLD);

    std::fs::remove_file(machine.dir.join("busy-after-download")).unwrap();
    machine.rest();
    desktop.app.wake_machine("vm-1").await.unwrap();
    let record = desktop.record("vm-1");
    assert_eq!(record.t3_server_version.as_deref(), Some(DESKTOP));
    assert_eq!(record.environment_id.as_deref(), Some("env-1"));
    assert!(record.cache_stale && !recording.exists());
    assert_eq!(desktop.token("vm-1"), token);
}

pub(crate) struct NoTerminal;

#[async_trait]
impl LauncherRunner for NoTerminal {
    async fn spawn(&self, _: LaunchSpec) -> Result<(), LauncherError> {
        Ok(())
    }

    async fn open_url(&self, _: &str) -> Result<(), LauncherError> {
        Ok(())
    }
}

#[tokio::test]
async fn what_does_not_use_t3_code_does_not_wait_for_its_update() {
    let desktop = Desktop::new().await;
    desktop.set_version(OLD);
    let machine = desktop.with_t3("vm-1", "calm-otter", OLD, "env-1");
    desktop.bruny.on("/v1/vms/vm-1/actions", 200, json!({}));
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    let log = machine.read("log");
    desktop.set_version(DESKTOP);
    desktop.app.launchers.set_runner(Arc::new(NoTerminal));
    machine.hold_downloads();
    let local = tempfile::tempdir().unwrap();
    std::fs::write(local.path().join("a.txt"), "x").unwrap();
    let version = || desktop.record("vm-1").t3_server_version.unwrap();
    let paused = || vm("vm-1", "calm-otter", "stopped");
    let app = &desktop.app;

    let use_it = async {
        desktop.bruny.then("/v1/vms/vm-1", 200, paused());
        app.launch_bruny_desktop("vm-1").await.unwrap();
        // The update asks for the Machine too, and would take the answer meant for the push.
        until("the update to start", || {
            let told = desktop.told.lock().unwrap();
            told.last().unwrap()["machines"][0]["step"] == "installing"
        })
        .await;
        desktop.bruny.then("/v1/vms/vm-1", 200, paused());
        let push = app.push_folder("vm-1", local.path(), Some("work/x"), &[], false);
        push.await.unwrap();
        desktop.bruny.then("/v1/vms/vm-1", 200, paused());
        let pull = app.pull_folder("vm-1", "work/x/", local.path(), false);
        pull.await.unwrap();
    };
    let done = tokio::time::timeout(Duration::from_secs(20), use_it).await;
    done.expect("nothing should wait for the update");
    assert_eq!(desktop.bruny.count("POST /v1/vms/vm-1/actions"), 3);
    assert_eq!(version(), OLD);

    machine.write("go", "");
    until("the update", || version() == DESKTOP).await;
    let update = machine.read("log")[log.len()..].to_owned();
    assert_eq!(update.matches("restart\n").count(), 1, "{update}");

    // A failed update is shown, though nothing waited for it.
    desktop.set_version(NEWER);
    fake_executable(&machine.dir.join("bin/curl"), "exit 22");
    desktop.bruny.then("/v1/vms/vm-1", 200, paused());
    app.launch_bruny_desktop("vm-1").await.unwrap();
    until("the failure", || {
        let told = desktop.told.lock().unwrap();
        told.last().unwrap()["machines"][0]["error"].is_string()
    })
    .await;
}

#[tokio::test]
async fn an_open_server_at_work_is_not_paired() {
    let desktop = Desktop::new().await;
    let machine = desktop.with_t3("vm-1", "calm-otter", DESKTOP, "env-1");
    machine.work();
    let error = desktop.app.enable_t3_code("vm-1", false).await.unwrap_err();
    assert!(error.to_string().contains("An agent is working"));
    assert_eq!(machine.read("log"), "");
    assert!(desktop.app.store.read(|state| state.machines.is_empty()));
}

#[tokio::test]
async fn a_fork_gets_an_identity_of_its_own() {
    const SECRETS: &str = "home/.t3/userdata/secrets";
    let desktop = Desktop::new().await;
    let original = desktop.with_t3("vm-1", "calm-otter", DESKTOP, "env-1");
    let fork = desktop.with_t3("vm-2", "calm-otter-fork", DESKTOP, "env-1");
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    desktop.app.enable_t3_code("vm-2", false).await.unwrap();

    assert_eq!(
        desktop.record("vm-1").environment_id.as_deref(),
        Some("env-1")
    );
    let copied = desktop.record("vm-2").environment_id.unwrap();
    assert!(copied.starts_with("env-of-calm-otter-fork"), "{copied}");
    for (machine, kept) in [(&original, true), (&fork, false)] {
        assert_eq!(
            machine.has(&format!("{SECRETS}/server-signing-key.bin")),
            kept
        );
        assert_eq!(machine.has(&format!("{SECRETS}/cloud-relay-url.bin")), kept);
        assert!(machine.has(&format!("{SECRETS}/other.bin")));
        // That would sign the original out of T3 Connect.
        assert!(!machine.read("log").contains("t3 connect"));
    }
    let known = desktop.known_hosts();
    assert!(known.contains("t3bruny-vm-1 ssh-ed25519 AAAAkey-of-calm-otter\n"));
    assert!(known.contains("t3bruny-vm-2 ssh-ed25519 AAAAkey-of-calm-otter-fork\n"));

    // Set up again it is no double, and keeps what it got.
    let settled = desktop.record("vm-2");
    desktop.app.enable_t3_code("vm-2", false).await.unwrap();
    assert_eq!(desktop.record("vm-2"), settled);

    // A fork of a machine this app never knew, even with a copied turn in it.
    let stray_fork = desktop.with_t3("vm-3", "brave-heron", DESKTOP, "env-9");
    stray_fork.work();
    stray_fork.write("host", "127.0.0.1\n");
    desktop
        .app
        .ensure_unique_t3_identity(&stray_fork.vm, true)
        .await
        .unwrap();
    let id = desktop.record("vm-3").environment_id.unwrap();
    assert!(id.starts_with("env-of-brave-heron"), "{id}");
}

#[tokio::test]
async fn new_machines_are_ordered_from_the_cli_and_then_set_up() {
    let desktop = Desktop::new().await;
    let machine = desktop.plain("vm-1", "calm-otter");
    let starting = vm("vm-1", "calm-otter", "creating");
    desktop.bruny.then("/v1/vms/vm-1", 200, starting.clone());
    std::fs::write(
        desktop.root.path().join("created.json"),
        starting.to_string(),
    )
    .unwrap();
    let new = NewMachine {
        name: Some("calm-otter".into()),
        region: "kul1".into(),
        plan: "medium-8g".into(),
        image: "debian-13-desktop".into(),
        starter: Some(StarterPackage::Laravel),
        enable_t3_code: true,
    };

    let created = desktop.app.create_machine(new.clone()).await.unwrap();
    assert_eq!((&*created.id, &*created.name), ("vm-1", "calm-otter"));
    assert_eq!(
        desktop.bruny_log().lines().next().unwrap(),
        "create --starter laravel --no-wait --json --region kul1 --size medium-8g \
         --image debian-13-desktop calm-otter"
    );
    until("T3 Code to be set up", || {
        desktop.clock.advance(Duration::from_secs(5));
        desktop
            .app
            .store
            .read(|state| state.machines.contains_key("vm-1"))
    })
    .await;
    assert!(machine.has("active"));
    assert_eq!(
        desktop.told.lock().unwrap()[0]["machines"][0]["step"],
        json!("starting")
    );

    // Without T3 Code or a Starter Package it is only ordered.
    let plain = NewMachine {
        name: None,
        starter: None,
        enable_t3_code: false,
        ..new.clone()
    };
    desktop.app.create_machine(plain).await.unwrap();
    assert_eq!(
        desktop.bruny_log().lines().last().unwrap(),
        "create --no-wait --json --region kul1 --size medium-8g --image debian-13-desktop"
    );
    let flag = NewMachine {
        name: Some("--from=x".into()),
        ..new
    };
    assert!(desktop.app.create_machine(flag).await.is_err());
}
