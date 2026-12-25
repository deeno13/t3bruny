use super::{Reply, text};
use crate::app::App;
use crate::sync::{PullState, PushResult, SyncError};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn push_folder(
    app: State<'_, Arc<App>>,
    vm_id: String,
    local_path: String,
    remote_path: Option<String>,
    extra_excludes: Vec<String>,
) -> Reply<PushResult> {
    app.push_folder(
        &vm_id,
        Path::new(&local_path),
        remote_path.as_deref(),
        &extra_excludes,
        false,
    )
    .await
    .map_err(text)
}

#[tauri::command]
pub async fn pull_folder(
    app: State<'_, Arc<App>>,
    vm_id: String,
    remote_path: String,
    local_path: String,
) -> Reply {
    ended(
        app.pull_folder(&vm_id, &remote_path, Path::new(&local_path), false)
            .await,
    )
}

#[tauri::command]
pub fn get_pulls(app: State<'_, Arc<App>>) -> BTreeMap<String, PullState> {
    app.pulls()
}

#[tauri::command]
pub async fn confirm_pull(app: State<'_, Arc<App>>, vm_id: String, pull_id: String) -> Reply {
    ended(app.confirm_pull(&vm_id, &pull_id).await)
}

#[tauri::command]
pub fn cancel_pull(app: State<'_, Arc<App>>, vm_id: String) {
    app.cancel_pull(&vm_id);
}

/// The user knows that a cancelled pull was cancelled.
fn ended(result: Result<PullState, SyncError>) -> Reply {
    match result {
        Ok(_) | Err(SyncError::Cancelled) => Ok(()),
        Err(e) => Err(text(e)),
    }
}
