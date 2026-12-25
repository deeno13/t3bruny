use super::{Reply, text};
use crate::app::App;
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn open_in_t3_code(
    app: State<'_, Arc<App>>,
    vm_id: String,
    thread_id: Option<String>,
) -> Reply {
    app.open_in_t3_code(&vm_id, thread_id).await.map_err(text)
}

#[tauri::command]
pub async fn wake_and_refresh(app: State<'_, Arc<App>>, vm_id: String) -> Reply {
    app.wake_and_refresh(&vm_id).await.map_err(text)
}

#[tauri::command]
pub fn dismiss_message(app: State<'_, Arc<App>>, vm_id: String, id: String) -> Reply {
    app.dismiss_message(&vm_id, &id).map_err(text)
}

#[tauri::command]
pub fn dismiss_t3_removal(app: State<'_, Arc<App>>, name: String) -> Reply {
    app.dismiss_t3_removal(&name).map_err(text)
}
