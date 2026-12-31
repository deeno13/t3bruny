//! Estimated USD/MYR spend reconstructed from `/v1/events` + running VM state, and Trial quota
//! gauge calculations. All spend figures are estimates (`Est.`); Bruny has no `/v1/billing` API.

use crate::bruny::{BrunyEvent, PowerState, Vm};
use crate::store::{BillingSettings, Currency};
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, TimeZone, Utc};
use serde::Serialize;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

pub const BILLING_URL: &str = "https://app.bruny.dev/billing";

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostEstimate {
    pub today_usd: f64,
    pub month_usd: f64,
    /// Converted to `currency` (`today_usd` for USD, `today_usd * usd_to_myr` for MYR).
    pub today: f64,
    /// Converted to `currency` (`month_usd` for USD, `month_usd * usd_to_myr` for MYR).
    pub month: f64,
    pub currency: Currency,
    pub usd_to_myr: f64,
    pub running_hours_today: f64,
    pub running_hours_month: f64,
    /// Set when the events loaded start after the month did: `month` covers only from here.
    pub since: Option<DateTime<Utc>>,
    pub billing_url: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaUsage {
    pub active_vms: u32,
    pub max_vms: u32,
    pub running_ram_gb: u32,
    pub max_running_ram_gb: u32,
    pub show: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BillingSummary {
    pub estimate: CostEstimate,
    pub quota: QuotaUsage,
}

pub fn billing_summary(
    events: &[Arc<BrunyEvent>],
    vms: &[Vm],
    billing: &BillingSettings,
    now: DateTime<Utc>,
    tz: &impl TimeZone,
) -> BillingSummary {
    BillingSummary {
        estimate: estimate_cost(events, vms, billing, now, tz),
        quota: compute_quota(vms, billing),
    }
}

/// Reconstructs approximate today and month-to-date compute cost (windows of `tz`) from
/// transition events and currently running VM states.
pub fn estimate_cost(
    events: &[Arc<BrunyEvent>],
    vms: &[Vm],
    billing: &BillingSettings,
    now: DateTime<Utc>,
    tz: &impl TimeZone,
) -> CostEstimate {
    let today = now.with_timezone(tz).date_naive();
    let today_start = start_of_day(today, tz);
    let month_start = start_of_day(today.with_day(1).expect("first of month is valid"), tz);

    let mut plan_by_vm: HashMap<String, String> = vms
        .iter()
        .map(|vm| (vm.id.clone(), vm.plan.clone()))
        .collect();

    // Sort transition events chronologically (oldest first). They come newest first, so reversed,
    // those of one instant stay in the order they happened.
    let mut ordered: Vec<&BrunyEvent> = events
        .iter()
        .rev()
        .map(Arc::as_ref)
        .filter(|e| e.target_type == "vm" && e.target_id.is_some())
        .collect();
    ordered.sort_by_key(|e| e.created_at);
    let oldest = ordered.first().map_or(month_start, |e| e.created_at);

    let mut running_since: HashMap<String, DateTime<Utc>> = HashMap::new();
    let mut saw_event: HashMap<String, bool> = HashMap::new();
    let mut intervals: Vec<(String, DateTime<Utc>, DateTime<Utc>)> = Vec::new();
    // Per VM, the request that last opened or ended its run, until Bruny says how it went, and
    // whether the VM had a transition before it.
    let mut unconfirmed: HashMap<&str, (Transition, bool)> = HashMap::new();

    for event in ordered {
        let Some(vm_id) = event.target_id.as_deref() else {
            continue;
        };
        if let Some(plan) = event
            .metadata
            .get("plan")
            .and_then(serde_json::Value::as_str)
            .filter(|p| !p.is_empty())
        {
            plan_by_vm
                .entry(vm_id.to_owned())
                .or_insert_with(|| plan.to_owned());
        }

        // A request that failed changed nothing: take back what it did.
        if let Some(failed) = event
            .action
            .strip_suffix(".failed")
            .and_then(classify_transition)
        {
            match unconfirmed.remove(vm_id) {
                Some((Transition::Start, seen_before)) if failed == Transition::Start => {
                    running_since.remove(vm_id);
                    if !seen_before {
                        saw_event.remove(vm_id);
                    }
                }
                Some((Transition::Stop, seen_before)) if failed == Transition::Stop => {
                    if let Some(at) = intervals.iter().rposition(|(id, ..)| id == vm_id) {
                        let (id, start, _) = intervals.remove(at);
                        // With no transition before it, the start was only assumed for the stop.
                        if seen_before {
                            running_since.insert(id, start);
                        } else {
                            saw_event.remove(vm_id);
                        }
                    }
                }
                _ => {}
            }
            continue;
        }

        let Some(transition) = classify_transition(&event.action) else {
            continue;
        };
        let succeeded = event.action.ends_with(".succeeded");
        if succeeded {
            unconfirmed.remove(vm_id);
        }
        let seen_before = saw_event.insert(vm_id.to_owned(), true).is_some();
        match transition {
            Transition::Start => {
                if let Entry::Vacant(run) = running_since.entry(vm_id.to_owned()) {
                    run.insert(event.created_at);
                    if !succeeded {
                        unconfirmed.insert(vm_id, (transition, seen_before));
                    }
                }
            }
            Transition::Stop => {
                let start = match running_since.remove(vm_id) {
                    Some(start) => start,
                    // Bruny logs a stop as `vm.stop` and `vm.stop.succeeded`, and may delete a
                    // machine that is stopped already.
                    None if seen_before => continue,
                    // Its start is older than the events: all they show is that it ran since the
                    // oldest of them.
                    None => oldest,
                };
                intervals.push((vm_id.to_owned(), start, event.created_at));
                if !succeeded {
                    unconfirmed.insert(vm_id, (transition, seen_before));
                }
            }
        }
    }

    // Close open running intervals at `now` for VMs currently running (or pausing).
    for vm in vms {
        let is_running = matches!(vm.power_state(), PowerState::Running | PowerState::Pausing);
        if let Some(start) = running_since.remove(&vm.id) {
            // One that no longer runs was Paused just now: the stop's event is still to come.
            intervals.push((vm.id.clone(), start, now));
        } else if is_running && !saw_event.contains_key(&vm.id) {
            // Running VM with no transition events in the window: all they show is that it ran
            // since the oldest of them, or since it was made this month.
            let start = vm.created_at.max(month_start).max(oldest);
            intervals.push((vm.id.clone(), start, now));
        }
    }

    let mut today_usd = 0.0;
    let mut month_usd = 0.0;
    let mut running_hours_today = 0.0;
    let mut running_hours_month = 0.0;

    for (vm_id, start, end) in intervals {
        let rate = hourly_rate(plan_by_vm.get(&vm_id).map(String::as_str), billing);
        let h_today = overlap_hours(start, end, today_start, now);
        let h_month = overlap_hours(start, end, month_start, now);
        running_hours_today += h_today;
        running_hours_month += h_month;
        today_usd += h_today * rate;
        month_usd += h_month * rate;
    }

    let fx = if billing.usd_to_myr.is_finite() && billing.usd_to_myr > 0.0 {
        billing.usd_to_myr
    } else {
        1.0
    };
    let factor = match billing.currency {
        Currency::Usd => 1.0,
        Currency::Myr => fx,
    };

    CostEstimate {
        today_usd,
        month_usd,
        today: today_usd * factor,
        month: month_usd * factor,
        currency: billing.currency,
        usd_to_myr: fx,
        running_hours_today,
        running_hours_month,
        since: (oldest > month_start).then_some(oldest),
        billing_url: BILLING_URL.to_owned(),
    }
}

/// Computes active VM count and concurrent running RAM GB against configured quota caps.
pub fn compute_quota(vms: &[Vm], billing: &BillingSettings) -> QuotaUsage {
    let running_ram_gb = vms
        .iter()
        .filter(|vm| {
            matches!(
                vm.power_state(),
                PowerState::Running | PowerState::Waking | PowerState::Pausing
            )
        })
        .map(|vm| plan_ram_gb(&vm.plan))
        .sum();
    QuotaUsage {
        active_vms: vms.len() as u32,
        max_vms: billing.max_vms,
        running_ram_gb,
        max_running_ram_gb: billing.max_running_ram_gb,
        show: billing.show_quota_gauge,
    }
}

/// Parses RAM size in GB from a Bruny plan slug (e.g. `small-4g` -> `4`, `large-16g` -> `16`).
pub fn plan_ram_gb(plan: &str) -> u32 {
    let lower = plan.to_ascii_lowercase();
    if let Some(num) = lower
        .rsplit('-')
        .next()
        .and_then(|part| part.strip_suffix("gb").or_else(|| part.strip_suffix('g')))
        .and_then(|digits| digits.parse::<u32>().ok())
        .filter(|gb| *gb > 0)
    {
        return num;
    }
    match lower.as_str() {
        "tiny" => 2,
        "small" => 4,
        "medium" => 8,
        "large" => 16,
        "xlarge" | "x-large" => 32,
        _ => 4,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transition {
    Start,
    Stop,
}

pub(crate) fn classify_transition(action: &str) -> Option<Transition> {
    match action {
        "vm.create"
        | "vm.create.succeeded"
        | "vm.fork"
        | "vm.fork.succeeded"
        | "vm.start"
        | "vm.start.succeeded"
        | "vm.resume"
        | "vm.resume.succeeded"
        | "vm.wake"
        | "vm.wake.succeeded" => Some(Transition::Start),
        "vm.stop"
        | "vm.stop.succeeded"
        | "vm.pause"
        | "vm.pause.succeeded"
        | "vm.delete"
        | "vm.delete.succeeded"
        | "vm.destroy"
        | "vm.destroy.succeeded" => Some(Transition::Stop),
        _ => None,
    }
}

/// When `date` starts in `tz`, or at its UTC midnight if the zone skips that hour.
fn start_of_day(date: NaiveDate, tz: &impl TimeZone) -> DateTime<Utc> {
    let midnight = date.and_time(NaiveTime::MIN);
    tz.from_local_datetime(&midnight)
        .earliest()
        .map_or_else(|| midnight.and_utc(), |at| at.to_utc())
}

fn hourly_rate(plan: Option<&str>, billing: &BillingSettings) -> f64 {
    let rate = plan
        .and_then(|p| billing.hourly_rates_usd.get(p).copied())
        .unwrap_or(billing.fallback_hourly_rate_usd);
    if rate.is_finite() && rate >= 0.0 {
        rate
    } else {
        0.0
    }
}

fn overlap_hours(
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    win_start: DateTime<Utc>,
    win_end: DateTime<Utc>,
) -> f64 {
    let from = start.max(win_start);
    let to = end.min(win_end);
    if to <= from {
        0.0
    } else {
        (to - from).num_milliseconds() as f64 / 3_600_000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dt(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().to_utc()
    }

    fn make_vm(id: &str, plan: &str, status: &str, created_at: &str) -> Vm {
        Vm {
            id: id.into(),
            name: id.into(),
            region: "kul1".into(),
            plan: plan.into(),
            image: "debian-13-desktop".into(),
            desired_state: status.into(),
            status: status.into(),
            created_at: dt(created_at),
            locked: false,
            idle_pause_minutes: None,
            auto_wake: None,
            effective_idle_pause_minutes: 0,
            effective_auto_wake: true,
            paused_reason: None,
            deep_sleep_until: None,
        }
    }

    fn ev(id: &str, vm_id: &str, action: &str, at: &str) -> Arc<BrunyEvent> {
        Arc::new(BrunyEvent {
            id: id.into(),
            action: action.into(),
            actor_type: "user".into(),
            target_type: "vm".into(),
            target_id: Some(vm_id.into()),
            created_at: dt(at),
            metadata: json!({}),
        })
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-6,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn calculates_multi_interval_cost_and_currency_conversion() {
        let billing = BillingSettings {
            currency: Currency::Myr,
            usd_to_myr: 4.5,
            ..BillingSettings::default()
        };
        let now = dt("2026-12-23T12:00:00Z");
        let vms = vec![
            // Currently running medium-8g ($0.072/hr)
            make_vm("vm-1", "medium-8g", "running", "2026-12-01T00:00:00Z"),
            // Currently paused small-4g ($0.033/hr)
            make_vm("vm-2", "small-4g", "stopped", "2026-12-01T00:00:00Z"),
        ];
        let events = vec![
            // Prior month interval: ignored completely.
            ev("e0", "vm-2", "vm.start.succeeded", "2026-11-30T10:00:00Z"),
            ev("e1", "vm-2", "vm.stop.succeeded", "2026-11-30T14:00:00Z"),
            // Earlier this month (Dec 22): vm-1 ran 2h ($0.144)
            ev("e2", "vm-1", "vm.start.succeeded", "2026-12-22T08:00:00Z"),
            ev("e3", "vm-1", "vm.stop.succeeded", "2026-12-22T10:00:00Z"),
            // Today (Dec 23): vm-1 resumed 08:00 -> paused 09:00 (1h), resumed 11:00 -> now 12:00 (1h) = 2h ($0.144)
            ev("e4", "vm-1", "vm.resume.succeeded", "2026-12-23T08:00:00Z"),
            ev("e5", "vm-1", "vm.pause.succeeded", "2026-12-23T09:00:00Z"),
            ev("e6", "vm-1", "vm.start.succeeded", "2026-12-23T11:00:00Z"),
            // Duplicate start should not double-count.
            ev("e7", "vm-1", "vm.start", "2026-12-23T11:30:00Z"),
            // Today (Dec 23): vm-2 ran 06:00 -> 08:00 (2h, $0.066)
            ev("e8", "vm-2", "vm.start.succeeded", "2026-12-23T06:00:00Z"),
            ev("e9", "vm-2", "vm.stop.succeeded", "2026-12-23T08:00:00Z"),
            // Failed event ignored.
            ev("e10", "vm-2", "vm.start.failed", "2026-12-23T10:00:00Z"),
        ];

        let est = estimate_cost(&events, &vms, &billing, now, &Utc);
        assert_close(est.running_hours_today, 4.0);
        assert_close(est.running_hours_month, 6.0);
        assert_close(est.today_usd, 2.0 * 0.072 + 2.0 * 0.033);
        assert_close(est.month_usd, 4.0 * 0.072 + 2.0 * 0.033);
        assert_close(est.today, est.today_usd * 4.5);
        assert_close(est.month, est.month_usd * 4.5);
        assert_eq!(est.currency, Currency::Myr);
        assert_eq!(est.billing_url, BILLING_URL);
    }

    #[test]
    fn a_run_counts_once_however_many_events_end_it() {
        let billing = BillingSettings::default();
        let now = dt("2026-12-24T12:00:00Z");
        let vms = vec![make_vm(
            "vm-1",
            "medium-8g",
            "stopped",
            "2026-12-01T00:00:00Z",
        )];
        let hours = |events: &[Arc<BrunyEvent>]| {
            let estimate = estimate_cost(events, &vms, &billing, now, &Utc);
            estimate.running_hours_month
        };

        // Woken and Paused, as Bruny logs it.
        assert_close(
            hours(&[
                ev("e1", "vm-1", "vm.start", "2026-12-24T08:00:00Z"),
                ev("e2", "vm-1", "vm.start.succeeded", "2026-12-24T08:00:04Z"),
                ev("e3", "vm-1", "vm.stop", "2026-12-24T09:00:00Z"),
                ev("e4", "vm-1", "vm.stop.succeeded", "2026-12-24T09:00:30Z"),
            ]),
            1.0,
        );
        // A fork, Paused and later deleted.
        assert_close(
            hours(&[
                ev("e1", "vm-2", "vm.fork", "2026-12-24T08:00:00Z"),
                ev("e2", "vm-2", "vm.fork.succeeded", "2026-12-24T08:00:04Z"),
                ev("e3", "vm-2", "vm.stop", "2026-12-24T09:00:00Z"),
                ev("e4", "vm-2", "vm.stop.succeeded", "2026-12-24T09:00:30Z"),
                ev("e5", "vm-2", "vm.delete", "2026-12-24T11:00:00Z"),
                ev("e6", "vm-2", "vm.delete.succeeded", "2026-12-24T11:00:01Z"),
            ]),
            1.0,
        );
        // Started before the oldest event, one still there and one deleted.
        assert_close(
            hours(&[
                ev("e1", "vm-1", "vm.exec", "2026-12-24T08:00:00Z"),
                ev("e2", "vm-1", "vm.stop", "2026-12-24T09:00:00Z"),
                ev("e3", "vm-1", "vm.stop.succeeded", "2026-12-24T09:00:30Z"),
                ev("e4", "vm-2", "vm.delete", "2026-12-24T10:00:00Z"),
                ev("e5", "vm-2", "vm.delete.succeeded", "2026-12-24T10:00:01Z"),
            ]),
            3.0,
        );
    }

    #[test]
    fn running_vm_without_events_counts_from_creation_in_month() {
        let billing = BillingSettings::default();
        let now = dt("2026-12-23T10:00:00Z");
        let vms = vec![make_vm(
            "vm-1",
            "large-16g",
            "running",
            "2026-12-23T08:00:00Z",
        )];
        let est = estimate_cost(&[], &vms, &billing, now, &Utc);
        assert_close(est.running_hours_today, 2.0);
        assert_close(est.today_usd, 2.0 * 0.168);
        assert_close(est.month_usd, 2.0 * 0.168);
    }

    #[test]
    fn a_run_whose_start_is_not_loaded_counts_from_the_oldest_event() {
        let billing = BillingSettings::default();
        let now = dt("2026-12-26T10:00:00Z");
        let vms = vec![make_vm(
            "vm-1",
            "medium-8g",
            "running",
            "2026-12-01T00:00:00Z",
        )];
        let events = vec![ev("e1", "vm-1", "vm.exec", "2026-12-26T08:00:00Z")];
        let est = estimate_cost(&events, &vms, &billing, now, &Utc);
        assert_close(est.running_hours_month, 2.0);
        assert_eq!(est.since, Some(dt("2026-12-26T08:00:00Z")));
        // Events from before the month cover all of it.
        let events = vec![ev("e1", "vm-1", "vm.exec", "2026-11-30T08:00:00Z")];
        let est = estimate_cost(&events, &vms, &billing, now, &Utc);
        assert_eq!(est.since, None);
    }

    #[test]
    fn today_and_the_month_start_at_local_midnight() {
        let billing = BillingSettings::default();
        let malaysia = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
        // 07:30 on Jan 1 in Malaysia.
        let now = dt("2026-12-31T23:30:00Z");
        let vms = vec![make_vm(
            "vm-1",
            "medium-8g",
            "stopped",
            "2026-12-01T00:00:00Z",
        )];
        // 21:00 to 01:00 there, over the turn of the year.
        let events = vec![
            ev("e1", "vm-1", "vm.start.succeeded", "2026-12-31T13:00:00Z"),
            ev("e2", "vm-1", "vm.stop.succeeded", "2026-12-31T17:00:00Z"),
        ];
        let est = estimate_cost(&events, &vms, &billing, now, &malaysia);
        assert_close(est.running_hours_today, 1.0);
        assert_close(est.running_hours_month, 1.0);
    }

    #[test]
    fn a_run_goes_on_until_its_stop_is_heard_of() {
        let billing = BillingSettings::default();
        let now = dt("2026-12-24T12:00:00Z");
        let vms = vec![make_vm(
            "vm-1",
            "medium-8g",
            "stopped",
            "2026-12-01T00:00:00Z",
        )];
        let events = vec![ev(
            "e1",
            "vm-1",
            "vm.start.succeeded",
            "2026-12-24T02:00:00Z",
        )];
        let est = estimate_cost(&events, &vms, &billing, now, &Utc);
        assert_close(est.running_hours_today, 10.0);
    }

    #[test]
    fn a_failed_start_or_stop_changes_nothing() {
        let billing = BillingSettings::default();
        let now = dt("2026-12-24T12:00:00Z");
        let hours = |status: &str, events: &[(&str, &str)]| {
            let vms = [make_vm("vm-1", "medium-8g", status, "2026-12-01T00:00:00Z")];
            let events: Vec<_> = events
                .iter()
                .map(|(action, at)| ev(at, "vm-1", action, &format!("2026-12-24T{at}:00Z")))
                .collect();
            estimate_cost(&events, &vms, &billing, now, &Utc).running_hours_today
        };

        // No room at 08:00, room at 11:00.
        let events = [
            ("vm.start", "08:00"),
            ("vm.start.failed", "08:01"),
            ("vm.start", "11:00"),
            ("vm.start.succeeded", "11:01"),
        ];
        assert_close(hours("running", &events), 1.0);
        // Still Paused after it.
        assert_close(hours("stopped", &events[..2]), 0.0);
        // Running since before the events: a failed start does not hide that.
        let events = [
            ("vm.exec", "06:00"),
            ("vm.start", "08:00"),
            ("vm.start.failed", "08:01"),
        ];
        assert_close(hours("running", &events), 6.0);
        // A start asked of a machine that runs already.
        let events = [
            ("vm.start.succeeded", "08:00"),
            ("vm.start", "09:00"),
            ("vm.start.failed", "09:01"),
        ];
        assert_close(hours("running", &events), 4.0);
        // It did not stop, so it runs on.
        let events = [
            ("vm.start.succeeded", "08:00"),
            ("vm.stop", "09:00"),
            ("vm.stop.failed", "09:01"),
        ];
        assert_close(hours("running", &events), 4.0);
        // A stop asked of a Paused machine leaves the run that ended before.
        let events = [
            ("vm.start.succeeded", "08:00"),
            ("vm.stop", "09:00"),
            ("vm.stop.succeeded", "09:01"),
            ("vm.stop", "10:00"),
            ("vm.stop.failed", "10:01"),
        ];
        assert_close(hours("stopped", &events), 1.0);
        // Only the failed request itself says it ran.
        let events = [
            ("vm.exec", "02:00"),
            ("vm.delete", "07:00"),
            ("vm.delete.failed", "07:01"),
        ];
        assert_close(hours("stopped", &events), 0.0);
        assert_close(hours("running", &events), 10.0);
        // Both at one instant, newest first as the hub has them.
        let events = [("vm.start.failed", "07:00"), ("vm.start", "07:00")];
        assert_close(hours("stopped", &events), 0.0);
    }

    #[test]
    fn computes_quota_and_parses_plan_ram() {
        assert_eq!(plan_ram_gb("tiny-2g"), 2);
        assert_eq!(plan_ram_gb("small-4g"), 4);
        assert_eq!(plan_ram_gb("medium-8g"), 8);
        assert_eq!(plan_ram_gb("large-16g"), 16);
        assert_eq!(plan_ram_gb("xlarge-32g"), 32);
        assert_eq!(plan_ram_gb("small"), 4);

        let mut waking = make_vm("vm-2", "small-4g", "stopped", "2026-12-23T08:00:00Z");
        waking.desired_state = "running".into();
        let vms = vec![
            make_vm("vm-1", "medium-8g", "running", "2026-12-23T08:00:00Z"),
            waking,
            make_vm("vm-3", "large-16g", "stopped", "2026-12-23T08:00:00Z"),
        ];
        let billing = BillingSettings::default();
        let quota = compute_quota(&vms, &billing);
        assert_eq!(
            quota,
            QuotaUsage {
                active_vms: 3,
                max_vms: 3,
                running_ram_gb: 12,
                max_running_ram_gb: 16,
                show: true,
            }
        );
    }
}
