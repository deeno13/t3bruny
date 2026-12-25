//! T3 Code Desktop on this computer: the links that open it on a machine, and what it is left with
//! when the machine is deleted. Adapted from t3boat (see NOTICE).

use crate::app::App;
use crate::launchers::{LaunchSpec, LauncherError};
use anyhow::{Context, Result, anyhow, ensure};

const BUNDLE_ID: &str = "com.t3tools.t3code";

impl App {
    /// The machine's most recent chat that is not a subagent's, as captured. Never wakes it.
    pub fn latest_thread(&self, vm_id: &str) -> Option<String> {
        self.proxies.machine(vm_id)?.latest_thread()
    }

    /// Brings T3 Code to the front, on a chat of the machine if one is given. Until they are
    /// paired, it asks to add the machine instead.
    pub async fn open_in_t3_code(&self, vm_id: &str, thread_id: Option<String>) -> Result<()> {
        let machine = self.proxies.start_unless_suspended(vm_id).await?;
        let record = machine.record().context("it was deleted")?;
        let runner = self.launchers.runner();
        if record.proxy.client_tokens.is_empty() {
            // Pairing needs to know who the machine's T3 server is.
            if record.proxy.auth_session.is_none() {
                machine.refresh_identity().await?;
                let known = machine.record().and_then(|r| r.proxy.auth_session);
                ensure!(known.is_some(), "Wake {} first to pair it", record.name);
            }
            let pairing_url = self.proxies.pairing_url(vm_id)?;
            let pairing_url = urlencoding::encode(&pairing_url);
            let url = format!("t3code://pair?pairingUrl={pairing_url}");
            return runner.open_url(&url).await.map_err(explain);
        }
        if let (Some(environment), Some(thread)) = (&record.environment_id, &thread_id) {
            let (environment, thread) = (
                urlencoding::encode(environment),
                urlencoding::encode(thread),
            );
            let url = format!("t3code://threads/{environment}/{thread}");
            return runner.open_url(&url).await.map_err(explain);
        }
        if cfg!(target_os = "macos") {
            // A bare link does not bring a running app to the front here.
            let open = LaunchSpec {
                program: "open".into(),
                args: vec!["-b".into(), BUNDLE_ID.into()],
            };
            return runner.spawn(open).await.map_err(explain);
        }
        runner.open_url("t3code://").await.map_err(explain)
    }

    /// Wakes the machine if need be and captures it anew.
    pub async fn wake_and_refresh(&self, vm_id: &str) -> Result<()> {
        let machine = self.proxies.start_unless_suspended(vm_id).await?;
        let refreshed = machine.refresh().await;
        self.emit("fleet", &self.fleet());
        refreshed
    }

    /// The user has seen to a message the machine refused.
    pub fn dismiss_message(&self, vm_id: &str, id: &str) -> Result<()> {
        let machine = self.proxies.machine(vm_id);
        machine
            .context("its proxy does not run")?
            .dismiss_message(id)?;
        self.emit("fleet", &self.fleet());
        Ok(())
    }

    /// The user has seen to T3 Code's entry of a deleted machine.
    pub fn dismiss_t3_removal(&self, name: &str) -> Result<()> {
        self.store.update(|state| {
            state.t3_removals.remove(name);
            Ok(())
        })?;
        self.emit("fleet", &self.fleet());
        Ok(())
    }
}

/// macOS's `open` says which of its calls failed when no app has the link or the bundle id.
fn explain(error: LauncherError) -> anyhow::Error {
    let text = error.to_string();
    let not_found = [
        "kLSApplicationNotFoundErr",
        "LSCopyApplicationURLsForBundleIdentifier",
    ];
    if not_found.iter().any(|call| text.contains(call)) {
        return anyhow!("T3 Code Desktop is not installed");
    }
    error.into()
}
