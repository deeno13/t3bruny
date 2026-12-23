//! The tools agents can call. Deleting a Machine, unlocking its Delete Lock, making a Port Link
//! public, Force Unlock and restoring a Snapshot are deliberately not among them (ADR-0005).

use crate::app::App;
use crate::lifecycle::PauseOptions;
use anyhow::{Context, Result, anyhow};
use chrono::TimeDelta;
use futures_util::future::BoxFuture;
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
    ]
}

async fn list_machines(app: Arc<App>) -> Result<String> {
    app.signed_in().await?;
    // The app polls anyway; ask Bruny only when that answer is old or not there yet.
    let fresh = app
        .fleet()
        .refreshed_at
        .is_some_and(|at| app.clock.now() - at < TimeDelta::seconds(30));
    if !fresh {
        app.refresh_fleet().await;
    }
    let fleet = app.fleet();
    if fleet.refreshed_at.is_none() {
        let why = fleet.error.as_deref().unwrap_or("Bruny has not answered");
        return Err(anyhow!("could not list the machines: {why}"));
    }
    Ok(serde_json::to_string(&fleet)?)
}

async fn wake_machine(app: Arc<App>, arguments: Value) -> Result<String> {
    let (id, name) = machine(&app, &arguments).await?;
    app.wake_machine(&id).await?;
    Ok(format!("{name} is running."))
}

async fn pause_machine(app: Arc<App>, arguments: Value) -> Result<String> {
    let (id, _) = machine(&app, &arguments).await?;
    let options = PauseOptions {
        include_foreign_leased: false,
    };
    let outcome = app.pause_machine_pipeline(&id, options).await?;
    Ok(serde_json::to_string(&outcome)?)
}

/// The id and name of the machine the `machine` argument means.
async fn machine(app: &App, arguments: &Value) -> Result<(String, String)> {
    let wanted = arguments["machine"]
        .as_str()
        .context("`machine` is required: a machine name or id")?;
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
