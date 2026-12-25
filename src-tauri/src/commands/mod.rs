//! What the UI can call, one module per feature. A new feature adds its module here and its
//! commands to `handler`.

mod connect;
mod fleet;
mod idle_nudge;
mod idle_policy;
mod launchers;
mod lifecycle;
mod mcp;
mod port_links;
mod projects;
mod provision;
mod settings;
mod setup;
mod snapshots;
mod sync;
mod t3;
mod telemetry;
mod worker_pool;

pub use settings::apply_launch_at_login;

use tauri::Wry;
use tauri::ipc::Invoke;

/// Errors reach the UI as text to show, so without API keys or link tokens.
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
        port_links::list_port_links,
        port_links::create_port_link,
        port_links::delete_port_link,
        port_links::set_port_link_public,
        port_links::rename_port_link,
        settings::get_settings,
        settings::update_settings,
        lifecycle::wake_machine,
        lifecycle::pause_machine,
        lifecycle::pause_all,
        lifecycle::foreign_leases,
        lifecycle::set_delete_lock,
        lifecycle::delete_machine,
        provision::get_catalog,
        provision::create_machine,
        provision::enable_t3_code,
        provision::get_provisioning,
        projects::inspect_local_project,
        projects::add_project,
        sync::push_folder,
        sync::pull_folder,
        sync::get_pulls,
        sync::confirm_pull,
        sync::cancel_pull,
        t3::open_in_t3_code,
        t3::wake_and_refresh,
        t3::dismiss_message,
        t3::dismiss_t3_removal,
        connect::get_connect_status,
        connect::enable_t3_connect,
        connect::disable_t3_connect,
        connect::start_agent_sign_in,
        connect::open_approval_page,
        connect::cancel_sign_in,
        launchers::detect_launchers,
        launchers::launch_bruny_desktop,
        launchers::launch_terminal,
        launchers::launch_ide,
        telemetry::get_vm_metrics,
        telemetry::watch_vm_metrics,
        telemetry::get_activity,
        telemetry::get_billing_summary,
        idle_policy::get_idle_policy_state,
        idle_policy::set_native_idle_pause,
        idle_policy::start_stay_awake,
        idle_policy::cancel_stay_awake,
        idle_nudge::get_idle_nudges,
        idle_nudge::nudge_pause_machine,
        idle_nudge::nudge_snooze_machine,
        mcp::get_mcp_status,
        mcp::register_mcp_client,
        mcp::set_mcp_port,
        worker_pool::pool_status,
        worker_pool::pool_acquire,
        worker_pool::pool_burst_fork,
        worker_pool::pool_release,
        worker_pool::pool_force_unlock,
        snapshots::list_snapshots,
        snapshots::create_snapshot,
        snapshots::fork_from_machine,
        snapshots::fork_from_snapshot,
        snapshots::restore_snapshot,
    ]
}
