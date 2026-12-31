use crate::support::{MockBruny, fake_cli, fake_executable, until, vm};
use async_trait::async_trait;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use t3bruny_lib::bruny::{BrunyCli, BrunyRestClient, Vm};
use t3bruny_lib::contracts::{Transport, TransportError};
use t3bruny_lib::paths::AppPaths;
use t3bruny_lib::transport::{BrunyAccess, PrivateSshTunnel, SshIdentity};

const HOST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHostKeyOne";

/// An `ssh` that notes its arguments and, like the real one, has a child of its own. That child
/// listens on the local port of `-L`, which is then confirmed on stdout.
const FORWARD: &str = r#"
    printf '%s\n' "$@" > "$0.args"
    while [ "$1" != -L ]; do shift; done
    port=${2#127.0.0.1:}; port=${port%%:*}
    nc -lk 127.0.0.1 "$port" >/dev/null &
    echo "$$ $!" >> "$0.pids"
    until nc -z 127.0.0.1 "$port"; do sleep 0.02; done
    echo forwarding
    wait"#;

struct SignedIn(Arc<BrunyRestClient>, BrunyCli);

#[async_trait]
impl BrunyAccess for SignedIn {
    async fn bruny(&self) -> Option<(Arc<BrunyRestClient>, BrunyCli)> {
        Some((self.0.clone(), self.1.clone()))
    }
}

/// One machine, `vm-1`, and a tunnel to it through a fake `ssh` and `bruny`.
struct Machine {
    bruny: MockBruny,
    root: tempfile::TempDir,
    ssh: PathBuf,
    cli: BrunyCli,
    tunnel: Arc<PrivateSshTunnel>,
}

impl Machine {
    async fn new(status: &str, ssh: &str, cli: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let ssh = fake_executable(&root.path().join("ssh"), ssh);
        Self::with_ssh(status, root, ssh, cli).await
    }

    async fn with_ssh(status: &str, root: tempfile::TempDir, ssh: PathBuf, cli: &str) -> Self {
        let bruny = MockBruny::start().await;
        bruny.on("/v1/vms/vm-1", 200, vm("vm-1", "worker-01", status));
        let cli = BrunyCli::Native(fake_cli(&root.path().join("100% my $bin"), cli));
        let tunnel = Arc::new(PrivateSshTunnel::new(
            ssh.clone(),
            SshIdentity::new(&AppPaths::under(root.path())),
            SignedIn(Arc::new(bruny.client()), cli.clone()),
        ));
        Self {
            bruny,
            root,
            ssh,
            cli,
            tunnel,
        }
    }

    fn vm(&self) -> Vm {
        serde_json::from_value(vm("vm-1", "worker-01", "running")).unwrap()
    }

    /// Each `ssh` started so far, with its child.
    fn pids(&self) -> Vec<(i32, i32)> {
        let pids = std::fs::read_to_string(self.ssh.with_extension("pids")).unwrap_or_default();
        pids.lines()
            .map(|line| {
                let (ssh, child) = line.split_once(' ').unwrap();
                (ssh.parse().unwrap(), child.parse().unwrap())
            })
            .collect()
    }

    async fn failure(&self) -> String {
        let error = self.tunnel.ensure_tunnel("vm-1").await.unwrap_err();
        assert_eq!(self.tunnel.tunnel_endpoint("vm-1"), None);
        error.to_string()
    }
}

fn is_running(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process is there.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn the_key_is_made_once_and_kept_private() {
    let root = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(root.path());
    let identity = SshIdentity::new(&paths);
    let public = identity.public_key().await.unwrap();
    assert!(public.starts_with("ssh-ed25519 AAAA") && public.ends_with(" t3bruny"));
    let key = paths.ssh_dir().join("id_ed25519");
    assert!(key.to_str().unwrap().contains("Application Support"));
    assert_eq!(mode(&key), 0o600);
    let saved = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    assert_eq!(saved.trim(), public);

    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
    let after_restart = SshIdentity::new(&paths);
    assert_eq!(after_restart.public_key().await.unwrap(), public);
    assert_eq!(mode(&key), 0o600);
}

#[tokio::test]
async fn installing_the_key_leaves_the_machines_other_keys_alone() {
    // Runs the script as `bruny exec` does, in a machine with its own home.
    let exec = r#"
        printf '%s\n' "$1 $2 $3 $4" > "$0.args"
        HOME="$(dirname "$0")/home" exec sh -c "$5""#;
    let machine = Machine::new("running", FORWARD, exec).await;
    let BrunyCli::Native(cli) = &machine.cli else {
        unreachable!()
    };
    let authorized = cli.with_file_name("home").join(".ssh/authorized_keys");
    let identity = &machine.tunnel.identity;
    let key = identity.public_key().await.unwrap();

    identity
        .install_key(&machine.cli, &machine.vm())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&authorized).unwrap(),
        format!("{key}\n")
    );
    assert_eq!(mode(&authorized), 0o600);
    assert_eq!(
        std::fs::read_to_string(cli.with_extension("args")).unwrap(),
        "exec --no-wake worker-01 --\n"
    );

    // The last line of a file edited by hand may not end.
    std::fs::write(&authorized, "ssh-ed25519 AAAAuser me").unwrap();
    for _ in 0..2 {
        identity
            .install_key(&machine.cli, &machine.vm())
            .await
            .unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(&authorized).unwrap(),
        format!("ssh-ed25519 AAAAuser me\n{key}\n")
    );
}

