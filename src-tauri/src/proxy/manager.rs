//! Runs the proxy of every T3-Managed Machine, each on its permanent port.

use super::machine::{ProxyContext, ProxyMachine};
use super::serve;
use crate::bruny::BrunyEvent;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

/// How long requests under way get to finish when a proxy stops.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

pub struct ProxyManager {
    context: ProxyContext,
    /// By VM id.
    running: Mutex<HashMap<String, Running>>,
    /// VM ids of the machines being restored, from `suspend` to `start`.
    suspended: Mutex<HashSet<String>>,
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
            suspended: Mutex::default(),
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

    /// `start` for when the user opens the machine, which has to wait for a restore.
    pub async fn start_unless_suspended(&self, vm_id: &str) -> Result<Arc<ProxyMachine>> {
        ensure!(
            !self.suspended.lock().unwrap().contains(vm_id),
            "It is being restored. Try again once that is done."
        );
        self.start(vm_id).await
    }

    /// Starts the machine's proxy unless it runs already. Asks nothing of the machine.
    pub async fn start(&self, vm_id: &str) -> Result<Arc<ProxyMachine>> {
        let _changing = self.changing.lock().await;
        self.suspended.lock().unwrap().remove(vm_id);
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

    /// When the oldest Capture kept was made: what happened since then matters.
    pub fn oldest_capture(&self) -> Option<DateTime<Utc>> {
        let running = self.running.lock().unwrap();
        let manifests = running.values().filter_map(|r| r.machine.manifest());
        manifests.map(|manifest| manifest.captured_at).min()
    }

    /// Looks through Bruny's events, newest first, for use of the machines that their Captures
    /// miss. Answers whether there was any that was not known of.
    pub fn check_events(&self, events: &[Arc<BrunyEvent>]) -> bool {
        let running = self.running.lock().unwrap();
        let mut found = false;
        for (vm_id, running) in running.iter() {
            match running.machine.check_events(events) {
                Ok(stale) => found |= stale,
                Err(e) => tracing::error!("could not save the state of {vm_id}: {e:#}"),
            }
        }
        found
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
        if ran {
            self.suspended.lock().unwrap().insert(vm_id.to_owned());
        }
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
            if running.machine.gate.is_live() {
                // It goes on without anyone to capture it.
                running.machine.set_stale(true);
            }
            running.machine.stop();
            if let Err(e) = running.machine.recordings.save() {
                tracing::warn!("could not save what was recorded of {vm_id}: {e:#}");
            }
        }
    }
}
