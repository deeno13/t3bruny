//! Snapshots, Instant Fork and Time-Travel Restore, against the machines of the provisioning tests.

use crate::provision::{DESKTOP, Desktop};
use crate::support::{forked, page, until, vm};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3bruny_lib::contracts::{Transport, TransportError, TunnelEndpoint};
use t3bruny_lib::paths::AppPaths;

/// A transport that only notes what is closed.
#[derive(Default)]
struct Closed(Mutex<Vec<String>>);

#[async_trait]
impl Transport for Closed {
    async fn ensure_tunnel(&self, _: &str) -> Result<TunnelEndpoint, TransportError> {
        Err(TransportError::NotRunning)
    }

    async fn close_tunnel(&self, vm_id: &str) {
        self.0.lock().unwrap().push(vm_id.to_owned());
    }

    fn tunnel_endpoint(&self, _: &str) -> Option<TunnelEndpoint> {
        None
    }
}

impl Desktop {
    /// What the fake `bruny` prints.
    fn answers(&self, file: &str, answer: Value) {
        std::fs::write(self.root.path().join(file), answer.to_string()).unwrap();
    }

    /// What the fake `bruny fork` prints.
    fn forks(&self, machines: &[(&str, &str)]) {
        std::fs::write(self.root.path().join("forked.json"), forked(machines)).unwrap();
    }

    /// Lists these as the fleet.
    fn lists(&self, machines: &[(&str, &str, &str)]) {
        let machines = machines
            .iter()
            .map(|(id, name, status)| vm(id, name, status));
        self.bruny
            .on("/v1/vms", 200, page(machines.collect(), None));
    }

    /// What `bruny` was asked to do, apart from the `exec`s of a setup.
    fn commands(&self) -> Vec<String> {
        let log = self.bruny_log();
        let commands = log.lines().filter(|line| !line.starts_with("exec "));
        commands.map(str::to_owned).collect()
    }

    fn pending_forks(&self) -> Vec<String> {
        let read =
            |state: &t3bruny_lib::store::State| state.pending_forks.iter().cloned().collect();
        self.app.store.read(read)
    }
}

fn snapshot() -> Value {
    // As `bruny 0.6.8` prints one.
    json!({
        "id": "snap-1", "account_id": "a", "created_by": null, "created_by_email": null,
        "source_vm_id": "vm-1", "source_vm_name": "calm-otter", "parent_snapshot_id": null,
        "name": "dev-golden", "description": "", "kind": "manual", "visibility": "private",
        "status": "ready", "region": "kul1", "plan": "medium-8g", "image": "debian-13-desktop",
        "state_bytes": 1, "disk_bytes": 2, "pause_ms": null, "instant": true, "error": null,
        "created_at": "2026-12-23T08:00:00Z", "ready_at": "2026-12-23T08:00:10Z",
        "expires_at": null, "stored": true, "machines": 3
    })
}

#[tokio::test]
async fn snapshots_are_listed_and_taken_with_the_cli() {
    let desktop = Desktop::new().await;
    desktop.plain("vm-1", "calm-otter");
    desktop.answers("snapshot-list.json", json!([snapshot()]));
    desktop.answers("snapshot-create.json", snapshot());

    let listed = desktop.app.list_snapshots().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].source_vm_id.as_deref(), Some("vm-1"));
    assert_eq!(listed[0].machines, 3);
    let shown = serde_json::to_value(&listed[0]).unwrap();
    assert_eq!(shown["sourceVmName"], "calm-otter");
    desktop.answers("snapshot-list.json", Value::Null);
    assert_eq!(desktop.app.list_snapshots().await.unwrap(), []);

    let taken = desktop
        .app
        .create_snapshot("vm-1", Some("dev-golden"), Some("Before the upgrade"))
        .await
        .unwrap();
    assert_eq!(taken.id, "snap-1");
    assert_eq!(
        desktop.commands().last().unwrap(),
        "snapshot create calm-otter --json --name dev-golden --description Before the upgrade"
    );

    let before = desktop.commands();
    let flag = desktop.app.create_snapshot("vm-1", Some("--share"), None);
    assert!(flag.await.is_err());
    desktop
        .bruny
        .on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "stopped"));
    let paused = desktop.app.create_snapshot("vm-1", None, None).await;
    assert!(paused.unwrap_err().to_string().contains("running"));
    let paused = desktop.app.fork_from_machine("vm-1", None, 1, false).await;
    assert!(paused.unwrap_err().to_string().contains("running"));
    assert_eq!(desktop.commands(), before);
}

