//! A fork wakes up as a copy of its machine, T3 identity included, and T3 Code refuses two
//! environments with one id (ADR-0006).

use super::remote::RemoteT3;
use crate::app::App;
use crate::bruny::Vm;
use anyhow::{Context, Result, ensure};

impl App {
    /// Leaves a running machine's T3 server with an id no other T3-Managed Machine has, and a
    /// token and host keys that are known here. Adoption ends with it, and so does making a fork,
    /// with `is_fork`: its original may be a machine this app does not know. The turns a fork
    /// copied are cut off; without `is_fork` a server at work is left alone, which is an error.
    /// A fork made here counts as one however it gets here, until this has succeeded.
    pub async fn ensure_unique_t3_identity(&self, vm: &Vm, is_fork: bool) -> Result<()> {
        let cli = self.cli().await.context("The bruny CLI is not installed")?;
        let remote = RemoteT3::new(&cli, vm);
        let is_fork = is_fork || self.is_pending_fork(&vm.id);
        // Two forks of one machine could otherwise both pass as the original.
        let _identity = self.provisioning.identity.lock().await;
        let found = remote.probe().await?;
        let working = found.is_working();
        let mut server = found
            .server
            .with_context(|| format!("T3 Code does not run on {}", vm.name))?;
        let (is_double, token) = self.store.read(|state| {
            let is_double = state.machines.values().any(|other| {
                other.vm_id != vm.id
                    && other.environment_id.as_ref() == Some(&server.environment_id)
            });
            let record = state.machines.get(&vm.id);
            (is_double, record.and_then(|r| r.upstream_token.clone()))
        });
        let mut token = token;
        if is_fork || is_double {
            ensure!(
                is_fork || !working,
                "An agent is working on {}. Try again once it finishes.",
                vm.name
            );
            let copied = server.environment_id;
            server = remote.new_identity().await?;
            ensure!(
                server.environment_id != copied,
                "T3 Code on {} kept the identity it was copied with",
                vm.name
            );
            token = None;
        }
        self.transport.identity.pin_host_keys(&cli, vm).await?;
        let token = match token {
            Some(token) => token,
            None => remote.token().await?,
        };
        self.save_t3_server(&vm.id, &vm.name, &server, token)?;
        self.store.update(|state| {
            state.pending_forks.remove(&vm.id);
            Ok(())
        })
    }

    pub(super) fn is_pending_fork(&self, vm_id: &str) -> bool {
        self.store.read(|state| state.pending_forks.contains(vm_id))
    }
}
