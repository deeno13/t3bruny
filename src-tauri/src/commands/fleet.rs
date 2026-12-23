use crate::app::App;
use crate::fleet::FleetView;
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub fn get_fleet(app: State<'_, Arc<App>>) -> FleetView {
    app.fleet()
}

#[tauri::command]
pub async fn refresh_fleet(app: State<'_, Arc<App>>) -> super::Reply {
    app.refresh_fleet().await;
    Ok(())
}
