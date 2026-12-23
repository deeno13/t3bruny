use super::{Reply, text};
use crate::app::App;
use crate::store::Settings;
use std::sync::Arc;
use tauri::{AppHandle, State};
use tauri_plugin_autostart::ManagerExt;

#[tauri::command]
pub fn get_settings(app: State<'_, Arc<App>>) -> Settings {
    app.settings()
}

#[tauri::command]
pub fn update_settings(handle: AppHandle, app: State<'_, Arc<App>>, settings: Settings) -> Reply {
    if settings.launch_at_login != app.settings().launch_at_login {
        apply_launch_at_login(&handle, settings.launch_at_login).map_err(text)?;
    }
    app.save_settings(settings).map_err(text)
}

pub fn apply_launch_at_login(
    handle: &AppHandle,
    on: bool,
) -> Result<(), tauri_plugin_autostart::Error> {
    let autolaunch = handle.autolaunch();
    if on {
        autolaunch.enable()
    } else {
        autolaunch.disable()
    }
}
