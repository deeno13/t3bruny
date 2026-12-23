use super::{Reply, text};
use crate::app::App;
use crate::sync::{PullResult, PushResult};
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
) -> Reply<PullResult> {
    app.pull_folder(&vm_id, &remote_path, Path::new(&local_path), false)
        .await
        .map_err(text)
}