#[tokio::test]
async fn forking_a_t3_managed_machine_gives_the_fork_an_identity_of_its_own() {
    let desktop = Desktop::new().await;
    let original = desktop.with_t3("vm-1", "calm-otter", DESKTOP, "env-1");
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    let fork = desktop.with_t3("vm-2", "otter-two", DESKTOP, "env-1");
    fork.write("host", "127.0.0.1\n");
    // The turn it copied does not stand in the way.
    fork.work();
    desktop.lists(&[
        ("vm-1", "calm-otter", "running"),
        ("vm-2", "otter-two", "running"),
    ]);
    desktop.forks(&[("vm-2", "otter-two")]);

    let made = desktop
        .app
        .fork_from_machine("vm-1", Some("otter-two"), 1, true)
        .await
        .unwrap();
    assert_eq!(made[0].id, "vm-2");
    assert_eq!(
        desktop.commands(),
        ["fork calm-otter --machine --count 1 --json --name otter-two"]
    );
    until("the fork to be set up", || {
        desktop.clock.advance(Duration::from_secs(5));
        desktop.pending_forks().is_empty()
    })
    .await;

    let record = desktop.record("vm-2");
    let id = record.environment_id.unwrap();
    assert!(id.starts_with("env-of-otter-two"), "{id}");
    // A token the fork issued itself; the one it copied ended with the old signing key.
    assert!(fork.read("tokens").contains("t3bruny"));
    assert_eq!(desktop.token("vm-2"), "token-1");
    assert!(
        desktop
            .known_hosts()
            .contains("t3bruny-vm-2 ssh-ed25519 AAAAkey-of-otter-two\n")
    );
    assert!(!fork.has("home/.t3/userdata/secrets/cloud-relay-url.bin"));
    assert!(original.has("home/.t3/userdata/secrets/cloud-relay-url.bin"));
    assert_eq!(
        desktop.record("vm-1").environment_id.as_deref(),
        Some("env-1")
    );
}

#[tokio::test]
async fn a_fork_of_a_snapshot_stays_a_fork_until_it_has_its_identity() {
    let desktop = Desktop::new().await;
    // From a machine this app does not know, so nothing else would tell it is a copy.
    let fork = desktop.with_t3("vm-2", "child-1", DESKTOP, "env-9");
    fork.write("host", "127.0.0.1\n");
    desktop.lists(&[("vm-2", "child-1", "running")]);
    desktop.forks(&[("vm-2", "child-1"), ("vm-3", "child-2")]);

    let made = desktop
        .app
        .fork_from_snapshot("dev-golden", Some("child"), 2, false)
        .await
        .unwrap();
    assert_eq!(made.len(), 2);
    assert_eq!(
        desktop.commands(),
        ["fork dev-golden --snapshot --count 2 --json --name child"]
    );
    assert_eq!(desktop.pending_forks(), ["vm-2", "vm-3"]);
    assert!(desktop.app.store.read(|state| state.machines.is_empty()));

    desktop.app.enable_t3_code("vm-2", false).await.unwrap();
    let id = desktop.record("vm-2").environment_id.unwrap();
    assert!(id.starts_with("env-of-child-1"), "{id}");
    assert_eq!(desktop.pending_forks(), ["vm-3"]);

    desktop.answers("forked.json", json!([]));
    let none = desktop.app.fork_from_snapshot("dev-golden", None, 1, false);
    let error = none.await.unwrap_err();
    assert!(error.to_string().contains("made no Machine"));
    let too_many = desktop
        .app
        .fork_from_snapshot("dev-golden", None, 11, false);
    assert!(too_many.await.is_err());
}

/// A T3-Managed Machine with a recording, a pause on record and its proxy up.
async fn managed(status: &str) -> (Desktop, Arc<Closed>, std::path::PathBuf) {
    let desktop = Desktop::new().await;
    desktop.with_t3("vm-1", "calm-otter", DESKTOP, "env-1");
    desktop.app.enable_t3_code("vm-1", false).await.unwrap();
    let closed = Arc::new(Closed::default());
    desktop.app.lifecycle.set_transport(closed.clone());
    desktop
        .app
        .store
        .update(|state| {
            let record = state.machines.get_mut("vm-1").unwrap();
            record.local_port = 0;
            record.pause_op_id = Some("op-1".into());
            record.paused_at = Some(chrono::DateTime::UNIX_EPOCH);
            Ok(())
        })
        .unwrap();
    let recording = desktop.recording("vm-1");
    desktop.lists(&[("vm-1", "calm-otter", status)]);
    desktop
        .bruny
        .on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", status));
    desktop.app.refresh_fleet().await;
    (desktop, closed, recording)
}

