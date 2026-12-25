//! The unified fleet: every machine on the account, T3-Managed or Plain VM.

use crate::bruny::{PowerState, Vm};
use crate::proxy::UndeliveredMessage;
use crate::store::State;
use chrono::{DateTime, Utc};
use serde::Serialize;

/// What the UI shows of the fleet.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetView {
    pub machines: Vec<MachineView>,
    /// When Bruny last answered; `None` before the first answer.
    pub refreshed_at: Option<DateTime<Utc>>,
    /// Why the latest refresh failed; the machines are then those of the one before.
    pub error: Option<String>,
    /// Names of deleted machines Bruny still lists after 15 minutes.
    pub cleanup_warnings: Vec<String>,
    /// Names of deleted machines that T3 Code still lists.
    pub t3_removals: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineView {
    pub id: String,
    pub name: String,
    pub region: String,
    pub plan: String,
    pub image: String,
    pub power_state: PowerState,
    /// Bruny's own word for its state, for a power state of `other`.
    pub status: String,
    pub locked: bool,
    pub created_at: DateTime<Utc>,
    /// T3-Managed Machines only: the port their proxy is served on.
    pub local_port: Option<u16>,
    pub t3_server_version: Option<String>,
    /// Whether T3 Code was paired with it.
    pub paired: bool,
    /// What T3 Code shows of it is recorded, and may be behind.
    pub cache_stale: bool,
    /// Its most recent chat, as recorded.
    pub latest_thread: Option<String>,
    /// Chat messages T3 Code shows as sent that it does not have.
    pub undelivered: Vec<UndeliveredMessage>,
}

/// The fleet as Bruny last reported it.
#[derive(Default)]
pub struct Fleet {
    pub vms: Vec<Vm>,
    pub refreshed_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

impl Fleet {
    pub fn view(&self, state: &State) -> FleetView {
        let machine = |vm: &Vm| {
            let record = state.machines.get(&vm.id);
            MachineView {
                id: vm.id.clone(),
                name: vm.name.clone(),
                region: vm.region.clone(),
                plan: vm.plan.clone(),
                image: vm.image.clone(),
                power_state: vm.power_state(),
                status: vm.status.clone(),
                locked: vm.locked,
                created_at: vm.created_at,
                local_port: record.map(|r| r.local_port),
                t3_server_version: record.and_then(|r| r.t3_server_version.clone()),
                paired: record.is_some_and(|r| !r.proxy.client_tokens.is_empty()),
                cache_stale: false,
                latest_thread: None,
                undelivered: Vec::new(),
            }
        };
        FleetView {
            // A machine being deleted has already left the fleet.
            machines: self
                .vms
                .iter()
                .filter(|vm| !state.pending_deletes.contains_key(&vm.id))
                .map(machine)
                .collect(),
            cleanup_warnings: state
                .pending_deletes
                .values()
                .filter(|delete| delete.warned_15m)
                .map(|delete| delete.vm_name.clone())
                .collect(),
            t3_removals: state.t3_removals.iter().cloned().collect(),
            refreshed_at: self.refreshed_at,
            error: self.error.clone(),
        }
    }
}
