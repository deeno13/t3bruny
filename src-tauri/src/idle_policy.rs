//! Plan-aware idle policy (ADR-0002): which plan the account is on, Native Idle Pause on Work and
//! Company plans, and Stay Awake. Only a Work or Company plan has `idle_pause_minutes` changed.

use crate::app::App;
use crate::bruny::{BrunyApiError, BrunyRestClient};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, TimeDelta, Utc};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often the expiry loop looks for a Stay Awake that is over.
const EVERY: Duration = Duration::from_secs(30);
/// The account's plan is asked for again after this long.
const PLAN_CACHE: TimeDelta = TimeDelta::days(1);
/// How long quitting or sleep waits for settings to be restored; what is left is done after it.
const RESTORE_BUDGET: Duration = Duration::from_secs(10);
/// How long a refused restore is tried. Long, because the key of another account may be in use.
const GIVE_UP_AFTER: TimeDelta = TimeDelta::days(7);
pub const STAY_AWAKE_MINUTES: [u32; 3] = [30, 60, 120];

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PlanTierOverride {
    #[default]
    Auto,
    Trial,
    WorkAndCompany,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PlanTier {
    Trial,
    WorkAndCompany,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum StayAwakeMode {
    /// Only holds back Idle Nudges.
    TrialSuppress,
    /// The machine's Native Idle Pause is `never` until its own earlier value is put back.
    WorkOverride {
        /// `None` is the account's default and 0 is never.
        previous_idle_pause_minutes: Option<u32>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StayAwakeEntry {
    pub vm_id: String,
    pub until: DateTime<Utc>,
    pub mode: StayAwakeMode,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdlePolicyState {
    pub plan_override: PlanTierOverride,
    /// What Bruny says of the account; `None` is unknown.
    pub detected_plan: Option<PlanTier>,
    /// What t3bruny acts on: unknown is Trial.
    pub effective_plan: PlanTier,
    /// Each machine's own `idle_pause_minutes`, by VM id.
    pub idle_pause_minutes: BTreeMap<String, Option<u32>>,
    pub stay_awake: BTreeMap<String, StayAwakeEntry>,
    /// Idle Nudges reach the popover only.
    pub notifications_refused: bool,
}

struct DetectedPlan {
    /// Whose answer it is.
    client: Arc<BrunyRestClient>,
    tier: Option<PlanTier>,
    at: DateTime<Utc>,
}

#[derive(Default)]
pub struct IdlePolicy {
    plan: Mutex<Option<DetectedPlan>>,
    /// Held over every change to a Stay Awake or to `idle_pause_minutes`, so none overtakes
    /// another.
    changing: tokio::sync::Mutex<()>,
}

impl IdlePolicy {
    /// Forgets the plan, which belongs to one account.
    pub(crate) fn clear(&self) {
        *self.plan.lock().unwrap() = None;
    }
}

/// The plan `GET /v1/me` names, if it names one t3bruny knows.
fn parse_plan(me: &Value) -> Option<PlanTier> {
    let plan = ["/plan", "/account/plan", "/organization/plan"]
        .iter()
        .find_map(|at| me.pointer(at)?.as_str())?;
    match plan.to_ascii_lowercase().as_str() {
        "trial" => Some(PlanTier::Trial),
        "work" | "company" => Some(PlanTier::WorkAndCompany),
        _ => None,
    }
}

impl App {
    /// Asks for the account's plan if need be, then answers the state.
    pub async fn load_idle_policy(&self) -> IdlePolicyState {
        if let Some(client) = self.client().await {
            self.detect_plan(&client).await;
        }
        self.idle_policy_state()
    }

    /// From what is already known; asks Bruny nothing.
    pub fn idle_policy_state(&self) -> IdlePolicyState {
        let detected_plan = self
            .idle_policy
            .plan
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|p| p.tier);
        let plan_override = self.settings().plan_tier;
        IdlePolicyState {
            plan_override,
            detected_plan,
            effective_plan: effective(plan_override, detected_plan),
            idle_pause_minutes: self
                .cached_vms()
                .into_iter()
                .map(|vm| (vm.id, vm.idle_pause_minutes))
                .collect(),
            stay_awake: self.store.read(|state| state.stay_awake.clone()),
            notifications_refused: self.idle_nudges.notifications_refused(),
        }
    }

    pub(crate) fn emit_idle_policy(&self) {
        self.emit("idlePolicy", &self.idle_policy_state());
    }

    /// Whether Idle Nudges for the machine are held back.
    pub fn is_stay_awake_active(&self, vm_id: &str) -> bool {
        let now = self.clock.now();
        self.store
            .read(|state| state.stay_awake.get(vm_id).is_some_and(|e| now < e.until))
    }

    /// Sets the machine's Native Idle Pause: `None` is the account's default and 0 is never.
    pub async fn set_native_idle_pause(&self, vm_id: &str, minutes: Option<u32>) -> Result<()> {
        if !matches!(minutes, None | Some(0 | 10..=60)) {
            bail!("Native Idle Pause is 10 to 60 minutes, never, or the account default");
        }
        let _changing = self.idle_policy.changing.lock().await;
        let client = self.signed_in().await?;
        if self.effective_plan(&client).await != PlanTier::WorkAndCompany {
            bail!("Native Idle Pause needs a Work or Company plan");
        }
        if matches!(
            self.stay_awake_mode(vm_id),
            Some(StayAwakeMode::WorkOverride { .. })
        ) {
            bail!("Cancel Stay Awake first");
        }
        self.patch_idle_pause(&client, vm_id, minutes).await?;
        self.emit_idle_policy();
        Ok(())
    }

    /// Starts a Stay Awake, or gives the one running a new end.
    pub async fn start_stay_awake(&self, vm_id: &str, minutes: u32) -> Result<()> {
        if !STAY_AWAKE_MINUTES.contains(&minutes) {
            bail!("Stay Awake is 30 minutes, 1 hour or 2 hours");
        }
        let _changing = self.idle_policy.changing.lock().await;
        let client = self.signed_in().await?;
        let work = self.effective_plan(&client).await == PlanTier::WorkAndCompany;
        let before = self
            .store
            .read(|state| state.stay_awake.get(vm_id).cloned());
        let mode = match before.as_ref().map(|e| &e.mode) {
            // The value from before the first override, not the `never` it left.
            Some(mode @ StayAwakeMode::WorkOverride { .. }) => mode.clone(),
            _ if work => {
                let previous_idle_pause_minutes = client
                    .get_vm(vm_id)
                    .await
                    .context("could not read the Machine's idle setting")?
                    .idle_pause_minutes;
                // Maybe the Stay Awake of another computer: put back as the machine's own value,
                // it would stay for good.
                if previous_idle_pause_minutes == Some(0) {
                    bail!(
                        "Native Idle Pause is already Never, maybe from Stay Awake on another \
                         computer"
                    );
                }
                StayAwakeMode::WorkOverride {
                    previous_idle_pause_minutes,
                }
            }
            _ => StayAwakeMode::TrialSuppress,
        };
        let entry = StayAwakeEntry {
            vm_id: vm_id.to_owned(),
            until: self.clock.now() + TimeDelta::minutes(minutes.into()),
            mode,
        };
        // Saved first: after a crash in between, the next launch restores an unchanged value.
        self.save_stay_awake(vm_id, Some(entry.clone()))?;
        self.clear_idle_nudge(vm_id);
        if work && let Err(e) = self.patch_idle_pause(&client, vm_id, Some(0)).await {
            let may_have_applied = e
                .downcast_ref::<BrunyApiError>()
                .is_none_or(BrunyApiError::is_transient);
            let back = before.or_else(|| {
                may_have_applied.then(|| StayAwakeEntry {
                    until: self.clock.now(),
                    ..entry
                })
            });
            self.save_stay_awake(vm_id, back)?;
            self.emit_idle_policy();
            return Err(e);
        }
        self.emit_idle_policy();
        Ok(())
    }

    /// Ends a Stay Awake early. A Work override that cannot be restored now is retried.
    pub async fn cancel_stay_awake(&self, vm_id: &str) -> Result<()> {
        let _changing = self.idle_policy.changing.lock().await;
        let Some(entry) = self
            .store
            .read(|state| state.stay_awake.get(vm_id).cloned())
        else {
            return Ok(());
        };
        let result = match entry.mode {
            StayAwakeMode::TrialSuppress => self.save_stay_awake(vm_id, None),
            StayAwakeMode::WorkOverride {
                previous_idle_pause_minutes,
            } => {
                let now = self.clock.now();
                self.save_stay_awake(
                    vm_id,
                    Some(StayAwakeEntry {
                        until: now.min(entry.until),
                        ..entry
                    }),
                )?;
                match self.signed_in().await {
                    Ok(client) => {
                        match self
                            .restore_idle_pause(&client, vm_id, previous_idle_pause_minutes)
                            .await
                        {
                            Ok(()) => self.save_stay_awake(vm_id, None),
                            Err(e) => Err(e),
                        }
                    }
                    Err(e) => Err(e),
                }
            }
        };
        self.emit_idle_policy();
        result
    }

    /// Ends every Work override, before the app quits or the Mac sleeps. Gives up after a while so
    /// neither hangs.
    pub async fn restore_all_work_stay_awake(&self) {
        // At once, since a change under way may take all of the time there is.
        self.make_work_stay_awake_due();
        tokio::select! {
            biased;
            _ = self.end_work_stay_awake() => {}
            () = self.clock.sleep(RESTORE_BUDGET) => {
                tracing::warn!("out of time before every idle setting was restored");
            }
        }
    }

    /// A Work override found at launch was left by a crash or an unfinished quit.
    pub async fn reconcile_stay_awake_on_startup(&self) -> Option<Duration> {
        self.end_work_stay_awake().await
    }

    /// Restores each Stay Awake once it is over, for as long as the app runs.
    pub async fn run_stay_awake(&self) {
        let mut retry_after = self.reconcile_stay_awake_on_startup().await;
        loop {
            self.clock
                .sleep(retry_after.unwrap_or_default().max(EVERY))
                .await;
            retry_after = self.expire_stay_awake().await;
        }
    }

    /// One pass over those that are over. Answers how long Bruny asked to be left alone.
    pub async fn expire_stay_awake(&self) -> Option<Duration> {
        let _changing = self.idle_policy.changing.lock().await;
        let now = self.clock.now();
        let due: Vec<StayAwakeEntry> = self.store.read(|state| {
            let entries = state.stay_awake.values();
            entries.filter(|e| now >= e.until).cloned().collect()
        });
        if due.is_empty() {
            return None;
        }
        let mut retry_after = None;
        for entry in due {
            let done = match entry.mode {
                StayAwakeMode::TrialSuppress => true,
                StayAwakeMode::WorkOverride {
                    previous_idle_pause_minutes,
                } => {
                    let Some(client) = self.client().await else {
                        continue;
                    };
                    match self
                        .restore_idle_pause(&client, &entry.vm_id, previous_idle_pause_minutes)
                        .await
                    {
                        Ok(()) => true,
                        Err(e) => {
                            tracing::warn!("could not restore {}: {e:#}", entry.vm_id);
                            let api = e.downcast_ref::<BrunyApiError>();
                            retry_after = retry_after.max(api.and_then(BrunyApiError::retry_after));
                            api.is_some_and(|e| !e.is_transient())
                                && now - entry.until >= GIVE_UP_AFTER
                        }
                    }
                }
            };
            if done && let Err(e) = self.save_stay_awake(&entry.vm_id, None) {
                tracing::warn!("could not save the end of a Stay Awake: {e:#}");
            }
        }
        self.emit_idle_policy();
        retry_after
    }

    fn make_work_stay_awake_due(&self) {
        let now = self.clock.now();
        let saved = self.store.update(|state| {
            for entry in state.stay_awake.values_mut() {
                if entry.mode != StayAwakeMode::TrialSuppress {
                    entry.until = entry.until.min(now);
                }
            }
            Ok(())
        });
        if let Err(e) = saved {
            tracing::warn!("could not end the Stay Awakes: {e:#}");
        }
    }

    /// Makes every Work override due, and sees to what is due.
    async fn end_work_stay_awake(&self) -> Option<Duration> {
        {
            let _changing = self.idle_policy.changing.lock().await;
            self.make_work_stay_awake_due();
        }
        self.expire_stay_awake().await
    }

    pub(crate) async fn effective_plan(&self, client: &Arc<BrunyRestClient>) -> PlanTier {
        let plan_override = self.settings().plan_tier;
        let detected = match plan_override {
            PlanTierOverride::Auto => self.detect_plan(client).await,
            _ => None,
        };
        effective(plan_override, detected)
    }

    /// Reads the account's plan, at most daily. A passing failure answers the plan read before.
    async fn detect_plan(&self, client: &Arc<BrunyRestClient>) -> Option<PlanTier> {
        let now = self.clock.now();
        if let Some(plan) = self.idle_policy.plan.lock().unwrap().as_ref()
            && Arc::ptr_eq(&plan.client, client)
            && now - plan.at < PLAN_CACHE
        {
            return plan.tier;
        }
        let tier = match client.me().await {
            Ok(me) => parse_plan(&me),
            Err(e) if e.status() == Some(StatusCode::NOT_FOUND) => None,
            Err(e) => {
                tracing::warn!("could not read the account's plan: {e}");
                self.reject_key(client, &e).await;
                // A plan once read stays known; `at` stays too, so the next look asks again.
                let plan = self.idle_policy.plan.lock().unwrap();
                return plan
                    .as_ref()
                    .filter(|p| e.is_transient() && Arc::ptr_eq(&p.client, client))
                    .and_then(|p| p.tier);
            }
        };
        *self.idle_policy.plan.lock().unwrap() = Some(DetectedPlan {
            client: client.clone(),
            tier,
            at: now,
        });
        self.emit_idle_policy();
        // Only a Trial shows the quota gauge.
        self.emit("billing", &self.billing_summary());
        tier
    }

    /// Puts back a machine's own value, unless the `never` of the Stay Awake is already gone.
    async fn restore_idle_pause(
        &self,
        client: &Arc<BrunyRestClient>,
        vm_id: &str,
        previous: Option<u32>,
    ) -> Result<()> {
        let live = match client.get_vm(vm_id).await {
            Ok(vm) => vm.idle_pause_minutes,
            Err(e) => {
                self.reject_key(client, &e).await;
                return Err(e.into());
            }
        };
        if live == Some(0) {
            return self.patch_idle_pause(client, vm_id, previous).await;
        }
        self.update_vm(vm_id, |vm| vm.idle_pause_minutes = live);
        Ok(())
    }

    async fn patch_idle_pause(
        &self,
        client: &Arc<BrunyRestClient>,
        vm_id: &str,
        minutes: Option<u32>,
    ) -> Result<()> {
        if let Err(e) = client.patch_idle_pause(vm_id, minutes).await {
            self.reject_key(client, &e).await;
            let why = e.message();
            let error = anyhow::Error::from(e);
            return Err(match why {
                Some(why) => error.context(why),
                None => error,
            });
        }
        self.update_vm(vm_id, |vm| vm.idle_pause_minutes = minutes);
        Ok(())
    }

    fn stay_awake_mode(&self, vm_id: &str) -> Option<StayAwakeMode> {
        self.store
            .read(|state| state.stay_awake.get(vm_id).map(|e| e.mode.clone()))
    }

    fn save_stay_awake(&self, vm_id: &str, entry: Option<StayAwakeEntry>) -> Result<()> {
        self.store.update(|state| {
            match entry {
                Some(entry) => state.stay_awake.insert(vm_id.to_owned(), entry),
                None => state.stay_awake.remove(vm_id),
            };
            Ok(())
        })
    }
}

fn effective(plan_override: PlanTierOverride, detected: Option<PlanTier>) -> PlanTier {
    match plan_override {
        PlanTierOverride::Auto => detected.unwrap_or(PlanTier::Trial),
        PlanTierOverride::Trial => PlanTier::Trial,
        PlanTierOverride::WorkAndCompany => PlanTier::WorkAndCompany,
    }
}
