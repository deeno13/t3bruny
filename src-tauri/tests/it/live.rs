//! Read-only checks against the real Bruny account of whoever runs them; they wake nothing.
//! `cargo test --test it live -- --ignored`

use t3bruny_lib::bruny::{AuthEnv, BrunyRestClient, auth};
use t3bruny_lib::paths::AppPaths;

#[tokio::test]
#[ignore = "needs a signed-in bruny CLI"]
async fn real_answers_decode() {
    let (env, paths) = (AuthEnv::from_process(), AppPaths::for_user().unwrap());
    let cli = auth::locate_cli(&env, &paths)
        .await
        .expect("bruny is installed");
    let credentials = auth::discover(&env, &paths, Some(&cli))
        .await
        .expect("bruny is signed in");
    let client = BrunyRestClient::new(credentials).unwrap();
    client.list_vms().await.unwrap();
    let newest = client.events(None).await.unwrap();
    let Some(cursor) = newest.next_cursor else {
        return;
    };
    let older = client.events(Some(&cursor)).await.unwrap();
    assert!(
        older
            .items
            .iter()
            .all(|event| !newest.items.contains(event))
    );
}
