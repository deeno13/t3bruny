//! Runs the proxy of every T3-Managed Machine, each on its permanent port.

use super::machine::{ProxyContext, ProxyMachine};
use super::serve;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

/// How long requests under way get to finish when a proxy stops.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

pub struct ProxyManager {
    context: ProxyContext,
    /// By VM id.
    running: Mutex<HashMap<String, Running>>,
    /// Held while a proxy starts or stops, so that happens once at a time.
    changing: tokio::sync::Mutex<()>,
}

struct Running {
    machine: Arc<ProxyMachine>,
    server: JoinHandle<()>,
}

impl ProxyManager {
    pub fn new(context: ProxyContext) -> Self {
        Self {
            context,
            running: Mutex::default(),
            changing: Default::default(),
        }
    }

    /// Starts the proxy of every T3-Managed Machine. One that cannot start does not hold up the
    /// others.
    pub async fn start_all(&self) {
        let read = |state: &crate::store::State| state.machines.keys().cloned().collect();
        let vm_ids: Vec<String> = self.context.store.read(read);
        for vm_id in vm_ids {
            if let Err(e) = self.start(&vm_id).await {
                tracing::error!("could not start the proxy of {vm_id}: {e:#}");
            }
        }
    }

    /// Starts the machine's proxy unless it runs already. Asks nothing of the machine.
    pub async fn start(&self, vm_id: &str) -> Result<Arc<ProxyMachine>> {
        let _changing = self.changing.lock().await;
        if let Some(machine) = self.machine(vm_id) {
            return Ok(machine);
        }
        let machine = ProxyMachine::new(vm_id, self.context.clone())?;
        let record = machine.record().context("T3 Code is not enabled on it")?;
        let (port, server) = serve(machine.clone(), record.local_port).await?;
        tracing::info!("the proxy of {vm_id} listens on 127.0.0.1:{port}");
        let running = Running {
            machine: machine.clone(),
            server,
        };
        self.running
            .lock()
            .unwrap()
            .insert(vm_id.to_owned(), running);
        Ok(machine)
    }

    /// The machine as its running proxy sees it.
    pub fn machine(&self, vm_id: &str) -> Option<Arc<ProxyMachine>> {
        let running = self.running.lock().unwrap();
        running.get(vm_id).map(|r| r.machine.clone())
    }

    /// Whether an agent works on the machine. False for a Plain VM: nothing looks into those.
    pub fn has_active_turn(&self, vm_id: &str) -> bool {
        match self.machine(vm_id) {
            Some(machine) => machine.has_active_turn(),
            // Its proxy is not up yet.
            None => (self.context.store).read(|state| state.machines.contains_key(vm_id)),
        }
    }

    /// Records the machine's T3 state right before it is paused.
    pub async fn capture(&self, vm_id: &str) -> Result<()> {
        let machine = self.machine(vm_id).context("its proxy does not run")?;
        machine.capture_before_pause().await.map(|_| ())
    }

    /// A link to pair T3 Code with the machine, good for one use within 15 minutes.
    pub fn pairing_url(&self, vm_id: &str) -> Result<String> {
        let machine = self.machine(vm_id).context("its proxy does not run")?;
        let port = machine.record().context("it was deleted")?.local_port;
        let code = machine.auth.new_pairing_code();
        Ok(format!("http://127.0.0.1:{port}/pair#token={code}"))
    }

    /// Frees the machine's port, closes its sockets and tunnel and drops what was recorded, for
    /// when it is deleted.
    pub async fn stop(&self, vm_id: &str) {
        let _changing = self.changing.lock().await;
        if let Some(machine) = self.halt(vm_id).await {
            machine.recordings.delete();
            machine.queue.delete();
        }
        self.context.transport.close_tunnel(vm_id).await;
    }

    /// Stops the proxy until `start`, keeping the queued messages. False if it did not run.
    pub async fn suspend(&self, vm_id: &str) -> bool {
        let _changing = self.changing.lock().await;
        let ran = self.halt(vm_id).await.is_some();
        self.context.transport.close_tunnel(vm_id).await;
        ran
    }

    /// Ends the machine's proxy, if it runs. The caller holds `changing`.
    async fn halt(&self, vm_id: &str) -> Option<Arc<ProxyMachine>> {
        let running = self.running.lock().unwrap().remove(vm_id);
        let Running {
            machine,
            mut server,
        } = running?;
        machine.stop();
        let ended = tokio::time::timeout(STOP_TIMEOUT, &mut server).await;
        if ended.is_err() {
            server.abort();
        }
        Some(machine)
    }

    /// Stops every proxy without waiting, for when the app quits.
    pub fn stop_all(&self) {
        for (vm_id, running) in self.running.lock().unwrap().drain() {
            running.machine.stop();
            if let Err(e) = running.machine.recordings.save() {
                tracing::warn!("could not save what was recorded of {vm_id}: {e:#}");
            }
        }
    }
}
