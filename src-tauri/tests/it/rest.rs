use crate::support::{KEY, MockBruny, page, vm};
use serde_json::json;
use std::time::Duration;
use t3bruny_lib::bruny::{
    AuthSource, BrunyApiError, BrunyRestClient, Credentials, PowerState, VmAction,
};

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

#[tokio::test]
async fn parses_vm_metrics_across_response_shapes() {
    let bruny = MockBruny::start().await;
    let client = bruny.client();

    // Series-map shape with optional/missing disk field.
    bruny.on(
        "/v1/vms/vm-1/metrics",
        200,
        json!({
            "cpu": [
                { "t": "2026-12-23T08:00:00Z", "v": 12.5 },
                { "timestamp": 1_798_012_860, "value": 25.0 }
            ],
            "memory": [
                { "ts": 1_798_012_800_000_i64, "used": 2, "total": 8 }
            ]
        }),
    );
    let m1 = client.get_vm_metrics("vm-1").await.unwrap();
    assert_eq!(m1.cpu.len(), 2);
    assert_eq!(m1.cpu[0].value, 12.5);
    assert_eq!(m1.cpu[1].value, 25.0);
    assert_eq!(m1.ram.len(), 1);
    assert!((m1.ram[0].value - 25.0).abs() < 1e-6);
    assert!(m1.disk.is_empty());

    // Combined sample-array shape with aliased fields and missing values.
    bruny.on(
        "/v1/vms/vm-2/metrics",
        200,
        json!({
            "points": [
                { "timestamp": "2026-12-23T08:00:00Z", "cpu_pct": 10.0, "mem_pct": 40.0, "disk_pct": 55.5 },
                { "timestamp": "2026-12-23T08:01:00Z", "cpu": 18.0 }
            ]
        }),
    );
    let m2 = client.get_vm_metrics("vm-2").await.unwrap();
    assert_eq!(
        m2.cpu.iter().map(|p| p.value).collect::<Vec<_>>(),
        [10.0, 18.0]
    );
    assert_eq!(m2.ram.iter().map(|p| p.value).collect::<Vec<_>>(), [40.0]);
    assert_eq!(m2.disk.iter().map(|p| p.value).collect::<Vec<_>>(), [55.5]);

    // What Bruny sends.
    bruny.on(
        "/v1/vms/vm-3/metrics",
        200,
        json!({
            "interval_seconds": 5,
            "now": "2026-12-24T06:36:09.799355574Z",
            "samples": [{
                "ts": "2026-12-24T06:36:07.988612569Z",
                "cpu_percent": 1.2,
                "cpu_count": 4,
                "mem_used_bytes": 1_297_383_424_i64,
                "mem_cache_bytes": 1_532_718_592_i64,
                "mem_total_bytes": 4_112_330_752_i64,
                "disk_used_bytes": 7_857_664_000_i64,
                "disk_total_bytes": 42_058_584_064_i64,
                "load_1": 0.75
            }],
            "window_seconds": 900
        }),
    );
    let m3 = client.get_vm_metrics("vm-3").await.unwrap();
    assert_eq!(m3.cpu[0].value, 1.2);
    assert_eq!(m3.ram[0].value.round(), 32.0);
    assert_eq!(m3.disk[0].value.round(), 19.0);
    assert!(m3.disk[0].timestamp.is_some());
}

#[tokio::test]
async fn ids_cannot_change_which_request_is_sent() {
    let bruny = MockBruny::start().await;
    let client = bruny.client();
    let id = "../keys?all=1#";
    let _ = client.vm_action(id, VmAction::Pause).await;
    let _ = client.operation(id).await;
    let _ = client.vm(id).await;
    let _ = client.set_locked(id, false).await;
    let _ = client.delete_vm(id).await;
    let id = "..%2Fkeys%3Fall%3D1%23";
    assert_eq!(
        bruny.requests(),
        [
            format!("POST /v1/vms/{id}/actions"),
            format!("GET /v1/operations/{id}?wait=20"),
            format!("GET /v1/vms/{id}"),
            format!("PATCH /v1/vms/{id}"),
            format!("DELETE /v1/vms/{id}"),
        ]
    );
}
