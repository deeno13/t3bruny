//! What the UI can call, one module per feature. A new feature adds its module here and its
//! commands to `handler`.

mod fleet;
mod settings;
mod setup;

pub use settings::apply_launch_at_login;

use tauri::Wry;
use tauri::ipc::Invoke;

/// Errors reach the UI as text to show, so without API keys.
type Reply<T = ()> = Result<T, String>;

fn text(error: impl Into<anyhow::Error>) -> String {
    crate::process::redact(&format!("{:#}", error.into()))
}

pub fn handler() -> impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        setup::get_setup,
        setup::recheck_setup,
        setup::install_cli,
        setup::sign_in,
        fleet::get_fleet,
        fleet::refresh_fleet,
        settings::get_settings,
        settings::update_settings,
    ]
}
