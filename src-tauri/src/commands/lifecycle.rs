use super::{Reply, text};
use crate::app::App;
use crate::lifecycle::{ForeignLease, PauseAllSummary, PauseOptions, PauseOutcome};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn wake_machine(app: State<'_, Arc<App>>, vm_id: String) -> Reply {
    app.wake_machine(&vm_id).await.map_err(text)
}

#[tauri::command]
pub async fn pause_machine(
    app: State<'_, Arc<App>>,
    vm_id: String,
    include_foreign_leased: bool,
) -> Reply<PauseOutcome> {
    let options = PauseOptions {
        include_foreign_leased,
        ..PauseOptions::default()
    };
    app.pause_machine_pipeline(&vm_id, options)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn pause_all(
    app: State<'_, Arc<App>>,
    include_foreign_leased: bool,
) -> Reply<PauseAllSummary> {
    app.pause_all(include_foreign_leased).await.map_err(text)
}

#[tauri::command]
pub async fn foreign_leases(app: State<'_, Arc<App>>) -> Reply<Vec<ForeignLease>> {
    Ok(app.foreign_leases().await)
}

#[tauri::command]
pub async fn set_delete_lock(
    app: State<'_, Arc<App>>,
    vm_id: String,
    locked: bool,
    confirmed: bool,
) -> Reply {
    app.set_delete_lock(&vm_id, locked, confirmed)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn delete_machine(app: State<'_, Arc<App>>, vm_id: String, confirmed: bool) -> Reply {
    app.delete_machine(&vm_id, confirmed).await.map_err(text)
}
