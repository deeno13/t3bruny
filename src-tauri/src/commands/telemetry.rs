use crate::app::App;
use crate::cost::BillingSummary;
use crate::telemetry::{ActivityItem, DEFAULT_ACTIVITY_LIMIT, MetricsSnapshot};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
pub fn get_vm_metrics(app: State<'_, Arc<App>>, vm_id: String) -> Option<MetricsSnapshot> {
    app.get_vm_metrics(&vm_id)
}

#[tauri::command]
pub fn watch_vm_metrics(
    app: State<'_, Arc<App>>,
    vm_id: Option<String>,
) -> Option<MetricsSnapshot> {
    app.watch_vm_metrics(vm_id)
}

#[tauri::command]
pub fn get_activity(
    app: State<'_, Arc<App>>,
    vm_id: Option<String>,
    limit: Option<usize>,
) -> Vec<ActivityItem> {
    app.activity(vm_id.as_deref(), limit.unwrap_or(DEFAULT_ACTIVITY_LIMIT))
}

#[tauri::command]
pub fn get_billing_summary(app: State<'_, Arc<App>>) -> BillingSummary {
    app.billing_summary()
}
