//! Sees confirmed deletions through: asks Bruny to delete, on launch and every minute, until its
//! list no longer has the machine.

use crate::app::App;
use chrono::TimeDelta;
use std::time::Duration;

const EVERY: Duration = Duration::from_secs(60);
const WARN_AFTER: TimeDelta = TimeDelta::minutes(15);

impl App {
    pub async fn run_reaper(&self) {
        loop {
            self.reap_deletes().await;
            tokio::select! {
                () = self.clock.sleep(EVERY) => {}
                () = self.lifecycle.reap.notified() => {}
            }
        }
    }

    /// One pass. Asks nothing of Bruny when nothing is pending.
    pub async fn reap_deletes(&self) {
        let pending: Vec<String> = self
            .store
            .read(|state| state.pending_deletes.keys().cloned().collect());
        if pending.is_empty() {
            return;
        }
        if let Some(client) = self.client().await {
            for vm_id in &pending {
                if let Err(e) = client.delete_vm(vm_id).await {
                    tracing::warn!("could not delete {vm_id}: {e}");
                    self.reject_key(&client, &e).await;
                }
            }
            // So that no older list can bring a machine back.
            let _refreshing = self.refreshing.lock().await;
            match client.list_vms().await {
                Ok(vms) => {
                    let saved = self.store.update(|state| {
                        state.pending_deletes.retain(|id, _| {
                            !pending.contains(id) || vms.iter().any(|vm| &vm.id == id)
                        });
                        Ok(())
                    });
                    if let Err(e) = saved {
                        tracing::warn!("could not save the pending deletions: {e:#}");
                    }
                    self.set_fleet(vms);
                }
                Err(e) => {
                    tracing::warn!("could not check the deletions: {e}");
                    self.reject_key(&client, &e).await;
                }
            }
        }
        self.warn_of_stuck_deletes();
        self.emit("fleet", &self.fleet());
    }

    fn warn_of_stuck_deletes(&self) {
        let now = self.clock.now();
        let saved = self.store.update(|state| {
            for delete in state.pending_deletes.values_mut() {
                if !delete.warned_15m && now - delete.requested_at >= WARN_AFTER {
                    delete.warned_15m = true;
                    tracing::warn!(
                        "{} is still listed 15 minutes after deletion",
                        delete.vm_name
                    );
                }
            }
            Ok(())
        });
        if let Err(e) = saved {
            tracing::warn!("could not save the pending deletions: {e:#}");
        }
    }
}
