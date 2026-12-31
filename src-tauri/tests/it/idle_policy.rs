use crate::support::{KEY, MockBruny, page, vm};
use chrono::{DateTime, TimeDelta};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use t3bruny_lib::app::App;
use t3bruny_lib::bruny::AuthEnv;
use t3bruny_lib::clock::FakeClock;
use t3bruny_lib::contracts::NoPoolLeaseGuard;
use t3bruny_lib::idle_policy::{PlanTier, PlanTierOverride, StayAwakeMode};
use t3bruny_lib::paths::AppPaths;

const VM: &str = "/v1/vms/vm-1";
const PATCH: &str = "PATCH /v1/vms/vm-1";
const MINUTE: Duration = Duration::from_secs(60);

struct Desktop {
    bruny: MockBruny,
    root: tempfile::TempDir,
    clock: Arc<FakeClock>,
    app: Arc<App>,
}

fn open(root: &tempfile::TempDir, clock: Arc<FakeClock>) -> Arc<App> {
    App::new(
        AppPaths::under(root.path()),
        AuthEnv::default(),
        clock,
        Arc::new(NoPoolLeaseGuard),
        Box::new(|_, _| {}),
    )
    .unwrap()
}

/// `vm-1` as Bruny has it, with `idle` as its own idle time.
fn machine(idle: Value) -> Value {
    let mut machine = vm("vm-1", "calm-otter", "running");
    machine["idle_pause_minutes"] = idle;
    machine["effective_idle_pause_minutes"] = json!(30);
    machine
}

fn patched(minutes: Value) -> String {
    json!({ "idle_pause_minutes": minutes }).to_string()
}

impl Desktop {
    /// Signed in to an account on `plan`, whose one machine has `idle` as its idle time.
    async fn new(plan: Option<&str>, idle: Value) -> Self {
        let bruny = MockBruny::start().await;
        if let Some(plan) = plan {
            bruny.on("/v1/me", 200, json!({ "plan": plan }));
        }
        bruny.on(VM, 200, machine(idle.clone()));
        bruny.on("/v1/vms", 200, page(vec![machine(idle)], None));
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(root.path());
        std::fs::create_dir_all(paths.bruny_cli_config().parent().unwrap()).unwrap();
        std::fs::write(
            paths.bruny_cli_config(),
            json!({ "url": bruny.url, "api_key": KEY }).to_string(),
        )
        .unwrap();
        crate::support::fake_cli(&root.path().join("bin"), "exit 0");
        let clock = FakeClock::new(DateTime::UNIX_EPOCH);
        let app = open(&root, clock.clone());
        Self {
            bruny,
            root,
            clock,
            app,
        }
    }

    /// The app as the next launch finds it.
    fn relaunch(&mut self) {
        self.app = open(&self.root, self.clock.clone());
    }

    /// What the machine's own idle time is from now on, whoever set it.
    fn set_live(&self, idle: Value) {
        self.bruny.on(VM, 200, machine(idle));
    }

    /// Starts a Stay Awake and has Bruny answer with the `never` it set.
    async fn stay_awake(&self, minutes: u32) {
        self.app.start_stay_awake("vm-1", minutes).await.unwrap();
        self.set_live(json!(0));
    }

    fn previous(&self) -> Option<Option<u32>> {
        let state = self.app.idle_policy_state();
        match state.stay_awake.get("vm-1")?.mode {
            StayAwakeMode::WorkOverride {
                previous_idle_pause_minutes,
            } => Some(previous_idle_pause_minutes),
            StayAwakeMode::TrialSuppress => None,
        }
    }
}

#[tokio::test]
async fn an_unknown_plan_is_trial_and_is_never_patched() {
    // No `/v1/me`, a plan of an unknown name, and one that is not a name.
    for plan in [None, Some("enterprise-plus"), Some("")] {
        let desktop = Desktop::new(plan, json!(0)).await;
        let app = &desktop.app;
        let state = app.load_idle_policy().await;
        assert_eq!(state.detected_plan, None);
        assert_eq!(state.effective_plan, PlanTier::Trial);
        assert!(app.set_native_idle_pause("vm-1", Some(30)).await.is_err());

        app.start_stay_awake("vm-1", 30).await.unwrap();
        assert!(app.is_stay_awake_active("vm-1"));
        desktop.clock.advance(30 * MINUTE);
        assert!(!app.is_stay_awake_active("vm-1"));
        app.expire_stay_awake().await;
        assert!(app.idle_policy_state().stay_awake.is_empty());
        app.start_stay_awake("vm-1", 60).await.unwrap();
        app.cancel_stay_awake("vm-1").await.unwrap();
        app.restore_all_work_stay_awake().await;

        assert_eq!(desktop.bruny.count(PATCH), 0);
    }
}