#[tokio::test]
async fn pinning_again_replaces_only_that_machines_host_keys() {
    let print = r#"cat "$(dirname "$0")/host keys""#;
    let machine = Machine::new("running", FORWARD, print).await;
    let BrunyCli::Native(cli) = &machine.cli else {
        unreachable!()
    };
    let host_keys = cli.with_file_name("host keys");
    let identity = &machine.tunnel.identity;
    let known_hosts = identity.known_hosts_file();
    let other = Vm {
        id: "vm-12".into(),
        ..machine.vm()
    };

    std::fs::write(
        &host_keys,
        format!("Welcome!\n{HOST_KEY} root@old\necdsa-sha2-nistp256 AAAAold root@old\n"),
    )
    .unwrap();
    for vm in [&machine.vm(), &other] {
        identity.pin_host_keys(&machine.cli, vm).await.unwrap();
    }
    std::fs::write(&host_keys, "ssh-ed25519 AAAAnew root@new\n").unwrap();
    identity
        .pin_host_keys(&machine.cli, &machine.vm())
        .await
        .unwrap();
    let pinned = format!(
        "t3bruny-vm-12 {HOST_KEY}\n\
         t3bruny-vm-12 ecdsa-sha2-nistp256 AAAAold\n\
         t3bruny-vm-1 ssh-ed25519 AAAAnew\n"
    );
    assert_eq!(std::fs::read_to_string(&known_hosts).unwrap(), pinned);
    assert_eq!(mode(&known_hosts), 0o600);

    for id in ["", "vm-1 evil", "vm-1\nother", "vm-1,*"] {
        let vm = Vm {
            id: id.into(),
            ..machine.vm()
        };
        assert!(identity.pin_host_keys(&machine.cli, &vm).await.is_err());
        assert_eq!(std::fs::read_to_string(&known_hosts).unwrap(), pinned);
    }

    std::fs::write(&host_keys, "no keys here\n").unwrap();
    let vm = machine.vm();
    assert!(identity.pin_host_keys(&machine.cli, &vm).await.is_err());
    assert_eq!(std::fs::read_to_string(&known_hosts).unwrap(), pinned);
}

