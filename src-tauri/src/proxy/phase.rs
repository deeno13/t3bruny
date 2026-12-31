//! Which phase a machine's proxy is in, and since when nothing needs its tunnel (ADR-0006).

use crate::bruny::PowerState;
use crate::clock::SharedClock;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::sync::{Mutex, MutexGuard};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ProxyPhase {
    /// Requests go to the machine, through its tunnel.
    LiveConnected,
    /// The machine may run, but no tunnel is open to it: what was recorded answers.
    CachedWhileRunning,
    /// The machine does not run: what was recorded answers.
    CachedWhilePaused,
}

pub(super) struct PhaseGate {
    clock: SharedClock,
    state: Mutex<State>,
    phase: watch::Sender<ProxyPhase>,
}

struct State {
    /// The tunnel was closed on purpose: only a request that needs the machine opens it again.
    resting: bool,
    /// The power state Bruny last reported.
    reported: Option<PowerState>,
    /// When a person or an agent last used the machine through this proxy.
    used_at: DateTime<Utc>,
    /// Actions under way on the machine.
    actions: usize,
    /// When a queued message last asked for a wake that Bruny has not answered yet.
    wake_asked_at: Option<DateTime<Utc>>,
}

impl PhaseGate {
    pub fn new(clock: SharedClock, reported: Option<PowerState>) -> Self {
        let phase = match reported {
            Some(power) if power != PowerState::Running => ProxyPhase::CachedWhilePaused,
            _ => ProxyPhase::CachedWhileRunning,
        };
        Self {
            state: Mutex::new(State {
                resting: false,
                reported,
                used_at: clock.now(),
                actions: 0,
                wake_asked_at: None,
            }),
            phase: watch::Sender::new(phase),
            clock,
        }
    }

    pub fn phase(&self) -> ProxyPhase {
        *self.phase.borrow()
    }

    pub fn is_live(&self) -> bool {
        self.phase() == ProxyPhase::LiveConnected
    }

    pub fn subscribe(&self) -> watch::Receiver<ProxyPhase> {
        self.phase.subscribe()
    }

