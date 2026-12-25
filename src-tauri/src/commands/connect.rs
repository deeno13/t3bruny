use super::{Reply, text};
use crate::app::App;
use crate::connect::{AgentProvider, ConnectStatus};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn get_connect_status(app: State<'_, Arc<App>>, vm_id: String) -> Reply<ConnectStatus> {
    app.get_connect_status(&vm_id).await.map_err(text)
}

#[tauri::command]
pub async fn enable_t3_connect(app: State<'_, Arc<App>>, vm_id: String) -> Reply<ConnectStatus> {
    app.enable_t3_connect(&vm_id).await.map_err(text)
}

#[tauri::command]
pub async fn disable_t3_connect(app: State<'_, Arc<App>>, vm_id: String) -> Reply<ConnectStatus> {
    app.disable_t3_connect(&vm_id).await.map_err(text)
}

#[tauri::command]
pub async fn start_agent_sign_in(
    app: State<'_, Arc<App>>,
    vm_id: String,
    provider: AgentProvider,
) -> Reply<ConnectStatus> {
    app.start_agent_sign_in(&vm_id, provider)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn open_approval_page(app: State<'_, Arc<App>>, vm_id: String) -> Reply {
    app.open_approval_page(&vm_id).await.map_err(text)
}

#[tauri::command]
pub fn cancel_sign_in(app: State<'_, Arc<App>>, vm_id: String) -> Reply {
    app.cancel_sign_in(&vm_id);
    Ok(())
}
