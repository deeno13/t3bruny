use crate::support::MockBruny;
use chrono::DateTime;
use serde_json::json;
use std::time::Duration;
use t3bruny_lib::catalog::CatalogCache;
use t3bruny_lib::clock::FakeClock;
use t3bruny_lib::paths::AppPaths;

const PATHS: [&str; 3] = ["/v1/regions", "/v1/plans", "/v1/images"];
const HOUR: Duration = Duration::from_secs(60 * 60);

async fn bruny() -> MockBruny {
    let bruny = MockBruny::start().await;
    let region = json!({ "id": "kul1", "name": "Kuala Lumpur 1", "available": true });
    bruny.on(PATHS[0], 200, json!({ "items": [region] }));
    let plan = json!({
        "id": "medium-8g", "name": "Medium", "vcpus": 4, "memory_mb": 8192, "disk_gb": 60,
        "price_cents_hour": null, "available": true, "headless": false, "trial": true
    });
    let unsized_plan = json!({
        "id": "medium", "name": "Medium", "vcpus": null, "memory_mb": 12288, "disk_gb": 120,
        "price_cents_hour": null, "available": false, "headless": false, "trial": true
    });
    bruny.on(PATHS[1], 200, json!({ "items": [plan, unsized_plan] }));
    let image = json!({ "id": "debian-13-desktop", "name": "Debian 13 desktop (XFCE)" });
    bruny.on(PATHS[2], 200, json!({ "items": [image] }));
    bruny
}

fn asked(bruny: &MockBruny) -> [usize; 3] {
    PATHS.map(|path| bruny.count(&format!("GET {path}")))
}

#[tokio::test]
async fn bruny_is_asked_once_a_day_across_restarts() {
    let bruny = bruny().await;
    let client = bruny.client();
    let root = tempfile::tempdir().unwrap();
    let paths = AppPaths::under(root.path());
    let clock = FakeClock::new(DateTime::UNIX_EPOCH);
    let cache = CatalogCache::new(&paths, clock.clone());

    let first = cache.get(&client).await.unwrap();
    assert_eq!(first.plans[0].memory_mb, 8192);
    assert_eq!(first.plans[1].vcpus, None);
    clock.advance(HOUR * 23);
    assert_eq!(cache.get(&client).await.unwrap(), first);
    let restarted = CatalogCache::new(&paths, clock.clone());
    assert_eq!(restarted.get(&client).await.unwrap(), first);
    assert_eq!(asked(&bruny), [1, 1, 1]);

    clock.advance(HOUR);
    let next = restarted.get(&client).await.unwrap();
    assert_eq!(next.fetched_at, first.fetched_at + HOUR * 24);
    assert_eq!(asked(&bruny), [2, 2, 2]);
}

#[tokio::test]
async fn a_failure_is_not_cached() {
    let bruny = bruny().await;
    bruny.then("/v1/plans", 503, json!({}));
    let root = tempfile::tempdir().unwrap();
    let clock = FakeClock::new(DateTime::UNIX_EPOCH);
    let cache = CatalogCache::new(&AppPaths::under(root.path()), clock);
    assert!(cache.get(&bruny.client()).await.is_err());
    assert!(cache.get(&bruny.client()).await.is_ok());
}
