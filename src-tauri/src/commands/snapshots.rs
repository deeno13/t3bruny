use super::{Reply, text};
use crate::app::App;
use crate::provision::CreatedMachine;
use crate::snapshots::Snapshot;
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn list_snapshots(app: State<'_, Arc<App>>) -> Reply<Vec<Snapshot>> {
    app.list_snapshots().await.map_err(text)
}

#[tauri::command]
pub async fn create_snapshot(
    app: State<'_, Arc<App>>,
    vm_id: String,
    name: Option<String>,
    description: Option<String>,
) -> Reply<Snapshot> {
    app.create_snapshot(&vm_id, name.as_deref(), description.as_deref())
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn fork_from_machine(
    app: State<'_, Arc<App>>,
    vm_id: String,
    new_name: Option<String>,
    count: u8,
    enable_t3_code: bool,
) -> Reply<Vec<CreatedMachine>> {
    app.fork_from_machine(&vm_id, new_name.as_deref(), count, enable_t3_code)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn fork_from_snapshot(
    app: State<'_, Arc<App>>,
    snapshot_name: String,
    new_name: Option<String>,
    count: u8,
    enable_t3_code: bool,
) -> Reply<Vec<CreatedMachine>> {
    app.fork_from_snapshot(&snapshot_name, new_name.as_deref(), count, enable_t3_code)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn restore_snapshot(
    app: State<'_, Arc<App>>,
    vm_id: String,
    snapshot_name: String,
    confirmed: bool,
) -> Reply {
    app.restore_snapshot(&vm_id, &snapshot_name, confirmed)
        .await
        .map_err(text)
}