#[tokio::test]
async fn the_override_beats_what_bruny_says() {
    let desktop = Desktop::new(Some("work"), json!(null)).await;
    let app = &desktop.app;
    assert_eq!(
        app.load_idle_policy().await.effective_plan,
        PlanTier::WorkAndCompany
    );
    let mut settings = app.settings();
    settings.plan_tier = PlanTierOverride::Trial;
    app.save_settings(settings).unwrap();
    assert!(app.set_native_idle_pause("vm-1", None).await.is_err());
    app.start_stay_awake("vm-1", 30).await.unwrap();
    assert_eq!(desktop.bruny.count(PATCH), 0);
    // Asked once a day.
    app.load_idle_policy().await;
    assert_eq!(desktop.bruny.count("GET /v1/me"), 1);
}

#[tokio::test]
async fn a_passing_failure_keeps_the_plan_read_before() {
    let desktop = Desktop::new(Some("work"), json!(30)).await;
    let app = &desktop.app;
    app.load_idle_policy().await;
    desktop
        .clock
        .advance(TimeDelta::hours(25).to_std().unwrap());
    desktop.bruny.on("/v1/me", 503, json!({}));
    desktop.stay_awake(120).await;
    assert_eq!(desktop.bruny.bodies(PATCH), [patched(json!(0))]);
    // Still asked again.
    app.load_idle_policy().await;
    assert_eq!(desktop.bruny.count("GET /v1/me"), 3);
}

#[tokio::test]
async fn native_idle_pause_is_patched_on_a_work_plan() {
    let desktop = Desktop::new(Some("company"), json!(30)).await;
    let app = &desktop.app;
    desktop.bruny.on(VM, 200, machine(json!(30)));
    for minutes in [Some(10), Some(60), Some(0), None] {
        app.set_native_idle_pause("vm-1", minutes).await.unwrap();
    }
    for minutes in [1, 9, 61] {
        assert!(
            app.set_native_idle_pause("vm-1", Some(minutes))
                .await
                .is_err()
        );
    }
    assert_eq!(
        desktop.bruny.bodies(PATCH),
        [10.into(), 60.into(), 0.into(), Value::Null].map(patched)
    );
}

#[tokio::test]
async fn stay_awake_restores_the_raw_value_when_the_timer_expires() {
    for previous in [None, Some(30)] {
        let desktop = Desktop::new(Some("work"), json!(previous)).await;
        let app = desktop.app.clone();
        app.refresh_fleet().await;
        app.load_idle_policy().await;
        let running = tokio::spawn({
            let app = app.clone();
            async move { app.run_stay_awake().await }
        });
        desktop.stay_awake(30).await;
        assert_eq!(desktop.previous(), Some(previous));
        // A second start keeps the value from before the first.
        app.start_stay_awake("vm-1", 60).await.unwrap();
        assert_eq!(desktop.previous(), Some(previous));
        assert!(app.set_native_idle_pause("vm-1", Some(20)).await.is_err());

        desktop.clock.advance(59 * MINUTE);
        assert_eq!(app.expire_stay_awake().await, None);
        assert_eq!(desktop.bruny.count(PATCH), 2);
        desktop.clock.advance(MINUTE);
        crate::support::until("the restore", || {
            app.idle_policy_state().stay_awake.is_empty()
        })
        .await;
        running.abort();

        assert_eq!(
            desktop.bruny.bodies(PATCH),
            [json!(0), json!(0), json!(previous)].map(patched)
        );
        assert_eq!(app.idle_policy_state().idle_pause_minutes["vm-1"], previous);
    }
}

#[tokio::test]
async fn cancel_and_quit_restore_a_work_override() {
    let desktop = Desktop::new(Some("work"), json!(null)).await;
    let app = &desktop.app;
    desktop.stay_awake(120).await;
    app.cancel_stay_awake("vm-1").await.unwrap();
    desktop.set_live(json!(null));
    desktop.stay_awake(120).await;
    app.restore_all_work_stay_awake().await;
    assert!(app.idle_policy_state().stay_awake.is_empty());
    assert_eq!(
        desktop.bruny.bodies(PATCH),
        [json!(0), json!(null), json!(0), json!(null)].map(patched)
    );
}

#[tokio::test]
async fn a_restore_cut_short_by_sleep_ends_stay_awake_and_is_finished_later() {
    let desktop = Desktop::new(Some("work"), json!(30)).await;
    let app = &desktop.app;
    desktop.stay_awake(120).await;
    // The budget is over before Bruny has answered.
    tokio::join!(app.restore_all_work_stay_awake(), async {
        desktop.clock.advance(Duration::from_secs(10));
    });
    assert_eq!(desktop.previous(), Some(Some(30)));
    assert!(!app.is_stay_awake_active("vm-1"));

    app.expire_stay_awake().await;
    assert!(app.idle_policy_state().stay_awake.is_empty());
    assert_eq!(
        desktop.bruny.bodies(PATCH),
        [0, 30].map(|m| patched(json!(m)))
    );
}

