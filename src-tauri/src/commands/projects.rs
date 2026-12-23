use super::{Reply, text};
use crate::app::App;
use crate::projects::{self, AddProjectResult, LocalProject};
use std::path::Path;
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn inspect_local_project(local_path: String) -> Reply<LocalProject> {
    projects::inspect_local_repo(Path::new(local_path.trim()))
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn add_project(
    app: State<'_, Arc<App>>,
    vm_id: String,
    local_path: String,
    include_env_files: bool,
) -> Reply<AddProjectResult> {
    app.add_project(&vm_id, Path::new(local_path.trim()), include_env_files)
        .await
        .map_err(text)
}
