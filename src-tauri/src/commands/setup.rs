use super::{Reply, text};
use crate::app::{App, SetupView};
use crate::process;
use std::sync::Arc;
use std::time::Duration;
use tauri::State;

const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);

#[tauri::command]
pub async fn get_setup(app: State<'_, Arc<App>>) -> Reply<SetupView> {
    Ok(app.setup().await)
}

#[tauri::command]
pub async fn recheck_setup(app: State<'_, Arc<App>>) -> Reply<SetupView> {
    Ok(app.recheck_setup().await)
}

/// Bruny's own installer, as its docs give it; on Windows inside the default WSL distribution.
#[tauri::command]
pub async fn install_cli(app: State<'_, Arc<App>>) -> Reply<SetupView> {
    let mut cmd = if cfg!(windows) {
        let mut wsl = process::command("wsl.exe");
        wsl.args(["--exec", "sh"]);
        wsl
    } else {
        process::command("sh")
    };
    // Not `curl | sh`, which succeeds when the download fails.
    cmd.args([
        "-c",
        r#"script=$(curl -fsSL https://bruny.dev/install) && printf '%s\n' "$script" | sh"#,
    ]);
    process::run(cmd, "", INSTALL_TIMEOUT).await.map_err(text)?;
    Ok(app.recheck_setup().await)
}

#[tauri::command]
pub async fn sign_in(app: State<'_, Arc<App>>, api_key: String) -> Reply<SetupView> {
    app.sign_in(api_key.trim()).await.map_err(text)
}
