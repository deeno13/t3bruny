//! The seams between features. Each is as narrow as its consumers need, so a feature can be built
//! and tested against a fake of the others.

use crate::bruny::PowerState;
use crate::store::MachineRecord;
use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::fmt;
use thiserror::Error;

/// How the Sleep-Aware Proxy reaches T3 Code's server inside a running machine (ADR-0003).
#[async_trait]
pub trait Transport: Send + Sync {
    /// The open tunnel to the machine, opened if need be. Never wakes a Paused machine.
    async fn ensure_tunnel(&self, vm_id: &str) -> Result<TunnelEndpoint, TransportError>;

    /// Closes the tunnel at once, so it cannot hold off Native Idle Pause.
    async fn close_tunnel(&self, vm_id: &str);

    /// The open tunnel, if there is one.
    fn tunnel_endpoint(&self, vm_id: &str) -> Option<TunnelEndpoint>;
}

/// The local end of a tunnel. Only the port varies: tunnels are bound to loopback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TunnelEndpoint {
    pub port: u16,
}

/// Its base URL, `http://127.0.0.1:<port>`.
impl fmt::Display for TunnelEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "http://127.0.0.1:{}", self.port)
    }
}

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("the machine is not running")]
    NotRunning,
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

/// Whether the Worker Pool lets a machine be paused (ADR-0005).
#[async_trait]
pub trait LeaseGuard: Send + Sync {
    /// Whether this host may pause the machine; asked first by every pause.
    async fn check_pause_allowed(&self, vm_name: &str) -> LeaseCheck;

    /// Whether anyone, this host included, has a Lease on the machine, or may.
    async fn is_leased(&self, vm_name: &str) -> bool;
}

#[derive(Clone, Debug, PartialEq)]
pub enum LeaseCheck {
    Allowed,
    LeasedElsewhere {
        host: String,
        label: String,
        expires_at: DateTime<Utc>,
    },
    /// The Leases could not be checked, so another computer may hold one on this Worker or Burst
    /// Fork.
    Unknown,
}

/// No Worker Pool: nothing is leased.
pub struct NoPoolLeaseGuard;

#[async_trait]
impl LeaseGuard for NoPoolLeaseGuard {
    async fn check_pause_allowed(&self, _vm_name: &str) -> LeaseCheck {
        LeaseCheck::Allowed
    }

    async fn is_leased(&self, _vm_name: &str) -> bool {
        false
    }
}

/// All the Sleep-Aware Proxy and the pause pipeline know of the rest of the app.
#[async_trait]
pub trait ProxyRuntime: Send + Sync {
    fn record(&self, vm_id: &str) -> Option<MachineRecord>;

    /// As Bruny last reported it; `None` before the first report. Never wakes the machine.
    fn power_state(&self, vm_id: &str) -> Option<PowerState>;

    fn has_active_turn(&self, vm_id: &str) -> bool;

    /// Records the machine's T3 state while it can still be reached.
    async fn capture(&self, vm_id: &str) -> Result<()>;

    /// Wakes the machine on the user's or an agent's demand; returns once it runs.
    async fn request_wake(&self, vm_id: &str) -> Result<()>;

    /// A machine answered a message queued for it, or could not be woken for one.
    fn queue_changed(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn without_a_pool_nothing_is_leased() {
        let guard: &dyn LeaseGuard = &NoPoolLeaseGuard;
        assert_eq!(
            guard.check_pause_allowed("worker-01").await,
            LeaseCheck::Allowed
        );
        assert!(!guard.is_leased("worker-01").await);
    }

    #[test]
    fn tunnel_endpoints_are_loopback_urls() {
        assert_eq!(
            TunnelEndpoint { port: 42700 }.to_string(),
            "http://127.0.0.1:42700"
        );
    }
}
