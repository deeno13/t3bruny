//! Live 15-minute VM telemetry (strictly open-only `~60s` polling) and redacted Activity Feed
//! derived from the shared `events::EventsHub`.

use crate::bruny::{BrunyEvent, VmMetrics};
use crate::clock::SharedClock;
use crate::process;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

/// Full metrics polling interval while the popover is open and a Machine is selected.
pub const METRICS_INTERVAL: Duration = Duration::from_secs(60);

/// Default maximum Activity Feed items returned when no limit is given.
pub const DEFAULT_ACTIVITY_LIMIT: usize = 30;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricsSnapshot {
    pub vm_id: String,
    pub metrics: VmMetrics,
    pub fetched_at: DateTime<Utc>,
    pub error: Option<String>,
}

/// Redacted, UI-ready entry from the shared `/v1/events` stream.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityItem {
    pub id: String,
    pub action: String,
    pub summary: String,
    pub actor_type: String,
    pub target_type: String,
    pub target_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// In-memory cache of the most recent metrics snapshot per VM plus the currently watched VM.
pub struct Telemetry {
    snapshots: Mutex<HashMap<String, MetricsSnapshot>>,
    selected_vm: watch::Sender<Option<String>>,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            snapshots: Mutex::default(),
            selected_vm: watch::Sender::new(None),
        }
    }
}

impl Telemetry {
    pub fn snapshot(&self, vm_id: &str) -> Option<MetricsSnapshot> {
        self.snapshots.lock().unwrap().get(vm_id).cloned()
    }

    pub fn record(&self, snapshot: MetricsSnapshot) {
        self.snapshots
            .lock()
            .unwrap()
            .insert(snapshot.vm_id.clone(), snapshot);
    }

    pub fn set_selected_vm(&self, vm_id: Option<String>) {
        self.selected_vm
            .send_if_modified(|current| std::mem::replace(current, vm_id.clone()) != vm_id);
    }

    pub fn subscribe_selected(&self) -> watch::Receiver<Option<String>> {
        self.selected_vm.subscribe()
    }

    /// Forgets cached snapshots when switching accounts.
    pub fn clear(&self) {
        self.snapshots.lock().unwrap().clear();
    }
}

/// Polls metrics for the selected VM at `METRICS_INTERVAL` **strictly while `open` is `true`**.
/// The moment `open` becomes `false` or no VM is selected, polling stops immediately with zero
/// background requests.
pub async fn run_poller<F, Fut>(
    clock: SharedClock,
    mut open: watch::Receiver<bool>,
    mut selected_vm: watch::Receiver<Option<String>>,
    last_fetched: impl Fn(&str) -> Option<DateTime<Utc>>,
    mut poll: F,
) where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Option<Duration>>,
{
    let mut backoff_until: Option<DateTime<Utc>> = None;
    loop {
        let active_vm = if *open.borrow_and_update() {
            selected_vm.borrow_and_update().clone()
        } else {
            None
        };
        let Some(vm_id) = active_vm else {
            tokio::select! {
                changed = open.changed() => if changed.is_err() { return },
                changed = selected_vm.changed() => if changed.is_err() { return },
            }
            continue;
        };

        let now = clock.now();
        let backoff_left = backoff_until
            .and_then(|until| (until - now).to_std().ok())
            .filter(|d| !d.is_zero());
        let freshness_left = last_fetched(&vm_id)
            .and_then(|at| METRICS_INTERVAL.checked_sub((now - at).to_std().unwrap_or_default()))
            .filter(|d| !d.is_zero());
        let wait = backoff_left.max(freshness_left);

        if let Some(delay) = wait {
            tokio::select! {
                () = clock.sleep(delay) => continue,
                changed = open.changed() => if changed.is_err() { return },
                changed = selected_vm.changed() => if changed.is_err() { return },
            }
            continue;
        }

        let pause = poll(vm_id).await.unwrap_or_default();
        backoff_until = if pause.is_zero() {
            None
        } else {
            Some(clock.now() + pause)
        };
    }
}

