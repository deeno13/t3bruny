use super::{Reply, text};
use crate::app::App;
use crate::worker_pool::{PoolOutcome, PoolStatus};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn pool_status(app: State<'_, Arc<App>>) -> Reply<PoolStatus> {
    app.pool_status().await.map_err(text)
}

#[tauri::command]
pub async fn pool_acquire(
    app: State<'_, Arc<App>>,
    worker: Option<String>,
    label: Option<String>,
    confirm_local_fallback: bool,
    burst: Option<bool>,
) -> Reply<PoolOutcome> {
    app.pool_acquire(
        worker.as_deref(),
        label.as_deref(),
        confirm_local_fallback,
        burst.unwrap_or(false),
    )
    .await
    .map_err(text)
}

#[tauri::command]
pub async fn pool_burst_fork(
    app: State<'_, Arc<App>>,
    label: Option<String>,
    confirm_local_fallback: bool,
) -> Reply<PoolOutcome> {
    app.pool_burst_fork(label.as_deref(), confirm_local_fallback)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn pool_release(
    app: State<'_, Arc<App>>,
    worker: String,
    force: bool,
    confirm_local_fallback: bool,
    confirm_burst_delete: Option<bool>,
) -> Reply<PoolOutcome> {
    app.pool_release(
        &worker,
        force,
        confirm_local_fallback,
        confirm_burst_delete.unwrap_or(false),
    )
    .await
    .map_err(text)
}

#[tauri::command]
pub async fn pool_force_unlock(
    app: State<'_, Arc<App>>,
    worker: String,
    confirmed: bool,
) -> Reply<PoolOutcome> {
    app.pool_force_unlock(&worker, confirmed)
        .await
        .map_err(text)
}