    pub fn is_resting(&self) -> bool {
        self.state().resting
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The caller holds the state, so that phase and state change together.
    fn enter(&self, phase: ProxyPhase) {
        self.phase
            .send_if_modified(|current| std::mem::replace(current, phase) != phase);
    }

    /// Takes in a change of the power state Bruny reports. Answers whether that leaves a tunnel to
    /// close: the machine stopped under it.
    pub fn report(&self, power: Option<PowerState>) -> bool {
        let mut state = self.state();
        // The report trails the machine by a poll, so only a new one says anything; and one of a
        // wake is only the one that made it live.
        let woke = power == Some(PowerState::Waking) && self.is_live();
        if power.is_none() || power == state.reported || woke {
            return false;
        }
        state.reported = power;
        let was = self.phase();
        if power != Some(PowerState::Running) {
            self.enter(ProxyPhase::CachedWhilePaused);
            return was == ProxyPhase::LiveConnected;
        }
        if was == ProxyPhase::CachedWhilePaused {
            // Someone woke it: what was recorded may no longer be all there is.
            state.resting = false;
            state.wake_asked_at = None;
            self.enter(ProxyPhase::CachedWhileRunning);
        }
        false
    }

    pub fn go_live(&self, reported: Option<PowerState>) {
        let mut state = self.state();
        state.resting = false;
        state.reported = reported;
        state.used_at = self.clock.now();
        state.wake_asked_at = None;
        self.enter(ProxyPhase::LiveConnected);
    }

    pub fn ask_wake(&self) {
        self.state().wake_asked_at = Some(self.clock.now());
    }

    pub fn wake_answered(&self) {
        self.state().wake_asked_at = None;
    }

    pub fn wake_asked_at(&self) -> Option<DateTime<Utc>> {
        self.state().wake_asked_at
    }

    /// The machine was found not to run, whatever Bruny last reported.
    pub fn found_asleep(&self) {
        let _state = self.state();
        self.enter(ProxyPhase::CachedWhilePaused);
    }

    /// The machine was not reached.
    pub fn lost(&self) {
        let _state = self.state();
        if self.is_live() {
            self.enter(ProxyPhase::CachedWhileRunning);
        }
    }

    /// Leaves the machine alone until a request needs it.
    pub fn rest(&self) {
        let mut state = self.state();
        state.resting = true;
        if self.is_live() {
            self.enter(ProxyPhase::CachedWhileRunning);
        }
    }

    /// Lets the machine be reached again unasked. False: it is live already.
    pub fn stop_resting(&self) -> bool {
        let mut state = self.state();
        state.resting = false;
        !self.is_live()
    }

    /// Rests unless the machine was used since `idle_since`.
    pub fn rest_if_idle(&self, idle_since: DateTime<Utc>) -> bool {
        let mut state = self.state();
        if !self.is_live() || state.actions > 0 || state.used_at != idle_since {
            return false;
        }
        state.resting = true;
        self.enter(ProxyPhase::CachedWhileRunning);
        true
    }

    /// Since when nothing used the live machine.
    pub fn idle_since(&self) -> Option<DateTime<Utc>> {
        let state = self.state();
        (self.is_live() && state.actions == 0).then_some(state.used_at)
    }

    pub fn used(&self) {
        self.state().used_at = self.clock.now();
    }

    /// Counts an action on the live machine until `end_action`. False: it is not live.
    pub fn begin_action(&self) -> bool {
        let mut state = self.state();
        if !self.is_live() {
            return false;
        }
        state.actions += 1;
        state.used_at = self.clock.now();
        true
    }

    /// Counts an action of the app itself until `end_action`, whether or not the machine is live.
    pub fn hold(&self) {
        let mut state = self.state();
        state.actions += 1;
        state.used_at = self.clock.now();
    }

    /// Whether neither T3 Code nor the app itself uses the machine.
    pub fn is_unused(&self) -> bool {
        let state = self.state();
        !self.is_live() && state.actions == 0
    }

    pub fn end_action(&self) {
        let mut state = self.state();
        state.actions -= 1;
        state.used_at = self.clock.now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use std::time::Duration;

    #[test]
    fn it_rests_only_while_nothing_uses_the_machine() {
        let clock = FakeClock::new(DateTime::UNIX_EPOCH);
        let gate = PhaseGate::new(clock.clone(), Some(PowerState::Running));
        assert!(!gate.begin_action(), "not live yet");
        gate.go_live(Some(PowerState::Running));
        let idle = gate.idle_since().unwrap();
        assert!(gate.begin_action());
        assert_eq!(gate.idle_since(), None);
        assert!(!gate.rest_if_idle(idle));
        clock.advance(Duration::from_secs(5));
        gate.end_action();
        assert!(!gate.rest_if_idle(idle), "used since");
        assert!(gate.rest_if_idle(gate.idle_since().unwrap()));
        assert!(gate.is_resting() && gate.phase() == ProxyPhase::CachedWhileRunning);

        // The app's own work counts from before the machine is live.
        assert!(gate.is_unused());
        gate.hold();
        assert!(!gate.is_unused());
        gate.go_live(Some(PowerState::Running));
        assert_eq!(gate.idle_since(), None);
        gate.end_action();
        assert!(gate.idle_since().is_some() && !gate.is_unused());
    }

    #[test]
    fn only_a_new_report_moves_the_phase() {
        let clock = FakeClock::new(DateTime::UNIX_EPOCH);
        let gate = PhaseGate::new(clock, Some(PowerState::Paused));
        assert_eq!(gate.phase(), ProxyPhase::CachedWhilePaused);
        // Woken by this proxy, which Bruny's last report does not show yet.
        gate.go_live(Some(PowerState::Paused));
        assert!(!gate.report(Some(PowerState::Paused)));
        assert!(gate.is_live());
        assert!(!gate.report(Some(PowerState::Running)));
        assert!(gate.is_live());
        assert!(gate.report(Some(PowerState::Pausing)), "a tunnel to close");
        gate.rest();
        assert_eq!(gate.phase(), ProxyPhase::CachedWhilePaused);
        gate.report(Some(PowerState::Running));
        assert_eq!(gate.phase(), ProxyPhase::CachedWhileRunning);
        assert!(!gate.is_resting(), "woken elsewhere");
    }
}
