//! Snapshots, Instant Fork and Time-Travel Restore, all through the `bruny` CLI (ADR-0004).

use crate::app::App;
use crate::bruny::{BrunyCli, PowerState, Vm};
use crate::contracts::Transport;
use crate::process::{self, ProcessError};
use crate::provision::{CreatedMachine, forked_machines};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;

const LIST_TIMEOUT: Duration = Duration::from_secs(60);
/// `snapshot create`, `fork` and `restore` return once Bruny has done the work.
const WORK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_NAME: usize = 80;
const MAX_DESCRIPTION: usize = 500;
const MAX_FORKS: u8 = 10;

/// A Snapshot as `bruny snapshot list --json` prints it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all(serialize = "camelCase"), default)]
pub struct Snapshot {
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: String,
    pub status: String,
    pub region: String,
    pub plan: String,
    pub image: String,
    pub source_vm_id: Option<String>,
    pub source_vm_name: String,
    /// Whether a fork resumes its memory rather than booting from its disk.
    pub instant: bool,
    pub created_at: String,
    pub ready_at: Option<String>,
    pub expires_at: Option<String>,
    /// How many machines were made from it.
    pub machines: u32,
}

enum Source<'a> {
    Machine(&'a str),
    Snapshot(&'a str),
}

impl App {
    /// The Snapshots this account took, newest first.
    pub async fn list_snapshots(&self) -> Result<Vec<Snapshot>> {
        let cli = self.require_cli().await?;
        let cmd = cli.background_command("snapshot", ["list", "--json"]);
        let printed = process::run(cmd, "", LIST_TIMEOUT).await?;
        let snapshots: Option<Vec<Snapshot>> = serde_json::from_str(&printed)
            .context("t3bruny does not understand Bruny's list of Snapshots")?;
        Ok(snapshots.unwrap_or_default())
    }

    /// Takes a Snapshot of a running machine. Bruny names it if no name is given.
    pub async fn create_snapshot(
        &self,
        vm_id: &str,
        name: Option<&str>,
        description: Option<&str>,
    ) -> Result<Snapshot> {
        if let Some(name) = name {
            check_name(name)?;
        }
        ensure!(
            description.is_none_or(|d| d.chars().count() <= MAX_DESCRIPTION),
            "A description can have {MAX_DESCRIPTION} characters at most"
        );
        let cli = self.require_cli().await?;
        let vm = self.running_vm(vm_id, "snapshotted").await?;
        let mut args = vec!["create", &vm.name, "--json"];
        if let Some(name) = name {
            args.extend(["--name", name]);
        }
        if let Some(description) = description {
            args.extend(["--description", description]);
        }
        let cmd = cli.background_command("snapshot", args);
        let printed = process::run(cmd, "", WORK_TIMEOUT)
            .await
            .map_err(|e| unfinished("Snapshot", e))?;
        serde_json::from_str(&printed)
            .context("Bruny took a Snapshot, but t3bruny does not understand its answer")
    }

    /// Makes `count` new machines from a running one.
    pub async fn fork_from_machine(
        self: &Arc<Self>,
        vm_id: &str,
        new_name: Option<&str>,
        count: u8,
        enable_t3_code: bool,
    ) -> Result<Vec<CreatedMachine>> {
        let vm = self.running_vm(vm_id, "forked").await?;
        self.fork(Source::Machine(&vm.name), new_name, count, enable_t3_code)
            .await
    }

    /// Makes `count` new machines from a Snapshot, given by name or id.
    pub async fn fork_from_snapshot(
        self: &Arc<Self>,
        snapshot: &str,
        new_name: Option<&str>,
        count: u8,
        enable_t3_code: bool,
    ) -> Result<Vec<CreatedMachine>> {
        check_reference(snapshot)?;
        self.fork(Source::Snapshot(snapshot), new_name, count, enable_t3_code)
            .await
    }

    /// Returns once the machines run. T3 Code is set up on them in the background, each with an
    /// identity of its own.
    async fn fork(
        self: &Arc<Self>,
        source: Source<'_>,
        new_name: Option<&str>,
        count: u8,
        enable_t3_code: bool,
    ) -> Result<Vec<CreatedMachine>> {
        ensure!(
            (1..=MAX_FORKS).contains(&count),
            "Between 1 and {MAX_FORKS} Machines can be forked at once"
        );
        if let Some(name) = new_name {
            check_name(name)?;
        }
        let cli = self.require_cli().await?;
        let (source, kind) = match source {
            Source::Machine(name) => (name, "--machine"),
            Source::Snapshot(reference) => (reference, "--snapshot"),
        };
        let count = count.to_string();
        let mut args = vec![source, kind, "--count", &count, "--json"];
        if let Some(name) = new_name {
            args.extend(["--name", name]);
        }
        let cmd = cli.background_command("fork", args);
        let printed = process::run(cmd, "", WORK_TIMEOUT).await;
        // Also after a failure, which may have left some machines made.
        self.refresh_fleet().await;
        let machines = forked_machines(&printed.map_err(|e| unfinished("fork", e))?)?;
        // Each carries a copy of a T3 identity until it is set up, whenever that is.
        self.store.update(|state| {
            state
                .pending_forks
                .extend(machines.iter().map(|m| m.id.clone()));
            Ok(())
        })?;
        if enable_t3_code {
            for machine in &machines {
                self.enable_t3_code_once_reachable(machine.id.clone(), cli.clone());
            }
        }
        Ok(machines)
    }

    /// Rolls a machine back to a Snapshot. A running one is saved first, for 7 days; a Paused one
    /// is not, so there is no undoing it.
    pub async fn restore_snapshot(
        &self,
        vm_id: &str,
        snapshot: &str,
        confirmed: bool,
    ) -> Result<()> {
        ensure!(confirmed, "Restoring a Snapshot needs confirmation");
        check_reference(snapshot)?;
        let cli = self.require_cli().await?;
        let client = self.signed_in().await?;
        let shown = self.cached_vms().iter().find(|vm| vm.id == vm_id).cloned();
        let vm = self.vm(&client, vm_id).await?;
        let state = vm.power_state();
        ensure!(
            matches!(state, PowerState::Running | PowerState::Paused),
            "{} can be restored only while it is running or Paused",
            vm.name
        );
        // The user confirmed what the fleet showed, which promised an undo.
        if state == PowerState::Paused
            && shown.is_some_and(|shown| shown.power_state() != PowerState::Paused)
        {
            self.update_vm(vm_id, |known| *known = vm.clone());
            bail!(
                "{} has been Paused meanwhile, so a restore can no longer be undone. Confirm again.",
                vm.name
            );
        }
        self.clear_idle_nudge(vm_id);
        // Nothing of T3 Code's may reach the machine while it is rolled back.
        let had_proxy = self.proxies.suspend(vm_id).await;
        let restored = self.roll_back(&cli, &vm, snapshot).await;
        if had_proxy && let Err(e) = self.proxies.start(vm_id).await {
            tracing::error!("could not restart the proxy of {vm_id}: {e:#}");
        }
        restored
    }

    async fn roll_back(&self, cli: &BrunyCli, vm: &Vm, snapshot: &str) -> Result<()> {
        self.forget_t3_state(&vm.id).await?;
        let cmd = cli.background_command("restore", [&vm.name, snapshot, "--yes"]);
        let restored = process::run(cmd, "", WORK_TIMEOUT).await;
        // A refused restore changed nothing, so what was recorded can still be read.
        if matches!(restored, Ok(_) | Err(ProcessError::TimedOut(_)))
            && let Err(e) = self.drop_recordings(&vm.id)
        {
            // Tried again once the server is checked, since its version is not known any more.
            tracing::error!("after the restore of {}: {e:#}", vm.name);
        }
        self.refresh_fleet().await;
        restored.map_err(|e| unfinished("restore", e))?;
        // A Paused machine is checked when it is next woken.
        let running = self
            .cached_vms()
            .iter()
            .any(|now| now.id == vm.id && now.power_state() == PowerState::Running);
        if running {
            self.sync_t3_version_on_wake(&vm.id).await;
        }
        Ok(())
    }

    /// Drops what is known of a machine's T3 server, which a restore rolls back, but not what was
    /// recorded of it. With no version recorded, the SSH key, host key pin and server are all
    /// checked again.
    async fn forget_t3_state(&self, vm_id: &str) -> Result<()> {
        self.transport.close_tunnel(vm_id).await;
        if let Some(transport) = self.lifecycle.transport() {
            transport.close_tunnel(vm_id).await;
        }
        self.store.update(|state| {
            if let Some(record) = state.machines.get_mut(vm_id) {
                record.t3_server_version = None;
                record.cache_stale = true;
                record.pause_op_id = None;
                record.paused_at = None;
                // The Snapshot may be older than the token, so a new one is asked for.
                record.upstream_token = None;
            }
            Ok(())
        })
    }

    fn drop_recordings(&self, vm_id: &str) -> Result<()> {
        match std::fs::remove_dir_all(self.paths.recordings_dir(vm_id)) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                Err(e).context("could not drop the Machine's cached T3 state")
            }
            _ => Ok(()),
        }
    }

    async fn require_cli(&self) -> Result<BrunyCli> {
        self.cli().await.context("The bruny CLI is not installed")
    }

    async fn running_vm(&self, vm_id: &str, action: &str) -> Result<Vm> {
        let client = self.signed_in().await?;
        let vm = self.vm(&client, vm_id).await?;
        ensure!(
            vm.power_state() == PowerState::Running,
            "Only a running Machine can be {action}, and {} is not",
            vm.name
        );
        Ok(vm)
    }
}