#[tokio::test]
async fn ssh_is_started_with_every_hardened_option() {
    let machine = Machine::new("running", FORWARD, "").await;
    let endpoint = machine.tunnel.ensure_tunnel("vm-1").await.unwrap();
    let ssh_dir = AppPaths::under(machine.root.path()).ssh_dir();
    let ssh_dir = ssh_dir.display();
    let args = std::fs::read_to_string(machine.ssh.with_extension("args")).unwrap();
    let bin = machine.root.path().join(r"100%% my \$bin/bruny");
    let expected = [
        "-N".to_owned(),
        "-F".to_owned(),
        "/dev/null".to_owned(),
        "-L".to_owned(),
        format!("127.0.0.1:{}:127.0.0.1:3773", endpoint.port),
        "-i".to_owned(),
        format!("{ssh_dir}/id_ed25519"),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "ExitOnForwardFailure=yes".to_owned(),
        "-o".to_owned(),
        "IdentitiesOnly=yes".to_owned(),
        "-o".to_owned(),
        "HostKeyAlias=t3bruny-vm-1".to_owned(),
        "-o".to_owned(),
        format!("UserKnownHostsFile=\"{ssh_dir}/known_hosts\""),
        "-o".to_owned(),
        "StrictHostKeyChecking=yes".to_owned(),
        "-o".to_owned(),
        "ControlMaster=no".to_owned(),
        "-o".to_owned(),
        "ControlPath=none".to_owned(),
        "-o".to_owned(),
        "PermitLocalCommand=yes".to_owned(),
        "-o".to_owned(),
        "LocalCommand=echo forwarding".to_owned(),
        "-o".to_owned(),
        format!(
            "ProxyCommand=\"{}\" ssh --no-wake worker-01 --stdio --path auto",
            bin.display()
        ),
        "user@worker-01".to_owned(),
    ];
    assert_eq!(args.lines().collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn a_machine_that_is_not_running_is_left_alone() {
    let called = r#"touch "$(dirname "$0")/called""#;
    let machine = Machine::new("stopped", called, called).await;
    let mut waking = vm("vm-1", "worker-01", "stopped");
    waking["desired_state"] = "running".into();
    for answer in [vm("vm-1", "worker-01", "stopped"), waking] {
        machine.bruny.on("/v1/vms/vm-1", 200, answer);
        assert!(matches!(
            machine.tunnel.ensure_tunnel("vm-1").await,
            Err(TransportError::NotRunning)
        ));
    }
    // Nor is one whose state is not known.
    machine.bruny.on("/v1/vms/vm-1", 503, serde_json::json!({}));
    assert_eq!(
        machine.failure().await,
        "Bruny answered 503 Service Unavailable"
    );
    assert!(!machine.root.path().join("called").exists());
    assert!(!machine.root.path().join("100% my $bin/called").exists());
}

#[tokio::test]
async fn closing_ends_ssh_and_its_proxy_at_once() {
    let machine = Machine::new("running", FORWARD, "").await;
    let tunnel = &machine.tunnel;
    let (first, second) = tokio::join!(tunnel.ensure_tunnel("vm-1"), tunnel.ensure_tunnel("vm-1"));
    let endpoint = first.unwrap();
    assert_eq!(second.unwrap(), endpoint);
    assert_eq!(tunnel.tunnel_endpoint("vm-1"), Some(endpoint));
    until("ssh pid to be recorded", || !machine.pids().is_empty()).await;
    let [(ssh, proxy)] = machine.pids()[..] else {
        panic!("one ssh serves both callers: {:?}", machine.pids());
    };
    assert_eq!(machine.bruny.count("GET /v1/vms/vm-1"), 1);

    let started = Instant::now();
    tunnel.close_tunnel("vm-1").await;
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(tunnel.tunnel_endpoint("vm-1"), None);
    assert!(!is_running(ssh), "ssh is reaped");
    until("the proxy to end", || !is_running(proxy)).await;

    // One that dies on its own is replaced; quitting the app ends that one too.
    tunnel.ensure_tunnel("vm-1").await.unwrap();
    until("second ssh pid to be recorded", || {
        machine.pids().len() >= 2
    })
    .await;
    // SAFETY: signals the fake `ssh` this test started.
    unsafe { libc::kill(-machine.pids()[1].0, libc::SIGKILL) };
    until("ssh to die", || tunnel.tunnel_endpoint("vm-1").is_none()).await;
    tunnel.ensure_tunnel("vm-1").await.unwrap();
    until("third ssh pid to be recorded", || machine.pids().len() >= 3).await;
    let (ssh, proxy) = machine.pids()[2];
    tunnel.close_all();
    until("ssh to end", || !is_running(ssh) && !is_running(proxy)).await;
}

#[tokio::test]
async fn a_tunnel_nobody_waits_for_is_not_left_opening() {
    // Never gets as far as listening.
    let stuck = r#"sleep 60 & echo "$$ $!" >> "$0.pids"; wait"#;
    let machine = Machine::new("running", stuck, "").await;
    let started = || machine.pids().len();

    let tunnel = machine.tunnel.clone();
    let opening = tokio::spawn(async move { tunnel.ensure_tunnel("vm-1").await });
    until("ssh to start", || started() == 1).await;
    machine.tunnel.close_tunnel("vm-1").await;
    let error = opening.await.unwrap().unwrap_err().to_string();
    assert_eq!(error, "the tunnel was closed while it was opening");

    let tunnel = machine.tunnel.clone();
    let opening = tokio::spawn(async move { tunnel.ensure_tunnel("vm-1").await });
    until("ssh to start again", || started() == 2).await;
    opening.abort();
    until("both to end", || {
        machine.pids().iter().all(|(ssh, _)| !is_running(*ssh))
    })
    .await;
}

#[tokio::test]
async fn a_local_port_taken_meanwhile_is_swapped_for_another() {
    let taken_once = format!(
        r#"if [ ! -e "$0.tried" ]; then
            touch "$0.tried"
            echo 'channel_setup_fwd_listener_tcpip: cannot listen to port: 1' >&2
            exit 255
        fi
        {FORWARD}"#
    );
    let machine = Machine::new("running", &taken_once, "").await;
    machine.tunnel.ensure_tunnel("vm-1").await.unwrap();
}

#[tokio::test]
async fn another_program_on_the_port_is_not_taken_for_the_tunnel() {
    // It answers while `ssh` is still on its way to refusing the machine.
    let refused = r#"
        while [ "$1" != -L ]; do shift; done
        port=${2#127.0.0.1:}; port=${port%%:*}
        nc -lk 127.0.0.1 "$port" >/dev/null 2>&1 &
        sleep 1
        kill $!
        echo 'Host key verification failed.' >&2
        exit 255"#;
    let error = Machine::new("running", refused, "").await.failure().await;
    assert!(error.contains("not the one pinned"), "{error}");
}

#[tokio::test]
async fn failures_say_what_to_do_and_hide_keys() {
    let refused = "echo 'user@worker-01: Permission denied (publickey).' >&2; exit 255";
    let started = Instant::now();
    assert_eq!(
        Machine::new("running", refused, "").await.failure().await,
        "the machine does not accept t3bruny's SSH key; if it was restored outside t3bruny, \
         restore it again from t3bruny"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    let other = "echo 'bad key abx_secret' >&2; exit 255";
    assert_eq!(
        Machine::new("running", other, "").await.failure().await,
        "ssh could not open the tunnel: bad key abx_[redacted]"
    );
}

/// The real `ssh` against the real `sshd`, which the fake `bruny` connects it to. The machine's
/// user does not exist here, so `sshd` refuses the key once its own has been verified.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn openssh_refuses_a_host_key_that_is_not_the_pinned_one() {
    let sshd = r#"dir=$(dirname "$0")
        [ "$1" = ssh ] || { cat "$dir/pinned"; exit; }
        printf '%s\n' "$*" > "$0.args"
        exec /usr/sbin/sshd -i -f /dev/null -h "$dir/host_key" -o UsePAM=no 2>/dev/null"#;
    let root = tempfile::tempdir().unwrap();
    let machine = Machine::with_ssh("running", root, "/usr/bin/ssh".into(), sshd).await;
    let BrunyCli::Native(cli) = &machine.cli else {
        unreachable!()
    };
    let host_key = cli.with_file_name("host_key");
    let keygen = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&host_key)
        .status();
    assert!(keygen.unwrap().success());
    let pinned = cli.with_file_name("pinned");
    let identity = &machine.tunnel.identity;
    identity.public_key().await.unwrap();

    let not_pinned = "the machine's SSH host key is not the one pinned for it; if it was \
                      restored outside t3bruny, restore it again from t3bruny";
    assert_eq!(machine.failure().await, not_pinned, "nothing is pinned");
    assert_eq!(
        std::fs::read_to_string(cli.with_extension("args")).unwrap(),
        "ssh --no-wake worker-01 --stdio --path auto\n"
    );

    // Another machine's key: this test's own.
    let own = AppPaths::under(machine.root.path()).ssh_dir();
    std::fs::copy(own.join("id_ed25519.pub"), &pinned).unwrap();
    let vm = machine.vm();
    identity.pin_host_keys(&machine.cli, &vm).await.unwrap();
    assert_eq!(machine.failure().await, not_pinned);

    std::fs::copy(host_key.with_extension("pub"), &pinned).unwrap();
    identity.pin_host_keys(&machine.cli, &vm).await.unwrap();
    assert_eq!(
        machine.failure().await,
        "the machine does not accept t3bruny's SSH key; if it was restored outside t3bruny, \
         restore it again from t3bruny"
    );
}