#[tokio::test]
async fn a_restore_needs_confirmation() {
    let (desktop, closed, recording) = managed("running").await;
    let (requests, log) = (desktop.bruny.requests(), desktop.bruny_log());
    let record = desktop.record("vm-1");
    let refused = desktop.app.restore_snapshot("vm-1", "snap-1", false).await;
    assert!(refused.unwrap_err().to_string().contains("confirmation"));
    assert_eq!(
        (desktop.bruny.requests(), desktop.bruny_log()),
        (requests, log)
    );
    assert_eq!(desktop.record("vm-1"), record);
    assert!(recording.exists() && closed.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_restore_drops_what_was_known_and_the_next_wake_checks_again() {
    let (desktop, closed, recording) = managed("stopped").await;
    let log = desktop.bruny_log();

    desktop
        .app
        .restore_snapshot("vm-1", "snap-1", true)
        .await
        .unwrap();

    // A Paused machine is not asked anything else, which would wake it.
    assert_eq!(
        desktop.bruny_log(),
        format!("{log}restore calm-otter snap-1 --yes\n")
    );
    assert_eq!(*closed.0.lock().unwrap(), ["vm-1"]);
    assert!(!recording.exists());
    let record = desktop.record("vm-1");
    assert_eq!(record.t3_server_version, None);
    assert_eq!(record.upstream_token, None);
    assert_eq!((record.pause_op_id, record.paused_at), (None, None));
    assert!(record.cache_stale);

    // Same version as before: only the restore makes the wake look again.
    let pins = desktop.app.transport.identity.known_hosts_file();
    std::fs::write(&pins, "").unwrap();
    desktop.bruny.on("/v1/vms/vm-1/actions", 200, json!({}));
    desktop
        .bruny
        .on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "running"));
    desktop.app.wake_machine("vm-1").await.unwrap();
    let record = desktop.record("vm-1");
    assert_eq!(record.t3_server_version.as_deref(), Some(DESKTOP));
    assert_eq!(record.environment_id.as_deref(), Some("env-1"));
    assert_eq!(desktop.token("vm-1"), "token-2");
    assert!(desktop.known_hosts().starts_with("t3bruny-vm-1 "));
}

#[tokio::test]
async fn a_refused_restore_keeps_the_cached_chats() {
    let (desktop, _, recording) = managed("stopped").await;
    std::fs::write(desktop.root.path().join("restore-fails"), "").unwrap();

    let failed = desktop.app.restore_snapshot("vm-1", "gone", true).await;

    assert!(failed.unwrap_err().to_string().contains("no such snapshot"));
    assert!(recording.exists());
    // The refusal could be of a restore Bruny did begin, so the next wake still checks everything.
    let record = desktop.record("vm-1");
    assert!(record.cache_stale);
    assert_eq!(record.t3_server_version, None);
    assert_eq!(record.upstream_token, None);
}

#[tokio::test]
async fn a_restore_that_worked_is_no_failure_when_the_cached_chats_stay() {
    let (desktop, _, recording) = managed("stopped").await;
    let folder = recording.parent().unwrap();
    std::fs::set_permissions(folder, Permissions::from_mode(0o555)).unwrap();

    let restored = desktop.app.restore_snapshot("vm-1", "snap-1", true).await;

    std::fs::set_permissions(folder, Permissions::from_mode(0o755)).unwrap();
    restored.unwrap();
    assert!(recording.exists());
    // So the next wake tries again.
    assert_eq!(desktop.record("vm-1").t3_server_version, None);
}

#[tokio::test]
async fn a_running_machine_is_checked_at_once_and_keeps_its_proxy_and_queue() {
    let (desktop, _, _) = managed("running").await;
    let queue = AppPaths::under(desktop.root.path()).queue_file("vm-1");
    std::fs::create_dir_all(queue.parent().unwrap()).unwrap();
    std::fs::write(&queue, "[]").unwrap();
    desktop.app.proxies.start("vm-1").await.unwrap();

    desktop
        .app
        .restore_snapshot("vm-1", "snap-1", true)
        .await
        .unwrap();
    assert!(desktop.app.proxies.machine("vm-1").is_some());
    assert!(queue.exists());
    let record = desktop.record("vm-1");
    assert_eq!(record.t3_server_version.as_deref(), Some(DESKTOP));
    assert_eq!(desktop.token("vm-1"), "token-2");

    // A failed restore still leaves the proxy up.
    std::fs::write(desktop.root.path().join("restore-fails"), "").unwrap();
    let failed = desktop.app.restore_snapshot("vm-1", "gone", true).await;
    assert!(failed.unwrap_err().to_string().contains("no such snapshot"));
    assert!(desktop.app.proxies.machine("vm-1").is_some());
    desktop.app.proxies.stop("vm-1").await;
}

#[tokio::test]
async fn a_machine_paused_since_it_was_shown_is_confirmed_again() {
    let (desktop, _, recording) = managed("running").await;
    desktop
        .bruny
        .on("/v1/vms/vm-1", 200, vm("vm-1", "calm-otter", "stopped"));
    let refused = desktop.app.restore_snapshot("vm-1", "snap-1", true).await;
    assert!(refused.unwrap_err().to_string().contains("Confirm again"));
    assert!(recording.exists() && desktop.commands().is_empty());
    // The fleet shows it Paused now, so the next confirmation is an informed one.
    desktop
        .app
        .restore_snapshot("vm-1", "snap-1", true)
        .await
        .unwrap();
    assert_eq!(desktop.commands(), ["restore calm-otter snap-1 --yes"]);
}