#[tokio::test]
async fn sleep_ends_stay_awake_even_while_another_change_is_stalled() {
    let desktop = Desktop::new(Some("work"), json!(30)).await;
    let app = &desktop.app;
    desktop.stay_awake(120).await;
    tokio::select! {
        biased;
        _ = app.set_native_idle_pause("vm-2", Some(20)) => panic!("it was not stalled"),
        _ = async {
            tokio::join!(app.restore_all_work_stay_awake(), async {
                desktop.clock.advance(Duration::from_secs(10));
            })
        } => {}
    }
    assert!(!app.is_stay_awake_active("vm-1"));
    app.expire_stay_awake().await;
    assert!(app.idle_policy_state().stay_awake.is_empty());
}

#[tokio::test]
async fn a_machine_already_at_never_gets_no_stay_awake() {
    // Its own setting, or the Stay Awake of another computer: Bruny does not say which.
    let desktop = Desktop::new(Some("work"), json!(0)).await;
    let error = desktop.app.start_stay_awake("vm-1", 30).await.unwrap_err();
    assert!(error.to_string().contains("already Never"));
    assert!(desktop.app.idle_policy_state().stay_awake.is_empty());
    assert_eq!(desktop.bruny.count(PATCH), 0);
}

#[tokio::test]
async fn a_value_changed_elsewhere_is_left_alone() {
    let desktop = Desktop::new(Some("work"), json!(30)).await;
    let app = &desktop.app;
    app.refresh_fleet().await;
    for cancelled in [true, false] {
        desktop.set_live(json!(30));
        desktop.stay_awake(30).await;
        desktop.set_live(json!(20));
        if cancelled {
            app.cancel_stay_awake("vm-1").await.unwrap();
        } else {
            desktop.clock.advance(30 * MINUTE);
            app.expire_stay_awake().await;
        }
        let state = app.idle_policy_state();
        assert!(state.stay_awake.is_empty());
        assert_eq!(state.idle_pause_minutes["vm-1"], Some(20));
    }
    assert_eq!(
        desktop.bruny.bodies(PATCH),
        [0, 0].map(|m| patched(json!(m)))
    );
}

#[tokio::test]
async fn the_next_launch_restores_what_a_crash_left() {
    for (plan_after, expired) in [("work", false), ("work", true), ("trial", false)] {
        let mut desktop = Desktop::new(Some("work"), json!(30)).await;
        desktop.stay_awake(30).await;
        if expired {
            desktop.clock.advance(60 * MINUTE);
        }
        desktop
            .bruny
            .on("/v1/me", 200, json!({ "plan": plan_after }));
        desktop.relaunch();
        // Bruny is down for the first try.
        desktop.bruny.then(VM, 503, json!({}));
        desktop.app.reconcile_stay_awake_on_startup().await;
        assert_eq!(desktop.previous(), Some(Some(30)));
        assert!(!desktop.app.is_stay_awake_active("vm-1"));
        desktop.app.expire_stay_awake().await;

        assert!(desktop.app.idle_policy_state().stay_awake.is_empty());
        assert_eq!(
            desktop.bruny.bodies(PATCH),
            [0, 30].map(|m| patched(json!(m)))
        );
    }
}

#[tokio::test]
async fn a_refused_start_leaves_no_stay_awake() {
    let desktop = Desktop::new(Some("work"), json!(30)).await;
    desktop.bruny.then(VM, 200, machine(json!(30)));
    desktop.bruny.then(
        VM,
        403,
        json!({ "error": { "message": "Not on your plan." } }),
    );
    let error = desktop.app.start_stay_awake("vm-1", 30).await.unwrap_err();
    assert!(format!("{error:#}").contains("Not on your plan."));
    assert!(desktop.app.idle_policy_state().stay_awake.is_empty());
}

#[tokio::test]
async fn an_unanswered_start_is_put_back() {
    let desktop = Desktop::new(Some("work"), json!(30)).await;
    desktop.bruny.then(VM, 200, machine(json!(30)));
    desktop.bruny.then(VM, 502, json!({}));
    assert!(desktop.app.start_stay_awake("vm-1", 30).await.is_err());
    assert!(!desktop.app.is_stay_awake_active("vm-1"));
    desktop.set_live(json!(0));
    desktop.app.expire_stay_awake().await;
    assert_eq!(
        desktop.bruny.bodies(PATCH),
        [0, 30].map(|m| patched(json!(m)))
    );
}

#[tokio::test]
async fn a_machine_that_is_gone_is_given_up_on_after_a_week() {
    let desktop = Desktop::new(Some("work"), json!(30)).await;
    let app = &desktop.app;
    desktop.stay_awake(30).await;
    desktop.bruny.on(VM, 404, json!({}));
    desktop.clock.advance(30 * MINUTE);
    app.expire_stay_awake().await;
    assert_eq!(desktop.previous(), Some(Some(30)));
    desktop.clock.advance(TimeDelta::days(7).to_std().unwrap());
    app.expire_stay_awake().await;
    assert!(app.idle_policy_state().stay_awake.is_empty());
}
