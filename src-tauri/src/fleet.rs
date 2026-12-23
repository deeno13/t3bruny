//! The unified fleet: every machine on the account, T3-Managed or Plain VM.

use crate::bruny::{PowerState, Vm};
use crate::store::MachineRecord;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::BTreeMap;

/// What the UI shows of the fleet.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetView {
    pub machines: Vec<MachineView>,
    /// When Bruny last answered; `None` before the first answer.
    pub refreshed_at: Option<DateTime<Utc>>,
    /// Why the latest refresh failed; the machines are then those of the one before.
    pub error: Option<String>,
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
}

/// The fleet as Bruny last reported it.
#[derive(Default)]
pub struct Fleet {
    pub vms: Vec<Vm>,
    pub refreshed_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

impl Fleet {
    pub fn view(&self, records: &BTreeMap<String, MachineRecord>) -> FleetView {
        let machine = |vm: &Vm| MachineView {
            id: vm.id.clone(),
            name: vm.name.clone(),
            region: vm.region.clone(),
            plan: vm.plan.clone(),
            image: vm.image.clone(),
            power_state: vm.power_state(),
            status: vm.status.clone(),
            locked: vm.locked,
            created_at: vm.created_at,
            local_port: records.get(&vm.id).map(|r| r.local_port),
        };
        FleetView {
            machines: self.vms.iter().map(machine).collect(),
            refreshed_at: self.refreshed_at,
            error: self.error.clone(),
        }
    }
}
