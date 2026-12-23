//! How t3bruny reaches T3 Code's server inside a machine (ADR-0003).

pub mod ssh_identity;
pub mod ssh_tunnel;

pub use ssh_identity::SshIdentity;
pub use ssh_tunnel::PrivateSshTunnel;

use crate::bruny::{BrunyCli, BrunyRestClient};
use async_trait::async_trait;
use std::sync::Arc;

/// The signed-in Bruny a transport goes through.
#[async_trait]
pub trait BrunyAccess: Send + Sync {
    /// `None` until the CLI and an accepted key are there.
    async fn bruny(&self) -> Option<(Arc<BrunyRestClient>, BrunyCli)>;
}
