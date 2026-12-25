//! Persistent app state: settings and T3-Managed Machines, one JSON file in the app data dir.

use crate::idle_policy::{PlanTierOverride, StayAwakeEntry};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Proxy ports. Below 49152, where macOS and Windows start handing out ephemeral ports.
const PORTS: std::ops::RangeInclusive<u16> = 42700..=49151;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Currency {
    #[default]
    Usd,
    Myr,
}

/// Editable hourly rates, currency conversion, and Trial quota caps.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BillingSettings {
    /// Editable hourly USD rates per Bruny plan name (e.g. `small-4g` -> `0.033`).
    pub hourly_rates_usd: BTreeMap<String, f64>,
    /// Fallback hourly USD rate when a plan is missing from `hourly_rates_usd`.
    pub fallback_hourly_rate_usd: f64,
    pub currency: Currency,
    /// Editable USD -> MYR exchange rate.
    pub usd_to_myr: f64,
    /// Whether to display the Trial quota gauge in the popover header.
    pub show_quota_gauge: bool,
    pub max_vms: u32,
    pub max_running_ram_gb: u32,
}

impl Default for BillingSettings {
    fn default() -> Self {
        let hourly_rates_usd = BTreeMap::from([
            ("tiny-2g".to_owned(), 0.018),
            ("small-4g".to_owned(), 0.033),
            ("medium-8g".to_owned(), 0.072),
            ("large-16g".to_owned(), 0.168),
        ]);
        Self {
            hourly_rates_usd,
            fallback_hourly_rate_usd: 0.072,
            currency: Currency::Usd,
            usd_to_myr: 4.45,
            show_quota_gauge: true,
            max_vms: 3,
            max_running_ram_gb: 16,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PreferredTerminal {
    #[default]
    Auto,
    Ghostty,
    ITerm2,
    TerminalApp,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LauncherSettings {
    pub preferred_terminal: PreferredTerminal,
    /// Explicit one-time consent allowing `bruny ssh-config` to add
    /// `Include ~/.bruny/ssh_config` to `~/.ssh/config`.
    pub ssh_config_consent_granted: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub launch_at_login: bool,
    pub billing: BillingSettings,
    pub launchers: LauncherSettings,
    pub plan_tier: PlanTierOverride,
    /// How long a running Machine is idle before an Idle Nudge (Trial and unknown plans).
    pub idle_nudge_minutes: u32,
    /// How long a T3-Managed Machine goes unused before Idle Tunnel Teardown.
    pub idle_teardown_minutes: u32,
    /// The loopback port of the embedded MCP server.
    pub mcp_port: u16,
    pub worker_pool: WorkerPoolSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            launch_at_login: false,
            billing: BillingSettings::default(),
            launchers: LauncherSettings::default(),
            plan_tier: PlanTierOverride::default(),
            idle_nudge_minutes: crate::idle_nudge::DEFAULT_MINUTES,
            idle_teardown_minutes: crate::proxy::DEFAULT_IDLE_TEARDOWN_MINUTES,
            mcp_port: crate::mcp::DEFAULT_PORT,
            worker_pool: WorkerPoolSettings::default(),
        }
    }
}

/// The opt-in Worker Pool (ADR-0005).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkerPoolSettings {
    pub enabled: bool,
    /// The SSH host that keeps the Leases; empty means this computer.
    pub lock_host: String,
    /// Names of the persistent Workers.
    pub workers: Vec<String>,
    pub golden_snapshot: String,
    pub max_vms: u32,
    pub lease_ttl_secs: u64,
}

impl Default for WorkerPoolSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            lock_host: String::new(),
            workers: vec!["worker-01".to_owned(), "worker-02".to_owned()],
            golden_snapshot: "dev-golden".to_owned(),
            max_vms: 3,
            lease_ttl_secs: 7200,
        }
    }
}

/// A credential kept out of debug output.
#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// A T3-Managed Machine. Every other machine on the account is a Plain VM.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineRecord {
    pub vm_id: String,
    pub name: String,
    /// The loopback port its proxy is served on. T3 Code stores it, so it never changes.
    pub local_port: u16,
    /// The cached T3 state may be behind the machine's (ADR-0006).
    #[serde(default)]
    pub cache_stale: bool,
    /// T3 Connect is on: others may use the machine past this app.
    #[serde(default)]
    pub connect_enabled: bool,
    /// The last pause this app asked for, to tell its `pause` event from anyone else's.
    #[serde(default)]
    pub pause_op_id: Option<String>,
    #[serde(default)]
    pub paused_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub proxy: ProxyRecord,
    /// Its T3 server's own id, which no two machines may share.
    #[serde(default)]
    pub environment_id: Option<String>,
    /// Lets this app in to its T3 server.
    #[serde(default)]
    pub upstream_token: Option<Secret>,
    #[serde(default)]
    pub t3_server_version: Option<String>,
}

