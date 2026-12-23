use crate::support::{MockBruny, page};
use serde_json::{Value, json};
use t3bruny_lib::events::EventsHub;

fn event(n: u32) -> Value {
    json!({
        "id": format!("event-{n}"),
        "account_id": "a0000000-0000-0000-0000-000000000000",
        "action": "vm.stop.succeeded",
        "actor_id": "host",
        "actor_type": "system",
        "created_at": format!("2026-12-23T08:00:{n:02}.5Z"),
        "ip": "",
        "metadata": { "host": "host", "name": "worker-01" },
        "target_id": "vm-1",
        "target_type": "vm"
    })
}

fn events(numbers: impl IntoIterator<Item = u32>) -> Vec<Value> {
    numbers.into_iter().map(event).collect()
}

#[tokio::test]
async fn everyone_hears_of_each_event_once_and_in_order() {
    let bruny = MockBruny::start().await;
    let client = bruny.client();
    let hub = EventsHub::default();
    bruny.on("/v1/events", 200, page(events([2, 1]), Some("older")));
    hub.poll(&client, None).await.unwrap();
    assert_eq!(
        bruny.requests().len(),
        1,
        "the first poll does not walk the whole history"
    );

    let (recent, mut feed) = hub.subscribe();
    let (_, mut costs) = hub.subscribe();
    assert_eq!(
        recent.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
        ["event-2", "event-1"]
    );
    assert_eq!(recent[0].action, "vm.stop.succeeded");
    assert_eq!(recent[0].metadata["name"], "worker-01");

    // More than a page happened since: the hub reads on until it reaches what it knows.
    bruny.on("/v1/events", 200, page(events([5, 4]), Some("next")));
    bruny.on(
        "/v1/events?cursor=next",
        200,
        page(events([3, 2]), Some("older")),
    );
    hub.poll(&client, None).await.unwrap();
    hub.poll(&client, None).await.unwrap();
    for consumer in [&mut feed, &mut costs] {
        for expected in ["event-3", "event-4", "event-5"] {
            assert_eq!(consumer.try_recv().unwrap().id, expected);
        }
        assert!(consumer.try_recv().is_err());
    }
}

#[tokio::test]
async fn a_poll_that_fails_halfway_misses_nothing_later() {
    let bruny = MockBruny::start().await;
    let client = bruny.client();
    let hub = EventsHub::default();
    bruny.on("/v1/events", 200, page(events([1]), None));
    hub.poll(&client, None).await.unwrap();

    bruny.on("/v1/events", 200, page(events([3]), Some("next")));
    bruny.on("/v1/events?cursor=next", 500, json!({}));
    assert!(hub.poll(&client, None).await.is_err());
    assert_eq!(hub.subscribe().0.len(), 1);

    bruny.on("/v1/events?cursor=next", 200, page(events([2, 1]), None));
    hub.poll(&client, None).await.unwrap();
    assert_eq!(hub.subscribe().0.len(), 3);
}

#[tokio::test]
async fn the_first_poll_goes_back_as_far_as_asked() {
    let bruny = MockBruny::start().await;
    let hub = EventsHub::default();
    bruny.on("/v1/events", 200, page(events([9, 8]), Some("2")));
    bruny.on("/v1/events?cursor=2", 200, page(events([7, 6]), Some("3")));
    bruny.on("/v1/events?cursor=3", 200, page(events([5]), None));
    let since = "2026-12-23T08:00:07Z".parse().unwrap();
    hub.poll(&bruny.client(), Some(since)).await.unwrap();
    assert_eq!(hub.recent().len(), 4);
    assert_eq!(bruny.requests().len(), 2);
}
