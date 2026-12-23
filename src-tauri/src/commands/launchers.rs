use super::{Reply, text};
use crate::app::App;
use crate::launchers::{DetectedLaunchers, Ide, LauncherCommandError};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub fn detect_launchers(app: State<'_, Arc<App>>) -> DetectedLaunchers {
    app.detect_launchers()
}

#[tauri::command]
pub async fn launch_bruny_desktop(app: State<'_, Arc<App>>, vm_id: String) -> Reply<String> {
    app.launch_bruny_desktop(&vm_id).await.map_err(text)
}

#[tauri::command]
pub async fn launch_terminal(app: State<'_, Arc<App>>, vm_id: String) -> Reply {
    app.launch_terminal(&vm_id).await.map_err(text)
}

#[tauri::command]
pub async fn launch_ide(
    app: State<'_, Arc<App>>,
    vm_id: String,
    ide: Ide,
    grant_ssh_config_consent: bool,
) -> Result<(), LauncherCommandError> {
    app.launch_ide(&vm_id, ide, grant_ssh_config_consent)
        .await
        .map_err(Into::into)
}
