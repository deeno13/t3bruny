//! The opt-in Worker Pool (ADR-0005): Leases on a few shared Machines, kept where `bruny-pool`
//! keeps them.

pub mod lock_store;

use crate::app::App;
use crate::bruny::{PowerState, Vm};
use crate::contracts::{LeaseCheck, LeaseGuard};
use crate::lifecycle::{PauseOptions, PauseOutcome};
use crate::process;
use crate::provision::forked_machines;
use crate::store::{TrackedBurst, WorkerPoolSettings};
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use chrono::DateTime;
use lock_store::{Acquire, Holder, LockStore, Opened, Release};
use serde::Serialize;
use std::ffi::OsString;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

/// The Lease label when none is given.
const DEFAULT_LABEL: &str = "t3bruny";
/// `bruny fork` returns once Bruny has finished creating the Machine.
const BURST_FORK_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolStatus {
    pub enabled: bool,
    pub bruny_pool_detected: bool,
    /// The lock host, or "local"; `None` while the pool is off.
    pub source: Option<String>,
    pub using_fallback: bool,
    /// Why the lock host could not be reached.
    pub fallback_reason: Option<String>,
    /// The configured Workers, then any other locked Machine.
    pub workers: Vec<PoolWorker>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolWorker {
    pub name: String,
    /// Whether it is one of this computer's Workers, which alone can be acquired.
    pub configured: bool,
    pub lease: Option<LeaseView>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaseView {
    pub host: String,
    pub label: String,
    /// By the lock host's clock.
    pub remaining_secs: i64,
    pub stale: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PoolOutcome {
    Acquired {
        worker: String,
    },
    Released {
        worker: String,
    },
    /// The lock host is unreachable: ask the user before trusting local locks.
    NeedsConfirmation,
    /// Deleting a `burst-*` Machine needs explicit confirmation unless tracked by this install
    /// with a matching persisted `owner` on both the tracking record and the active Lease.
    ConfirmBurstDelete {
        worker: String,
        reason: String,
    },
    /// Someone else holds the Lease.
    Leased {
        worker: String,
        host: String,
        label: String,
    },
}

/// This computer's name as `bruny-pool` writes it: lowercase, without the domain.
pub fn host_short() -> String {
    let name = gethostname::gethostname().to_string_lossy().to_lowercase();
    name.split('.').next().unwrap_or_default().to_owned()
}

/// A Worker name is part of a path that gets removed, so only a plain one will do.
fn check_worker(name: &str) -> Result<()> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.is_empty() || name.starts_with('.') || !name.chars().all(plain) {
        bail!("{name:?} is not a Machine name");
    }
    Ok(())
}

impl App {
    /// The Leases as they are now; asks nothing while the pool is off.
    pub async fn pool_status(&self) -> Result<PoolStatus> {
        let pool = self.settings().worker_pool;
        let mut status = PoolStatus {
            enabled: pool.enabled,
            bruny_pool_detected: self.bruny_pool_detected(),
            source: None,
            using_fallback: false,
            fallback_reason: None,
            workers: Vec::new(),
        };
        if !pool.enabled {
            return Ok(status);
        }
        let opened = self.pool_open(&pool).await?;
        let snapshot = &opened.snapshot;
        status.source = Some(match opened.store {
            LockStore::Local { .. } => "local".to_owned(),
            LockStore::Remote { ref host, .. } => host.clone(),
        });
        status.using_fallback = opened.using_fallback;
        status.fallback_reason = opened.fallback_reason.clone();
        let others = snapshot.locks.keys().filter(|w| !pool.workers.contains(w));
        status.workers = pool
            .workers
            .iter()
            .chain(others)
            .map(|name| PoolWorker {
                name: name.clone(),
                configured: pool.workers.contains(name),
                lease: snapshot
                    .locks
                    .get(name)
                    .and_then(|entry| entry.lease())
                    .map(|lease| LeaseView {
                        remaining_secs: (lease.expires_at - snapshot.now).max(0),
                        stale: lease.is_stale(snapshot.now),
                        host: lease.host,
                        label: lease.label,
                    }),
            })
            .collect();
        Ok(status)
    }

    /// Leases `worker`, or else the first free persistent Worker, and wakes it. When `burst` is
    /// true and all persistent Workers are leased, forks a disposable `burst-<stamp>` Machine from
    /// the configured golden Snapshot.
    pub async fn pool_acquire(
        &self,
        worker: Option<&str>,
        label: Option<&str>,
        confirm_local_fallback: bool,
        burst: bool,
    ) -> Result<PoolOutcome> {
        let pool = self.enabled_pool()?;
        // Any other name could be a Burst Fork, which Release deletes.
        if let Some(worker) = worker {
            ensure!(
                pool.workers.iter().any(|name| name == worker),
                "{worker} is not one of the Worker Pool's Workers"
            );
        }
        let opened = self.pool_open(&pool).await?;
        if opened.using_fallback && !confirm_local_fallback {
            return Ok(PoolOutcome::NeedsConfirmation);
        }
        let holder = self.pool_holder(label)?;
        let vms = self.pool_machines().await?;
        let candidates = match worker {
            Some(worker) => vec![worker.to_owned()],
            None => pool.workers.clone(),
        };
        let mut leased = None;
        let mut failed_wake = None;
        for name in &candidates {
            check_worker(name)?;
            let Some(vm) = vms.iter().find(|vm| &vm.name == name) else {
                continue;
            };
            match opened
                .store
                .acquire(name, &holder, pool.lease_ttl_secs)
                .await?
            {
                Acquire::Acquired { .. } => {
                    if vm.power_state() != PowerState::Running
                        && let Err(e) = self.wake_machine(&vm.id).await
                    {
                        if let Err(e) = opened.store.release(name, &holder.host, false).await {
                            tracing::warn!("could not give back the Lease on {name}: {e:#}");
                        }
                        // A later Worker may succeed, and this one may still come up.
                        tracing::warn!("could not wake {name}: {e:#}");
                        failed_wake
                            .get_or_insert_with(|| e.context(format!("could not wake {name}")));
                        continue;
                    }
                    return Ok(PoolOutcome::Acquired {
                        worker: name.clone(),
                    });
                }
                Acquire::Held(lease) => {
                    leased.get_or_insert(PoolOutcome::Leased {
                        worker: name.clone(),
                        host: lease.host,
                        label: lease.label,
                    });
                }
            }
        }
        // Not on to a Burst Fork: what kept a Worker from waking may stop a new Machine too.
        if let Some(e) = failed_wake {
            return Err(e);
        }
        match leased {
            Some(_) if burst && worker.is_none() => {
                self.burst_fork_with(&pool, &opened, &holder, &vms).await
            }
            Some(leased) => Ok(leased),
            None => bail!("There is no Machine named {}", candidates.join(" or ")),
        }
    }

    /// Forks a disposable `burst-<MMDD-HHMMSS>` Machine from the configured golden Snapshot,
    /// records it in `tracked_bursts` and `pending_forks`, and acquires its Lease.
    pub async fn pool_burst_fork(
        &self,
        label: Option<&str>,
        confirm_local_fallback: bool,
    ) -> Result<PoolOutcome> {
        let pool = self.enabled_pool()?;
        let opened = self.pool_open(&pool).await?;
        if opened.using_fallback && !confirm_local_fallback {
            return Ok(PoolOutcome::NeedsConfirmation);
        }
        let holder = self.pool_holder(label)?;
        let vms = self.pool_machines().await?;
        self.burst_fork_with(&pool, &opened, &holder, &vms).await
    }

    async fn burst_fork_with(
        &self,
        pool: &WorkerPoolSettings,
        opened: &Opened,
        holder: &Holder,
        vms: &[Vm],
    ) -> Result<PoolOutcome> {
        let snapshot = pool.golden_snapshot.trim();
        ensure!(
            !snapshot.is_empty() && !snapshot.starts_with('-'),
            "Configure a valid golden Snapshot name before Burst Forking"
        );
        ensure!(
            pool.max_vms > 0 && vms.len() < pool.max_vms as usize,
            "Cannot Burst Fork: all {} VM slots are in use ({}/{}). Raise Max VMs under Worker \
             Pool in Settings.",
            pool.max_vms,
            vms.len(),
            pool.max_vms
        );
        let name = format!("burst-{}", self.clock.now().format("%m%d-%H%M%S"));
        let cli = self.cli().await.context("The bruny CLI is not installed")?;
        let cmd = cli.background_command(
            "fork",
            [
                snapshot,
                "--snapshot",
                "--name",
                &name,
                "--no-agent-logins",
                "--json",
            ],
        );
        let printed = process::run(cmd, "", BURST_FORK_TIMEOUT).await;
        // Also after a failure, which may have left a Machine made.
        self.refresh_fleet().await;
        let unknown = || {
            format!("could not finish forking {name}; it may be running, check before trying again")
        };
        let printed = printed.with_context(unknown)?;
        let machine = forked_machines(&printed)
            // An empty answer says that none was made; one that cannot be read does not.
            .map_err(|e| {
                if e.is::<serde_json::Error>() {
                    e.context(unknown())
                } else {
                    e
                }
            })?
            .remove(0);
        check_worker(&machine.name)?;
        let created_at = self.clock.now();
        // Record both `pending_forks` (for T3 identity hygiene) and `tracked_bursts` (for safe
        // Release auto-delete across restarts) before acquiring the Lease.
        self.store.update(|state| {
            state.pending_forks.insert(machine.id.clone());
            state.tracked_bursts.insert(
                machine.name.clone(),
                TrackedBurst {
                    vm_name: machine.name.clone(),
                    vm_id: machine.id.clone(),
                    owner: holder.owner.clone(),
                    created_at,
                },
            );
            Ok(())
        })?;
        let acquired = opened
            .store
            .acquire(&machine.name, holder, pool.lease_ttl_secs)
            .await
            .with_context(|| {
                format!(
                    "{} is running but could not be leased; release it in t3bruny",
                    machine.name
                )
            })?;
        match acquired {
            Acquire::Acquired { .. } => Ok(PoolOutcome::Acquired {
                worker: machine.name,
            }),
            Acquire::Held(lease) => Ok(PoolOutcome::Leased {
                worker: machine.name,
                host: lease.host,
                label: lease.label,
            }),
        }
    }

    fn pool_holder(&self, label: Option<&str>) -> Result<Holder> {
        Ok(Holder {
            owner: self.pool_owner()?,
            host: host_short(),
            label: label
                .map(str::trim)
                .filter(|label| !label.is_empty())
                .unwrap_or(DEFAULT_LABEL)
                .to_owned(),
        })
    }

    /// Pauses a persistent Worker (seeing it Paused), or deletes a Burst Fork, and only then
    /// removes its Lease. Another host's unexpired Lease stops this unless `force`.
    ///
    /// A Burst Fork is deleted without confirmation only when this install recorded creating it
    /// in `tracked_bursts` (same `vm_id`) AND this install's persisted `owner` matches both the
    /// tracking record and the active Lease's `owner`.
    pub async fn pool_release(
        &self,
        worker: &str,
        force: bool,
        confirm_local_fallback: bool,
        confirm_burst_delete: bool,
    ) -> Result<PoolOutcome> {
        check_worker(worker)?;
        let pool = self.enabled_pool()?;
        let opened = self.pool_open(&pool).await?;
        if opened.using_fallback && !confirm_local_fallback {
            return Ok(PoolOutcome::NeedsConfirmation);
        }
        let host = host_short();
        let leased = |host, label| PoolOutcome::Leased {
            worker: worker.to_owned(),
            host,
            label,
        };
        if !force && let Some(lease) = opened.snapshot.foreign(worker, &host) {
            return Ok(leased(lease.host, lease.label));
        }
        let tracked = self
            .store
            .read(|state| state.tracked_bursts.get(worker).cloned());
        let is_burst = worker.starts_with("burst-") || tracked.is_some();
        let vm = self
            .pool_machines()
            .await?
            .into_iter()
            .find(|vm| vm.name == worker);
        ensure!(
            vm.is_some() || tracked.is_some() || opened.snapshot.locks.contains_key(worker),
            "There is no Machine named {worker}"
        );
        // A Machine that is gone leaves only its tracking record and Lease to remove.
        if let Some(vm) = vm {
            if is_burst {
                let caller_owner = self.pool_owner()?;
                let lease_owner = opened.snapshot.live(worker).map(|lease| lease.owner);
                let denial = burst_delete_denial(
                    tracked.as_ref(),
                    &vm.id,
                    &caller_owner,
                    lease_owner.as_deref(),
                );
                if let Some(reason) = denial
                    && !confirm_burst_delete
                {
                    return Ok(PoolOutcome::ConfirmBurstDelete {
                        worker: worker.to_owned(),
                        reason: reason.to_owned(),
                    });
                }
                self.delete_machine(&vm.id, true).await?;
                self.reap_deletes().await;
            } else {
                // Asks the Lease guard again, so a Lease taken meanwhile still counts.
                let options = PauseOptions {
                    include_foreign_leased: force,
                    include_unchecked: confirm_local_fallback,
                };
                if let PauseOutcome::SkippedForeignLease(lease) =
                    self.pause_machine_pipeline(&vm.id, options).await?
                {
                    return Ok(match lease.host {
                        Some(host) => leased(host, lease.label),
                        None => PoolOutcome::NeedsConfirmation,
                    });
                }
            }
        }
        if tracked.is_some() {
            self.store.update(|state| {
                state.tracked_bursts.remove(worker);
                Ok(())
            })?;
        }
        Ok(match opened.store.release(worker, &host, force).await? {
            Release::Released => PoolOutcome::Released {
                worker: worker.to_owned(),
            },
            Release::HeldElsewhere(lease) => leased(lease.host, lease.label),
        })
    }

    /// Removes the Lease, leaving the Machine as it is. Always confirmed by the user.
    pub async fn pool_force_unlock(&self, worker: &str, confirmed: bool) -> Result<PoolOutcome> {
        if !confirmed {
            bail!("Force Unlock needs confirmation");
        }
        check_worker(worker)?;
        let pool = self.enabled_pool()?;
        let opened = self.pool_open(&pool).await?;
        opened.store.release(worker, &host_short(), true).await?;
        Ok(PoolOutcome::Released {
            worker: worker.to_owned(),
        })
    }

    fn enabled_pool(&self) -> Result<WorkerPoolSettings> {
        let pool = self.settings().worker_pool;
        if !pool.enabled {
            bail!("The Worker Pool is off");
        }
        Ok(pool)
    }

    /// The `owner` of this install's Leases, the same after a restart.
    pub fn pool_owner(&self) -> Result<String> {
        if let Some(owner) = self.store.read(|state| state.pool_owner.clone()) {
            return Ok(owner);
        }
        self.store.update(|state| {
            let owner = state
                .pool_owner
                .get_or_insert_with(|| format!("t3bruny:{}", uuid::Uuid::new_v4()));
            Ok(owner.clone())
        })
    }

    async fn pool_machines(&self) -> Result<Vec<Vm>> {
        let client = self.signed_in().await?;
        let mut vms = client.list_vms().await?;
        self.store
            .read(|state| vms.retain(|vm| !state.pending_deletes.contains_key(&vm.id)));
        Ok(vms)
    }

    async fn pool_open(&self, pool: &WorkerPoolSettings) -> Result<Opened> {
        let local = LockStore::Local {
            root: self.paths.pool_lock_dir().to_owned(),
            clock: self.clock.clone(),
        };
        let this_host = host_short();
        let ssh = if lock_store::is_local(&pool.lock_host, &this_host) {
            Vec::new()
        } else {
            self.pool_ssh().await
        };
        lock_store::open(&pool.lock_host, &this_host, ssh, local).await
    }

    /// The `ssh` to reach the lock host with; on Windows the one inside WSL.
    async fn pool_ssh(&self) -> Vec<OsString> {
        if cfg!(windows) {
            let mut ssh: Vec<OsString> = vec!["wsl.exe".into()];
            if let Some(crate::bruny::BrunyCli::Wsl { distro, .. }) = self.cli().await {
                ssh.extend(["-d".into(), distro.into()]);
            }
            ssh.extend(["--exec".into(), "ssh".into()]);
            return ssh;
        }
        let found = which::which_in("ssh", self.env.path.as_ref(), "/");
        vec![found.map_or_else(|_| "ssh".into(), Into::into)]
    }

    fn bruny_pool_detected(&self) -> bool {
        let path = self.env.path.clone().unwrap_or_default();
        let dirs = std::env::split_paths(&path).chain(self.paths.cli_dirs().iter().cloned());
        std::env::join_paths(dirs.filter(|d| d.is_absolute()))
            .is_ok_and(|dirs| which::which_in("bruny-pool", Some(dirs), "/").is_ok())
    }
}

/// Why a `burst-*` Machine may not be deleted without explicit desktop confirmation; `None` only
/// when both tracked-by-`t3bruny` (same `vm_id`) and persisted-`owner` match hold.
fn burst_delete_denial(
    tracked: Option<&TrackedBurst>,
    vm_id: &str,
    caller_owner: &str,
    lease_owner: Option<&str>,
) -> Option<&'static str> {
    let Some(tracked) = tracked else {
        return Some("This Machine was not created as a Burst Fork by t3bruny.");
    };
    if tracked.vm_id != vm_id {
        return Some("This Machine's ID does not match the tracked Burst Fork record.");
    }
    if tracked.owner != caller_owner {
        return Some("This Burst Fork was created by a different Pool owner.");
    }
    match lease_owner {
        None => Some("No active Lease was found for this Burst Fork."),
        Some(owner) if owner != caller_owner => {
            Some("This Burst Fork's Lease is owned by another caller.")
        }
        Some(_) => None,
    }
}

/// Keeps pauses off Machines other hosts have leased. Allows everything while the pool is off.
#[derive(Default)]
pub struct WorkerPoolLeaseGuard {
    app: OnceLock<Weak<App>>,
}

impl WorkerPoolLeaseGuard {
    /// Once, when the app that holds this guard exists.
    pub fn bind(&self, app: &Arc<App>) {
        let _ = self.app.set(Arc::downgrade(app));
    }

    /// The Leases, if the pool is on and they can be read, and whether another computer may have
    /// one on `vm_name` that they do not show.
    async fn leases(&self, vm_name: &str) -> (Option<Opened>, bool) {
        let Some(app) = self.app.get().and_then(Weak::upgrade) else {
            return (None, false);
        };
        let Ok(pool) = app.enabled_pool() else {
            return (None, false);
        };
        let opened = app
            .pool_open(&pool)
            .await
            .inspect_err(|e| tracing::warn!("could not read the Leases: {e:#}"))
            .ok();
        let pooled = vm_name.starts_with("burst-") || pool.workers.iter().any(|w| w == vm_name);
        let unchecked = pooled && opened.as_ref().is_none_or(|o| o.using_fallback);
        (opened, unchecked)
    }
}

#[async_trait]
impl LeaseGuard for WorkerPoolLeaseGuard {
    async fn check_pause_allowed(&self, vm_name: &str) -> LeaseCheck {
        let (opened, unchecked) = self.leases(vm_name).await;
        let lease = opened.and_then(|opened| opened.snapshot.foreign(vm_name, &host_short()));
        match lease {
            None if unchecked => LeaseCheck::Unknown,
            None => LeaseCheck::Allowed,
            Some(lease) => LeaseCheck::LeasedElsewhere {
                expires_at: DateTime::from_timestamp(lease.expires_at, 0).unwrap_or_default(),
                host: lease.host,
                label: lease.label,
            },
        }
    }

    async fn is_leased(&self, vm_name: &str) -> bool {
        let (opened, unchecked) = self.leases(vm_name).await;
        unchecked || opened.is_some_and(|opened| opened.snapshot.live(vm_name).is_some())
    }
}
