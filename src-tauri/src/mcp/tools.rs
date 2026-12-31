//! The tools agents can call. Deleting a Machine, unlocking its Delete Lock, making a Port Link
//! public, Force Unlock and restoring a Snapshot are deliberately not among them (ADR-0005).

use crate::app::App;
use crate::bruny::PowerState;
use crate::catalog::StarterPackage;
use crate::lifecycle::{ForeignLease, PauseOptions, PauseOutcome};
use crate::port_links;
use crate::provision::NewMachine;
use crate::telemetry::{METRICS_INTERVAL, MetricsSnapshot};
use crate::worker_pool::PoolOutcome;
use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::TimeDelta;
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::Arc;

/// Runs a tool with the call's `arguments`, `null` when it sent none. The text is the answer.
pub type Run = fn(Arc<App>, Value) -> BoxFuture<'static, Result<String>>;

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    /// The JSON Schema of `arguments`.
    pub input_schema: Value,
    pub run: Run,
}

impl Tool {
    /// As `tools/list` shows it.
    pub(super) fn describe(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": self.input_schema,
        })
    }
}

pub fn core() -> Vec<Tool> {
    let machine = json!({
        "type": "object",
        "properties": { "machine": { "type": "string", "description": "Machine name or id" } },
        "required": ["machine"],
    });
    vec![
        Tool {
            name: "list_machines",
            description: "Lists the user's Bruny machines: id, name, powerState (running, waking, \
                          paused or other), plan, region, Delete Lock, and localPort for \
                          T3-Managed Machines. Never wakes one.",
            input_schema: json!({ "type": "object", "properties": {} }),
            run: |app, _| Box::pin(list_machines(app)),
        },
        Tool {
            name: "wake_machine",
            description: "Wakes a Paused machine and waits until it runs. The user pays while it \
                          runs.",
            input_schema: machine.clone(),
            run: |app, arguments| Box::pin(wake_machine(app, arguments)),
        },
        Tool {
            name: "pause_machine",
            description: "Pauses a machine, keeping its memory and disk. A machine leased by \
                          another host is skipped.",
            input_schema: machine,
            run: |app, arguments| Box::pin(pause_machine(app, arguments)),
        },
        Tool {
            name: "get_metrics",
            description: "The last 15 minutes of a machine's CPU, RAM and disk use. Never wakes \
                          it: a machine that is not running answers with what was last seen, if \
                          anything.",
            input_schema: schema(
                json!({ "vm_id_or_name": text("Machine name or id") }),
                &["vm_id_or_name"],
            ),
            run: |app, arguments| Box::pin(get_metrics(app, arguments)),
        },
        Tool {
            name: "create_machine",
            description: "Creates a new machine. The user pays while it runs.",
            input_schema: schema(
                json!({
                    "region": text("Region id, as list_machines shows for an existing machine"),
                    "plan": text("Size id, as list_machines shows for an existing machine"),
                    "image": text("Image id, as list_machines shows for an existing machine"),
                    "name": text("Bruny picks one if there is none"),
                    "starter": {
                        "type": "string",
                        "enum": ["default", "laravel", "typescript", "java", "motion", "marketing"],
                        "description": "Starter Package",
                    },
                    "enable_t3_code": { "type": "boolean", "description": "Set up T3 Code on it" },
                }),
                &["region", "plan", "image"],
            ),
            run: |app, arguments| Box::pin(create_machine(app, arguments)),
        },
        Tool {
            name: "create_snapshot",
            description: "Takes a Snapshot of a running machine's disk and memory.",
            input_schema: schema(
                json!({
                    "vm_id_or_name": text("Machine name or id"),
                    "name": text("Name of the Snapshot"),
                    "description": text("What it is for"),
                }),
                &["vm_id_or_name", "name"],
            ),
            run: |app, arguments| Box::pin(create_snapshot(app, arguments)),
        },
        Tool {
            name: "fork_snapshot",
            description: "Creates new machines from a Snapshot. The user pays while they run.",
            input_schema: schema(
                json!({
                    "snapshot": text("Snapshot name or id"),
                    "name": text("Name of the new machine"),
                    "count": { "type": "integer", "minimum": 1, "maximum": 10, "default": 1 },
                    "enable_t3_code": { "type": "boolean", "description": "Set up T3 Code on them" },
                }),
                &["snapshot"],
            ),
            run: |app, arguments| Box::pin(fork_snapshot(app, arguments)),
        },
        Tool {
            name: "manage_port_links",
            description: "Lists, creates, deletes or renames a machine's Port Links. They are \
                          token-protected: the url carries the token, so treat it as a secret. \
                          Making one public is not possible here.",
            input_schema: schema(
                json!({
                    "action": { "type": "string", "enum": ["list", "create", "delete", "rename"] },
                    "vm_id_or_name": text("Machine name or id"),
                    "port": {
                        "type": ["integer", "string"],
                        "description": "The port to create a link to, or the port or id of the \
                                        link to delete or rename",
                    },
                    "name": text("The new subdomain, to rename (paid plans)"),
                }),
                &["action", "vm_id_or_name"],
            ),
            run: |app, arguments| Box::pin(manage_port_links(app, arguments)),
        },
        // Offered only while the Worker Pool is on: every `pool_` tool is.
        Tool {
            name: "pool_status",
            description: "The Worker Pool: where its Leases are kept, and who holds which Worker.",
            input_schema: schema(json!({}), &[]),
            run: |app, _| Box::pin(pool_status(app)),
        },
        Tool {
            name: "pool_acquire",
            description: "Leases a Worker, the first free one unless named, and wakes it. The \
                          user pays while it runs. The Lease expires; pool_status shows \
                          remainingSecs, and another computer may then take the Worker.",
            input_schema: schema(
                json!({
                    "worker": text("Worker name"),
                    "label": text(
                        "What it is leased for; use one of your own, so pool_status shows which \
                         Lease is yours"
                    ),
                    "burst": {
                        "type": "boolean",
                        "description": "Fork a disposable machine if every Worker is leased",
                    },
                }),
                &[],
            ),
            run: |app, arguments| Box::pin(pool_acquire(app, arguments)),
        },
        Tool {
            name: "pool_release",
            description: "Pauses a Worker, or deletes a Burst Fork this computer made, and ends \
                          its Lease. One leased by another host is left alone.",
            input_schema: schema(json!({ "worker": text("Worker name") }), &["worker"]),
            run: |app, arguments| Box::pin(pool_release(app, arguments)),
        },
    ]
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required })
}

