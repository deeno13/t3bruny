use super::{Reply, text};
use crate::app::App;
use crate::idle_policy::IdlePolicyState;
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn get_idle_policy_state(app: State<'_, Arc<App>>) -> Reply<IdlePolicyState> {
    Ok(app.load_idle_policy().await)
}

#[tauri::command]
pub async fn set_native_idle_pause(
    app: State<'_, Arc<App>>,
    vm_id: String,
    minutes: Option<u32>,
) -> Reply {
    app.set_native_idle_pause(&vm_id, minutes)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn start_stay_awake(app: State<'_, Arc<App>>, vm_id: String, minutes: u32) -> Reply {
    app.start_stay_awake(&vm_id, minutes).await.map_err(text)
}

#[tauri::command]
pub async fn cancel_stay_awake(app: State<'_, Arc<App>>, vm_id: String) -> Reply {
    app.cancel_stay_awake(&vm_id).await.map_err(text)
}