/// What a machine's Sleep-Aware Proxy keeps, so that T3 Code stays paired across restarts.
#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxyRecord {
    /// The proxy's own token for the T3 server on the machine; `None` until that is set up.
    pub upstream_token: Option<String>,
    /// Tokens the proxy issued to T3 Code.
    pub client_tokens: Vec<String>,
    /// Tokens the machine's server issued through the proxy to T3 servers linked to it.
    pub link_tokens: Vec<LinkToken>,
    /// The T3 server's `ExecutionEnvironmentDescriptor`, as last seen.
    pub descriptor: Option<Value>,
    /// The T3 server's `AuthSessionState` for `upstream_token`, as last seen.
    pub auth_session: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkToken {
    pub token: Secret,
    pub expires_at: DateTime<Utc>,
}

/// Without the tokens.
impl fmt::Debug for ProxyRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyRecord")
            .field("descriptor", &self.descriptor)
            .finish_non_exhaustive()
    }
}

/// A Burst Fork created by this install of `t3bruny`, paired with the `owner` that created it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackedBurst {
    pub vm_name: String,
    pub vm_id: String,
    pub owner: String,
    pub created_at: DateTime<Utc>,
}

/// A deletion the user confirmed that Bruny has not yet been seen to carry out.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDelete {
    pub vm_id: String,
    pub vm_name: String,
    pub requested_at: DateTime<Utc>,
    /// Whether the user has been told to clean up by hand.
    #[serde(default)]
    pub warned_15m: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    pub settings: Settings,
    /// By VM id.
    pub machines: BTreeMap<String, MachineRecord>,
    /// Ports of deleted machines, never given out again: T3 Code may still list one, and would
    /// reach a new machine there as the old one.
    pub retired_ports: BTreeSet<u16>,
    /// By VM id.
    pub pending_deletes: BTreeMap<String, PendingDelete>,
    /// Names of deleted machines T3 Code was paired with, until the user has seen to its entry.
    pub t3_removals: BTreeSet<String>,
    /// By VM id.
    pub stay_awake: BTreeMap<String, StayAwakeEntry>,
    /// The `owner` of this install's Leases, made once. Kept out of `settings`, which the UI
    /// writes back whole.
    pub pool_owner: Option<String>,
    /// What an agent shows the embedded MCP server. A new port gets a new one.
    pub mcp_token: Option<String>,
    /// VM ids of forks not yet given a T3 identity of their own.
    pub pending_forks: BTreeSet<String>,
    /// Burst Forks this install created, by VM name.
    pub tracked_bursts: BTreeMap<String, TrackedBurst>,
}

impl State {
    /// Forgets the machine and retires its port.
    pub fn forget_machine(&mut self, vm_id: &str) {
        self.stay_awake.remove(vm_id);
        self.pending_forks.remove(vm_id);
        self.tracked_bursts.retain(|_, b| b.vm_id != vm_id);
        if let Some(record) = self.machines.remove(vm_id) {
            self.retired_ports.insert(record.local_port);
        }
    }
}

pub struct Store {
    path: PathBuf,
    state: Mutex<State>,
}

impl Store {
    /// Fails on a file it cannot read rather than starting over: that would forget the ports
    /// already given out.
    pub fn open(path: PathBuf) -> Result<Self> {
        let state = match fs::read(&path) {
            Ok(json) => serde_json::from_slice(&json)
                .with_context(|| format!("{} is damaged", path.display()))?,
            Err(e) if e.kind() == ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
        };
        Ok(Self {
            path,
            state: Mutex::new(state),
        })
    }

