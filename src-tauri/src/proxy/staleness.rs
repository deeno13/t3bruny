//! Whether what was recorded of a machine may be behind it (ADR-0006). Nothing in the machine
//! reports its use while no tunnel is open to it, so this goes by what is known on this side: how
//! the last Capture went, whether T3 Connect lets others in, and Bruny's events.

use super::machine::ProxyMachine;
use crate::bruny::BrunyEvent;
use crate::cost::{Transition, classify_transition};
use crate::store::MachineRecord;
use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use std::sync::Arc;

/// How far Bruny's clock may be from this computer's.
const CLOCK_SKEW: TimeDelta = TimeDelta::minutes(1);
/// How long after a Capture the pause it was made for may come.
const CAPTURE_TO_STOP: TimeDelta = TimeDelta::minutes(2);

/// Whether the recordings may be behind the machine, once no tunnel is open to it.
pub fn is_stale(record: &MachineRecord) -> bool {
    record.cache_stale || record.connect_enabled
}

/// A start or stop of the machine: the request and what Bruny reported of it.
struct Change {
    direction: Transition,
    at: DateTime<Utc>,
    /// Whether someone asked for it, rather than Bruny itself.
    asked: bool,
}

/// Whether the machine was woken, or paused by someone else, since its Capture. `paused_at` is when
/// this app last paused it, and `events` are newest first, as the hub has them.
pub fn changed_since_capture(
    vm_id: &str,
    captured_at: DateTime<Utc>,
    paused_at: Option<DateTime<Utc>>,
    events: &[Arc<BrunyEvent>],
) -> bool {
    let mut changes: Vec<Change> = Vec::new();
    for event in events.iter().rev() {
        if event.target_id.as_deref() != Some(vm_id) {
            continue;
        }
        let Some(direction) = classify_transition(&event.action) else {
            continue;
        };
        let asked = event.actor_type != "system";
        match changes.last_mut() {
            Some(last) if last.direction == direction => last.asked |= asked,
            _ => changes.push(Change {
                direction,
                at: event.created_at,
                asked,
            }),
        }
    }
    let paused_at = paused_at.filter(|paused_at| *paused_at >= captured_at);
    let mut stopped = false;
    changes.iter().any(|change| match change.direction {
        Transition::Stop => {
            let ours = paused_at.is_some_and(|at| (change.at - at).abs() <= CLOCK_SKEW);
            stopped |= ours || change.at > captured_at;
            // Bruny's own idle pause follows the Capture made as the tunnel closed, however late.
            let expected = change.at <= captured_at + CAPTURE_TO_STOP + CLOCK_SKEW;
            change.asked && !ours && !expected
        }
        Transition::Start => stopped || change.at > captured_at + CLOCK_SKEW,
    })
}

impl ProxyMachine {
    /// Whether what is recorded may be behind the machine, for as long as it is not live.
    pub fn may_be_stale(&self) -> bool {
        self.record().is_some_and(|record| is_stale(&record))
    }

    /// Whether T3 Code is shown recordings that may be behind the machine, or, once it was paired,
    /// nothing at all as there are none.
    pub fn shows_stale(&self) -> bool {
        let Some(record) = self.record() else {
            return false;
        };
        let is_shown = self.manifest().is_some() || !record.proxy.client_tokens.is_empty();
        !self.gate.is_live() && is_shown && is_stale(&record)
    }

    /// Marks the recordings stale if Bruny's events show that the machine changed since. Kept, as
    /// the events are not. Answers whether it did.
    pub(super) fn check_events(&self, events: &[Arc<BrunyEvent>]) -> Result<bool> {
        let changed = |record: &MachineRecord| {
            let captured = self.manifest().map(|manifest| manifest.captured_at);
            captured.is_some_and(|captured_at| {
                changed_since_capture(&self.vm_id, captured_at, record.paused_at, events)
            })
        };
        // A live machine is about to be captured again.
        if self.gate.is_live() || !self.record().is_some_and(|r| !r.cache_stale && changed(&r)) {
            return Ok(false);
        }
        self.context.store.update(|state| {
            let record = state.machines.get_mut(&self.vm_id);
            // Asked again, as a Capture may have been made meanwhile.
            let stale = record.filter(|record| changed(record));
            Ok(stale.map(|record| record.cache_stale = true).is_some())
        })
    }
}
