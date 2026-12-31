//! New machines. All are made with the `bruny` CLI: only it knows Starter Packages, and it signs
//! the coding agents in with the logins saved in Bruny's dashboard.

use super::Step;
use crate::app::App;
use crate::bruny::{BrunyCli, PowerState};
use crate::catalog::{Catalog, StarterPackage};
use crate::lifecycle::explain;
use crate::process;
use anyhow::{Context, Result, bail, ensure};
use chrono::TimeDelta;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

const CREATE_TIMEOUT: Duration = Duration::from_secs(120);
const START_TIMEOUT: TimeDelta = TimeDelta::minutes(10);
const LOOK_EVERY: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewMachine {
    /// Bruny picks one if there is none.
    pub name: Option<String>,
    pub region: String,
    pub plan: String,
    pub image: String,
    /// The one chosen in Bruny's dashboard if there is none.
    pub starter: Option<StarterPackage>,
    pub enable_t3_code: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CreatedMachine {
    pub id: String,
    pub name: String,
}

impl App {
    pub async fn catalog(&self) -> Result<Catalog> {
        let client = self.signed_in().await?;
        match self.catalog.get(&client).await {
            Ok(catalog) => Ok(catalog),
            Err(e) => {
                self.reject_key(&client, &e).await;
                Err(explain(e))
            }
        }
    }

    /// Returns once Bruny has taken the order. T3 Code is set up in the background, as soon as
    /// the machine runs.
    pub async fn create_machine(self: &Arc<Self>, new: NewMachine) -> Result<CreatedMachine> {
        let cli = self.cli().await.context("The bruny CLI is not installed")?;
        let machine = order(&cli, &new).await?;
        self.refresh_fleet().await;
        if new.enable_t3_code {
            self.enable_t3_code_once_reachable(machine.id.clone(), cli);
        }
        Ok(machine)
    }

    /// Sets T3 Code up on a new machine in the background.
    pub(crate) fn enable_t3_code_once_reachable(self: &Arc<Self>, vm_id: String, cli: BrunyCli) {
        let app = self.clone();
        tokio::spawn(async move {
            let work = async {
                app.wait_until_reachable(&vm_id, &cli).await?;
                app.adopt(&vm_id, false).await
            };
            if let Err(e) = app.provisioning(&vm_id, Step::Starting, work).await {
                tracing::warn!("could not set up T3 Code on {vm_id}: {e:#}");
            }
        });
    }

    /// Waits until a new machine runs and takes commands.
    async fn wait_until_reachable(&self, vm_id: &str, cli: &BrunyCli) -> Result<()> {
        let client = self.signed_in().await?;
        let deadline = self.clock.now() + START_TIMEOUT;
        loop {
            let vm = self.vm(&client, vm_id).await?;
            let (name, state) = (vm.name.clone(), vm.power_state());
            let failed = matches!(vm.status.as_str(), "failed" | "error");
            self.update_vm(vm_id, |known| *known = vm);
            if failed {
                bail!("Bruny could not start {name}");
            }
            ensure!(
                !matches!(state, PowerState::Paused | PowerState::Pausing),
                "{name} was paused"
            );
            if state == PowerState::Running {
                let hello = cli.background_command("exec", [&name, "--", "true"]);
                if process::run(hello, "", LOOK_EVERY * 6).await.is_ok() {
                    return Ok(());
                }
            }
            ensure!(self.clock.now() < deadline, "{name} is still not running");
            self.clock.sleep(LOOK_EVERY).await;
        }
    }
}

async fn order(cli: &BrunyCli, new: &NewMachine) -> Result<CreatedMachine> {
    let mut args = Vec::new();
    if let Some(starter) = new.starter {
        args.extend(["--starter", starter.id()]);
    }
    args.extend(["--no-wait", "--json"]);
    args.extend(["--region", &new.region, "--size", &new.plan]);
    args.extend(["--image", &new.image]);
    if let Some(name) = &new.name {
        ensure!(!name.starts_with('-'), "A name cannot start with a dash");
        args.push(name);
    }
    let printed = process::run(cli.background_command("create", args), "", CREATE_TIMEOUT).await?;
    serde_json::from_str(&printed)
        .context("Bruny made a Machine, but t3bruny does not understand its answer")
}

/// `fork --json` prints one machine, or an array of them.
#[derive(Deserialize)]
#[serde(untagged)]
enum Forked {
    Many(Vec<CreatedMachine>),
    One(CreatedMachine),
}

/// The machines `fork --json` made, at least one. A line such as `calm-otter is running (4s).`
/// for each comes before the JSON.
pub(crate) fn forked_machines(printed: &str) -> Result<Vec<CreatedMachine>> {
    let json: String = printed
        .lines()
        .skip_while(|line| !line.starts_with(['{', '[']))
        .collect();
    let machines = match serde_json::from_str(&json)
        .context("Bruny forked, but t3bruny does not understand its answer")?
    {
        Forked::Many(machines) => machines,
        Forked::One(machine) => vec![machine],
    };
    ensure!(
        !machines.is_empty(),
        "Bruny made no Machine: the account's credit or limits, or the room on the host, \
         stopped it"
    );
    Ok(machines)
}
