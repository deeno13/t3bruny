use crate::support::{KEY, MockBruny, page, vm};
use serde_json::json;
use std::time::Duration;
use t3bruny_lib::bruny::{AuthSource, BrunyApiError, BrunyRestClient, Credentials, PowerState};

#[tokio::test]
async fn lists_every_page_of_vms() {
    let bruny = MockBruny::start().await;
    bruny.on(
        "/v1/vms",
        200,
        page(vec![vm("vm-1", "worker-01", "stopped")], Some("a b")),
    );
    bruny.on(
        "/v1/vms?cursor=a+b",
        200,
        page(vec![vm("vm-2", "calm-otter", "running")], None),
    );
    let vms = bruny.client().list_vms().await.unwrap();

    let states: Vec<_> = vms
        .iter()
        .map(|vm| (vm.name.as_str(), vm.power_state()))
        .collect();
    assert_eq!(
        states,
        [
            ("worker-01", PowerState::Paused),
            ("calm-otter", PowerState::Running)
        ]
    );
    assert_eq!(vms[0].paused_reason.as_deref(), Some("user"));
    assert_eq!(
        (
            vms[0].idle_pause_minutes,
            vms[0].effective_idle_pause_minutes
        ),
        (None, 0)
    );
    assert_eq!(bruny.requests(), ["GET /v1/vms", "GET /v1/vms?cursor=a+b"]);
}

#[tokio::test]
async fn an_account_may_have_no_vms() {
    let bruny = MockBruny::start().await;
    bruny.on("/v1/vms", 200, page(vec![], None));
    assert_eq!(bruny.client().list_vms().await.unwrap(), []);
}

#[tokio::test]
async fn power_states_follow_desired_state_and_status() {
    let state = |desired: &str, status: &str| {
        let mut json = vm("vm-1", "worker-01", status);
        json["desired_state"] = json!(desired);
        serde_json::from_value::<t3bruny_lib::bruny::Vm>(json)
            .unwrap()
            .power_state()
    };
    assert_eq!(state("running", "stopped"), PowerState::Waking);
    assert_eq!(state("stopped", "running"), PowerState::Pausing);
    assert_eq!(state("deleted", "stopped"), PowerState::Other);
    assert_eq!(state("running", "something new"), PowerState::Other);
}

#[tokio::test]
async fn errors_say_what_to_do_next() {
    let bruny = MockBruny::start().await;
    let credentials = Credentials {
        api_key: "abx_old".into(),
        base_url: bruny.url.clone(),
        source: AuthSource::Environment,
    };
    assert!(!format!("{credentials:?}").contains("abx_"));
    let old_key = BrunyRestClient::new(credentials).unwrap();
    assert!(matches!(
        old_key.list_vms().await,
        Err(BrunyApiError::Unauthorized)
    ));

    let client = bruny.client();
    bruny.on("/v1/vms", 429, json!({}));
    let limited = client.list_vms().await.unwrap_err();
    assert_eq!(limited.retry_after(), Some(Duration::from_secs(90)));

    bruny.on("/v1/vms", 503, json!({ "detail": KEY }));
    assert_eq!(
        client.list_vms().await.unwrap_err().to_string(),
        "Bruny answered 503 Service Unavailable"
    );

    bruny.on("/v1/vms", 200, json!({ "unexpected": true }));
    assert!(matches!(
        client.list_vms().await,
        Err(BrunyApiError::Decode(_))
    ));
}
