//! The opt-in Worker Pool (ADR-0005): Leases on a few shared Machines, kept where `bruny-pool`
//! keeps them.

pub mod lock_store;

use crate::app::App;
use crate::bruny::{PowerState, Vm};
use crate::contracts::{LeaseCheck, LeaseGuard};
use crate::lifecycle::{PauseOptions, PauseOutcome};
use crate::store::WorkerPoolSettings;
use anyhow::{Result, bail};
use async_trait::async_trait;
use chrono::DateTime;
use lock_store::{Acquire, Holder, LockStore, Opened, Release};
use serde::Serialize;
use std::ffi::OsString;
use std::sync::{Arc, OnceLock, Weak};

/// The Lease label when none is given.
const DEFAULT_LABEL: &str = "t3bruny";

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolStatus {
    pub enabled: bool,
    pub bruny_pool_detected: bool,
    /// The lock host, or "local"; `None` while the pool is off.
    pub source: Option<String>,
    pub using_fallback: bool,
    /// The configured Workers, then any other locked Machine.
    pub workers: Vec<PoolWorker>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolWorker {
    pub name: String,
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
        let others = snapshot.locks.keys().filter(|w| !pool.workers.contains(w));
        status.workers = pool
            .workers
            .iter()
            .chain(others)
            .map(|name| PoolWorker {
                name: name.clone(),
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

    /// Leases `worker`, or else the first free persistent Worker, and wakes it.
    pub async fn pool_acquire(
        &self,
        worker: Option<&str>,
        label: Option<&str>,
        confirm_local_fallback: bool,
    ) -> Result<PoolOutcome> {
        let pool = self.enabled_pool()?;
        let opened = self.pool_open(&pool).await?;
        if opened.using_fallback && !confirm_local_fallback {
            return Ok(PoolOutcome::NeedsConfirmation);
        }
        let holder = Holder {
            owner: self.pool_owner()?,
            host: host_short(),
            label: label
                .map(str::trim)
                .filter(|label| !label.is_empty())
                .unwrap_or(DEFAULT_LABEL)
                .to_owned(),
        };
        let vms = self.pool_machines().await?;
        let candidates = match worker {
            Some(worker) => vec![worker.to_owned()],
            None => pool.workers.clone(),
        };
        let mut leased = None;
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
                        return Err(e);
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
        match leased {
            Some(leased) => Ok(leased),
            None => bail!("There is no Machine named {}", candidates.join(" or ")),
        }
    }

    /// Pauses the Worker, sees it Paused, and only then removes its Lease. Another host's
    /// unexpired Lease stops this unless `force`.
    pub async fn pool_release(
        &self,
        worker: &str,
        force: bool,
        confirm_local_fallback: bool,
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
        // A Machine that is gone leaves only its Lease to remove.
        if let Some(vm) = self
            .pool_machines()
            .await?
            .iter()
            .find(|vm| vm.name == worker)
        {
            // Asks the Lease guard again, so a Lease taken meanwhile still counts.
            let options = PauseOptions {
                include_foreign_leased: force,
            };
            if let PauseOutcome::SkippedForeignLease(lease) =
                self.pause_machine_pipeline(&vm.id, options).await?
            {
                return Ok(leased(lease.host, lease.label));
            }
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

    /// The Leases, if the pool is on and they can be read.
    async fn leases(&self) -> Option<Opened> {
        let app = self.app.get()?.upgrade()?;
        let pool = app.enabled_pool().ok()?;
        app.pool_open(&pool)
            .await
            .inspect_err(|e| tracing::warn!("could not read the Leases: {e:#}"))
            .ok()
    }
}

#[async_trait]
impl LeaseGuard for WorkerPoolLeaseGuard {
    async fn check_pause_allowed(&self, vm_name: &str) -> LeaseCheck {
        let lease = self
            .leases()
            .await
            .and_then(|opened| opened.snapshot.foreign(vm_name, &host_short()));
        match lease {
            None => LeaseCheck::Allowed,
            Some(lease) => LeaseCheck::LeasedElsewhere {
                expires_at: DateTime::from_timestamp(lease.expires_at, 0).unwrap_or_default(),
                host: lease.host,
                label: lease.label,
            },
        }
    }

    async fn is_leased(&self, vm_name: &str) -> bool {
        self.leases()
            .await
            .is_some_and(|opened| opened.snapshot.live(vm_name).is_some())
    }
}
