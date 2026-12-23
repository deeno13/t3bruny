use super::{Reply, text};
use crate::app::App;
use crate::idle_nudge::IdleNudge;
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub fn get_idle_nudges(app: State<'_, Arc<App>>) -> Vec<IdleNudge> {
    app.pending_idle_nudges()
}

#[tauri::command]
pub async fn nudge_pause_machine(app: State<'_, Arc<App>>, vm_id: String) -> Reply {
    app.pause_from_nudge(&vm_id).await.map_err(text)
}

#[tauri::command]
pub fn nudge_snooze_machine(app: State<'_, Arc<App>>, vm_id: String) {
    app.snooze_idle_nudge(&vm_id);
}
