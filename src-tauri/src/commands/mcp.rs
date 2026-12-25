use super::{Reply, text};
use crate::mcp::{McpServer, McpStatus, clients::Client};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub async fn get_mcp_status(mcp: State<'_, Arc<McpServer>>) -> Reply<McpStatus> {
    mcp.status().await.map_err(text)
}

#[tauri::command]
pub async fn register_mcp_client(
    mcp: State<'_, Arc<McpServer>>,
    client: Client,
) -> Reply<McpStatus> {
    mcp.register(client).await.map_err(text)
}

#[tauri::command]
pub async fn set_mcp_port(mcp: State<'_, Arc<McpServer>>, port: u16) -> Reply<McpStatus> {
    mcp.set_port(port).await.map_err(text)
}
