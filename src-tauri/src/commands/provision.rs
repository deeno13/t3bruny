use super::{Reply, text};
use crate::app::App;
use crate::catalog::Catalog;
use crate::provision::{CreatedMachine, NewMachine, ProvisioningView};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn get_catalog(app: State<'_, Arc<App>>) -> Reply<Catalog> {
    app.catalog().await.map_err(text)
}

#[tauri::command]
pub async fn create_machine(
    app: State<'_, Arc<App>>,
    machine: NewMachine,
) -> Reply<CreatedMachine> {
    app.create_machine(machine).await.map_err(text)
}

#[tauri::command]
pub async fn enable_t3_code(
    app: State<'_, Arc<App>>,
    vm_id: String,
    switch_version: bool,
) -> Reply {
    app.enable_t3_code(&vm_id, switch_version)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn get_provisioning(app: State<'_, Arc<App>>) -> Reply<ProvisioningView> {
    Ok(app.provisioning_view().await)
}