/// Only `bruny` was stopped by a timeout: Bruny goes on with what it was asked for.
fn unfinished(work: &str, error: ProcessError) -> anyhow::Error {
    match error {
        ProcessError::TimedOut(limit) => anyhow!(
            "Bruny has not finished the {work} after {} minutes. It may still complete, so check \
             before trying again.",
            limit.as_secs() / 60
        ),
        e => e.into(),
    }
}

/// A name for something new: nothing a command line or a shell could take another way.
fn check_name(name: &str) -> Result<()> {
    let safe = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    ensure!(
        name.len() <= MAX_NAME
            && name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name.chars().all(safe),
        "A name has up to {MAX_NAME} letters, digits, dots, dashes and underscores, and starts \
         with a letter or digit"
    );
    Ok(())
}

/// The name or id of something there already, which may have been named elsewhere.
fn check_reference(reference: &str) -> Result<()> {
    ensure!(
        !reference.is_empty() && !reference.starts_with('-'),
        "That is not a Snapshot's name or id"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_says_that_bruny_may_still_finish() {
        let late = unfinished("fork", ProcessError::TimedOut(WORK_TIMEOUT)).to_string();
        assert!(
            late.starts_with("Bruny has not finished the fork after 10 minutes. It may still"),
            "{late}"
        );
        let refused = unfinished("fork", ProcessError::Failed("no such snapshot".into()));
        assert_eq!(refused.to_string(), "no such snapshot");
    }

    #[test]
    fn new_names_cannot_pass_for_flags_or_shell_code() {
        for name in ["dev-golden", "v1.2_b", "a"] {
            assert!(check_name(name).is_ok(), "{name}");
        }
        let long = "a".repeat(MAX_NAME + 1);
        for name in ["", "-x", ".x", "a b", "a;b", "$(x)", "é", long.as_str()] {
            assert!(check_name(name).is_err(), "{name}");
        }
        assert!(check_reference("Before the upgrade").is_ok());
        assert!(check_reference("--yes").is_err() && check_reference("").is_err());
    }
}