fn text(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T> {
    let arguments = match arguments {
        Value::Null => json!({}),
        arguments => arguments,
    };
    serde_json::from_value(arguments).context("invalid arguments")
}

async fn list_machines(app: Arc<App>) -> Result<String> {
    app.signed_in().await?;
    refresh_if_old(&app).await;
    let mut fleet = app.fleet();
    for machine in &mut fleet.machines {
        // What the user wrote is not for other agents.
        machine.undelivered.clear();
    }
    if fleet.refreshed_at.is_none() {
        let why = fleet.error.as_deref().unwrap_or("Bruny has not answered");
        return Err(anyhow!("could not list the machines: {why}"));
    }
    Ok(serde_json::to_string(&fleet)?)
}

async fn refresh_if_old(app: &App) {
    // The app polls anyway; ask Bruny only when that answer is old or not there yet.
    let fresh = app
        .fleet()
        .refreshed_at
        .is_some_and(|at| app.clock.now() - at < TimeDelta::seconds(30));
    if !fresh {
        app.refresh_fleet().await;
    }
}

async fn wake_machine(app: Arc<App>, arguments: Value) -> Result<String> {
    let (id, name) = machine(&app, &arguments, "machine").await?;
    app.wake_machine(&id).await?;
    Ok(format!("{name} is running."))
}

async fn pause_machine(app: Arc<App>, arguments: Value) -> Result<String> {
    let (id, _) = machine(&app, &arguments, "machine").await?;
    let outcome = app
        .pause_machine_pipeline(&id, PauseOptions::default())
        .await?;
    if let PauseOutcome::SkippedForeignLease(ForeignLease {
        host: None,
        vm_name,
        ..
    }) = &outcome
    {
        return Err(needs_the_user(&format!(
            "The Lease on {vm_name} could not be checked, so another computer may be using it. \
             Pausing it needs the user's confirmation in t3bruny."
        )));
    }
    Ok(serde_json::to_string(&outcome)?)
}

async fn get_metrics(app: Arc<App>, arguments: Value) -> Result<String> {
    app.signed_in().await?;
    // Whether it is running, as of now.
    refresh_if_old(&app).await;
    let (id, name) = machine(&app, &arguments, "vm_id_or_name").await?;
    let fleet = app.fleet();
    let state = fleet.machines.iter().find(|m| m.id == id);
    let state = state.map_or(PowerState::Other, |m| m.power_state);
    let cached = app.telemetry.snapshot(&id);
    let answer = |snapshot: MetricsSnapshot| {
        let mut answer = serde_json::to_value(snapshot)?;
        answer["name"] = json!(name);
        answer["powerState"] = json!(state);
        Ok(answer.to_string())
    };
    if state != PowerState::Running {
        let Some(cached) = cached else {
            bail!("{name} is not running and no metrics of it have been seen; wake it first");
        };
        return answer(cached);
    }
    let fresh = cached.filter(|cached| {
        let age = (app.clock.now() - cached.fetched_at).to_std();
        cached.error.is_none() && age.is_ok_and(|age| age < METRICS_INTERVAL)
    });
    if let Some(fresh) = fresh {
        return answer(fresh);
    }
    let client = app.signed_in().await?;
    let metrics = match client.get_vm_metrics(&id).await {
        Ok(metrics) => metrics,
        Err(e) => {
            app.reject_key(&client, &e).await;
            return Err(e.into());
        }
    };
    let snapshot = MetricsSnapshot {
        vm_id: id,
        metrics,
        fetched_at: app.clock.now(),
        error: None,
    };
    app.telemetry.record(snapshot.clone());
    answer(snapshot)
}

async fn create_machine(app: Arc<App>, arguments: Value) -> Result<String> {
    #[derive(Deserialize)]
    struct Arguments {
        region: String,
        plan: String,
        image: String,
        name: Option<String>,
        starter: Option<StarterPackage>,
        #[serde(default)]
        enable_t3_code: bool,
    }
    let new: Arguments = parse(arguments)?;
    app.signed_in().await?;
    let machine = app
        .create_machine(NewMachine {
            name: new.name,
            region: new.region,
            plan: new.plan,
            image: new.image,
            starter: new.starter,
            enable_t3_code: new.enable_t3_code,
        })
        .await?;
    Ok(serde_json::to_string(&machine)?)
}

async fn create_snapshot(app: Arc<App>, arguments: Value) -> Result<String> {
    let name = arguments["name"].as_str().context("`name` is required")?;
    let (id, _) = machine(&app, &arguments, "vm_id_or_name").await?;
    let description = arguments["description"].as_str();
    let snapshot = app.create_snapshot(&id, Some(name), description).await?;
    Ok(serde_json::to_string(&snapshot)?)
}

async fn fork_snapshot(app: Arc<App>, arguments: Value) -> Result<String> {
    #[derive(Deserialize)]
    struct Arguments {
        snapshot: String,
        name: Option<String>,
        count: Option<u8>,
        #[serde(default)]
        enable_t3_code: bool,
    }
    let fork: Arguments = parse(arguments)?;
    app.signed_in().await?;
    let machines = app
        .fork_from_snapshot(
            &fork.snapshot,
            fork.name.as_deref(),
            fork.count.unwrap_or(1),
            fork.enable_t3_code,
        )
        .await?;
    Ok(serde_json::to_string(&machines)?)
}

/// Never calls `set_port_link_public`: agents get token-protected links only.
async fn manage_port_links(app: Arc<App>, arguments: Value) -> Result<String> {
    let action = arguments["action"].as_str().unwrap_or_default();
    let asks_public = !matches!(
        arguments.get("public"),
        None | Some(Value::Null | Value::Bool(false))
    );
    ensure!(
        action != "public" && !asks_public,
        "A Port Link cannot be made public over MCP; only the user can, in t3bruny"
    );
    ensure!(
        matches!(action, "list" | "create" | "delete" | "rename"),
        "`action` must be list, create, delete or rename"
    );
    let (_, vm) = machine(&app, &arguments, "vm_id_or_name").await?;
    let cli = app.cli().await.context("The bruny CLI is not installed")?;
    let port = || match &arguments["port"] {
        Value::String(port) => Ok(port.clone()),
        Value::Number(port) => Ok(port.to_string()),
        _ => Err(anyhow!("`port` is required")),
    };
    Ok(match action {
        "list" => serde_json::to_string(&port_links::list_port_links(&cli, &vm).await?)?,
        "create" => {
            let port = port()?.parse().context("`port` must be a port number")?;
            serde_json::to_string(&port_links::create_port_link(&cli, &vm, port).await?)?
        }
        "delete" => {
            port_links::delete_port_link(&cli, &vm, &port()?).await?;
            format!("Deleted the Port Link of {vm}.")
        }
        _ => {
            let name = arguments["name"].as_str().context("`name` is required")?;
            // It goes on a command line, where a dash would make it an option.
            ensure!(!name.starts_with('-'), "A name cannot start with a dash");
            let link = port_links::rename_port_link(&cli, &vm, &port()?, name).await?;
            serde_json::to_string(&link)?
        }
    })
}

async fn pool_status(app: Arc<App>) -> Result<String> {
    Ok(serde_json::to_string(&app.pool_status().await?)?)
}

async fn pool_acquire(app: Arc<App>, arguments: Value) -> Result<String> {
    #[derive(Deserialize)]
    struct Arguments {
        worker: Option<String>,
        label: Option<String>,
        #[serde(default)]
        burst: bool,
    }
    let wanted: Arguments = parse(arguments)?;
    let (worker, label) = (wanted.worker.as_deref(), wanted.label.as_deref());
    // Never confirms the local fallback: that is for the user.
    let outcome = app.pool_acquire(worker, label, false, wanted.burst).await?;
    pool_answer(&app, outcome).await
}

async fn pool_release(app: Arc<App>, arguments: Value) -> Result<String> {
    let worker = arguments["worker"]
        .as_str()
        .context("`worker` is required")?;
    // An id means the Machine too. A Machine that is gone keeps its name for its Lease.
    let worker = match machine(&app, &arguments, "worker").await {
        Ok((_, name)) => name,
        Err(_) => worker.to_owned(),
    };
    // Never forces, nor confirms the local fallback or a delete.
    let outcome = app.pool_release(&worker, false, false, false).await?;
    pool_answer(&app, outcome).await
}

/// What needs the user's confirmation fails with a `code` an agent can tell apart.
async fn pool_answer(app: &App, outcome: PoolOutcome) -> Result<String> {
    let message = match &outcome {
        PoolOutcome::NeedsConfirmation => {
            // The outcome does not carry why, so ask the lock host again.
            let status = app.pool_status().await.ok();
            let why = status.and_then(|status| status.fallback_reason);
            let why = why.map(|why| format!(" Reason: {why}")).unwrap_or_default();
            format!(
                "The lock host is unreachable. Falling back to local locks needs the user's \
                 confirmation in t3bruny.{why}"
            )
        }
        PoolOutcome::ConfirmBurstDelete { worker, reason } => format!(
            "Releasing {worker} would delete it, which needs the user's confirmation in \
             t3bruny. {reason}"
        ),
        _ => return Ok(serde_json::to_string(&outcome)?),
    };
    Err(needs_the_user(&message))
}

fn needs_the_user(message: &str) -> anyhow::Error {
    let error = json!({ "code": "desktop_confirmation_required", "message": message });
    anyhow!("{error}")
}

/// The id and name of the machine the argument called `key` means.
async fn machine(app: &App, arguments: &Value, key: &str) -> Result<(String, String)> {
    let wanted = arguments[key]
        .as_str()
        .with_context(|| format!("`{key}` is required: a machine name or id"))?;
    app.signed_in().await?;
    let find = || {
        let machines = app.fleet().machines;
        let by_id = machines.iter().find(|m| m.id == wanted);
        by_id
            .or_else(|| machines.iter().find(|m| m.name == wanted))
            .map(|m| (m.id.clone(), m.name.clone()))
    };
    if let Some(found) = find() {
        return Ok(found);
    }
    // It may be newer than the last poll.
    app.refresh_fleet().await;
    find().with_context(|| format!("no machine is called {wanted}; see list_machines"))
}