    pub fn read<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        read(&self.state.lock().unwrap())
    }

    /// Applies `change` and saves it, or leaves the state as it was if either fails.
    pub fn update<T>(&self, change: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let mut state = self.state.lock().unwrap();
        let mut next = state.clone();
        let result = change(&mut next)?;
        write_private(&self.path, &serde_json::to_vec_pretty(&next)?)?;
        *state = next;
        Ok(result)
    }

    /// Makes the VM a T3-Managed Machine with a permanent port, or returns the record it has.
    pub fn add_machine(&self, vm_id: &str, name: &str) -> Result<MachineRecord> {
        self.update(|state| {
            if let Some(record) = state.machines.get(vm_id) {
                return Ok(record.clone());
            }
            let taken = |port: &u16| {
                state.retired_ports.contains(port)
                    || state.machines.values().any(|m| m.local_port == *port)
            };
            let local_port = PORTS
                .clone()
                .find(|port| !taken(port))
                .context("no proxy port is left")?;
            let record = MachineRecord {
                vm_id: vm_id.to_owned(),
                name: name.to_owned(),
                local_port,
                cache_stale: false,
                connect_enabled: false,
                pause_op_id: None,
                paused_at: None,
                proxy: ProxyRecord::default(),
                environment_id: None,
                upstream_token: None,
                t3_server_version: None,
            };
            state.machines.insert(vm_id.to_owned(), record.clone());
            Ok(record)
        })
    }

    /// Forgets the machine and retires its port.
    pub fn remove_machine(&self, vm_id: &str) -> Result<()> {
        self.update(|state| {
            state.forget_machine(vm_id);
            Ok(())
        })
    }
}

/// Replaces the file in one step, readable only by its owner from the start.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("path has no parent")?;
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::AppPaths;

    fn open(paths: &AppPaths) -> Store {
        Store::open(paths.state_file()).unwrap()
    }

    #[test]
    fn deleted_ports_are_never_reused_across_restarts() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(root.path());
        let store = open(&paths);
        let first = store.add_machine("vm-1", "calm-otter").unwrap();
        let second = store.add_machine("vm-2", "worker-01").unwrap();
        assert_eq!((first.local_port, second.local_port), (42700, 42701));
        store.remove_machine("vm-1").unwrap();
        store.remove_machine("vm-2").unwrap();

        let store = open(&paths);
        assert_eq!(
            store.add_machine("vm-3", "calm-otter").unwrap().local_port,
            42702
        );
        // The same VM adopted again is a new pairing too.
        assert_eq!(
            store.add_machine("vm-1", "calm-otter").unwrap().local_port,
            42703
        );
    }

    #[test]
    fn a_machine_keeps_its_port() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(root.path());
        let port = open(&paths)
            .add_machine("vm-1", "calm-otter")
            .unwrap()
            .local_port;
        assert_eq!(
            open(&paths)
                .add_machine("vm-1", "renamed")
                .unwrap()
                .local_port,
            port
        );
    }

    #[test]
    fn a_failed_change_leaves_state_and_file_alone() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(root.path());
        let store = open(&paths);
        store.add_machine("vm-1", "calm-otter").unwrap();
        let before = store.read(State::clone);
        let failed = store.update(|state| -> Result<()> {
            state.machines.clear();
            anyhow::bail!("no")
        });
        assert!(failed.is_err());
        assert_eq!(store.read(State::clone), before);
        assert_eq!(open(&paths).read(State::clone), before);
    }

    #[test]
    fn a_damaged_file_is_an_error_and_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let file = AppPaths::under(root.path()).state_file();
        write_private(&file, b"{ not json").unwrap();
        assert!(Store::open(file.clone()).is_err());
        assert_eq!(fs::read(file).unwrap(), b"{ not json");
    }

    #[test]
    fn a_machine_saved_before_there_was_a_proxy_still_loads() {
        let root = tempfile::tempdir().unwrap();
        let file = AppPaths::under(root.path()).state_file();
        let saved = br#"{"machines":{"vm-1":{"vmId":"vm-1","name":"a","localPort":42700}}}"#;
        write_private(&file, saved).unwrap();
        let store = Store::open(file).unwrap();
        let proxy = store.read(|state| state.machines["vm-1"].proxy.clone());
        assert_eq!(proxy, ProxyRecord::default());
    }

    #[test]
    fn tokens_stay_out_of_debug_output() {
        let proxy = ProxyRecord {
            upstream_token: Some("upstream-secret".into()),
            client_tokens: vec!["client-secret".into()],
            ..Default::default()
        };
        assert!(!format!("{proxy:?}").contains("secret"));
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(root.path());
        open(&paths).add_machine("vm-1", "calm-otter").unwrap();
        assert_eq!(
            fs::metadata(paths.state_file())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