/// Converts shared `EventsHub` entries (newest first) into redacted `ActivityItem`s.
/// `vm.exec` metadata holds whole command lines, so only safe summary fields are included.
pub fn activity_from_events(
    events: &[Arc<BrunyEvent>],
    vm_id: Option<&str>,
    limit: usize,
) -> Vec<ActivityItem> {
    events
        .iter()
        .filter(|event| match vm_id {
            Some(id) => event.target_id.as_deref() == Some(id),
            None => true,
        })
        .take(limit)
        .map(|event| {
            let name = event
                .metadata
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(process::redact);
            let action = process::redact(&event.action);
            let summary = match name {
                Some(name) if !name.is_empty() => format!("{action} · {name}"),
                _ => action.clone(),
            };
            ActivityItem {
                id: event.id.clone(),
                action,
                summary,
                actor_type: process::redact(&event.actor_type),
                target_type: process::redact(&event.target_type),
                target_id: event.target_id.as_deref().map(process::redact),
                created_at: event.created_at,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, FakeClock};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn polls_only_while_open_and_vm_selected() {
        let clock = FakeClock::new(DateTime::UNIX_EPOCH);
        let open = watch::Sender::new(false);
        let selected = watch::Sender::new(None::<String>);
        let calls = Arc::new(AtomicUsize::new(0));
        let last = Arc::new(Mutex::new(HashMap::<String, DateTime<Utc>>::new()));

        let c = calls.clone();
        let l = last.clone();
        let clk = clock.clone();
        let last_fn = {
            let l = last.clone();
            move |id: &str| l.lock().unwrap().get(id).copied()
        };
        tokio::spawn(run_poller(
            clock.clone(),
            open.subscribe(),
            selected.subscribe(),
            last_fn,
            move |vm_id| {
                c.fetch_add(1, Ordering::SeqCst);
                l.lock().unwrap().insert(vm_id, clk.now());
                std::future::ready(None)
            },
        ));

        let settle = || async {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        };

        // Hidden with no VM: zero calls.
        settle().await;
        clock.advance(Duration::from_secs(300));
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Hidden with VM selected: still zero calls.
        selected.send_replace(Some("vm-1".into()));
        settle().await;
        clock.advance(Duration::from_secs(300));
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Popover opens with VM selected: polls immediately, then every 60s.
        open.send_replace(true);
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        clock.advance(Duration::from_secs(59));
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        clock.advance(Duration::from_secs(1));
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Popover hides: stops immediately with zero further requests.
        open.send_replace(false);
        settle().await;
        clock.advance(Duration::from_secs(600));
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Re-opening after 600s polls immediately because cache is stale.
        open.send_replace(true);
        settle().await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn activity_filters_by_vm_and_redacts_secrets() {
        let mk = |id: &str, target: &str, action: &str, meta: serde_json::Value| {
            Arc::new(BrunyEvent {
                id: id.into(),
                action: action.into(),
                actor_type: "user".into(),
                target_type: "vm".into(),
                target_id: Some(target.into()),
                created_at: DateTime::UNIX_EPOCH,
                metadata: meta,
            })
        };
        let events = vec![
            mk(
                "1",
                "vm-1",
                "vm.exec",
                json!({ "name": "worker-01", "command": "export BRUNY_API_KEY=abx_secret123" }),
            ),
            mk(
                "2",
                "vm-2",
                "vm.stop.succeeded",
                json!({ "name": "abx_leakedname" }),
            ),
        ];

        let vm1 = activity_from_events(&events, Some("vm-1"), 10);
        assert_eq!(vm1.len(), 1);
        assert_eq!(vm1[0].summary, "vm.exec · worker-01");
        assert!(!vm1[0].summary.contains("abx_"));

        let all = activity_from_events(&events, None, 10);
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].summary, "vm.stop.succeeded · abx_[redacted]");
    }
}
