use super::{Reply, text};
use crate::app::App;
use crate::bruny::BrunyCli;
use crate::port_links::{self, PortLink};
use anyhow::Context;
use std::sync::Arc;
use tauri::State;

async fn require_cli(app: &App) -> Reply<BrunyCli> {
    app.cli()
        .await
        .context("The bruny CLI is not installed")
        .map_err(text)
}

#[tauri::command]
pub async fn list_port_links(app: State<'_, Arc<App>>, vm_name: String) -> Reply<Vec<PortLink>> {
    let cli = require_cli(&app).await?;
    port_links::list_port_links(&cli, &vm_name)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn create_port_link(
    app: State<'_, Arc<App>>,
    vm_name: String,
    port: u16,
) -> Reply<PortLink> {
    let cli = require_cli(&app).await?;
    port_links::create_port_link(&cli, &vm_name, port)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn delete_port_link(
    app: State<'_, Arc<App>>,
    vm_name: String,
    port_or_id: String,
) -> Reply {
    let cli = require_cli(&app).await?;
    port_links::delete_port_link(&cli, &vm_name, &port_or_id)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn set_port_link_public(
    app: State<'_, Arc<App>>,
    vm_name: String,
    port_or_id: String,
    public: bool,
    confirmed: bool,
) -> Reply<PortLink> {
    let cli = require_cli(&app).await?;
    port_links::set_port_link_public(&cli, &vm_name, &port_or_id, public, confirmed)
        .await
        .map_err(text)
}

#[tauri::command]
pub async fn rename_port_link(
    app: State<'_, Arc<App>>,
    vm_name: String,
    port_or_id: String,
    subdomain: String,
) -> Reply<PortLink> {
    let cli = require_cli(&app).await?;
    port_links::rename_port_link(&cli, &vm_name, &port_or_id, &subdomain)
        .await
        .map_err(text)
}
