//! Concurrent config edits queue behind one lock: the second waits for the
//! first's write and reload, then applies on top of it, so both land in the
//! file and in the running set.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const ONE_TARGET: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"
"#;

const TWO_TARGETS: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"

[[target]]
name = "web"
url = "https://web.example.com/"
"#;

fn state_for_full(path: std::path::PathBuf) -> AppState {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory: MetricFactory =
        beacon_core::testing::scripted_metric_factory(beacon_core::domain::Outcome::Up {
            status: 200,
        });
    AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![])),
        token: None,
        writer: Arc::new(ConfigWriter::new(path.clone())),
        supervisor: Arc::new(Supervisor::new(
            store,
            vec![],
            factory,
            CancellationToken::new(),
        )),
        config_path: path,
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    }
}

async fn put_timeout(router: Router, path: &'static str, body: &'static str) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router
        .oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

/// A temp config with `contents`, and the state and router over it.
fn setup(contents: &str) -> (tempfile::TempDir, std::path::PathBuf, AppState, Router) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, contents).unwrap();
    let state = state_for_full(path.clone());
    let router = router(state.clone());
    (dir, path, state, router)
}

async fn timeout_of(state: &AppState, name: &str) -> Option<Duration> {
    state
        .targets
        .read()
        .await
        .iter()
        .find(|t| t.name == name)
        .map(|t| t.timeout)
}

#[tokio::test]
async fn an_edit_waits_for_the_config_lock() {
    let (_dir, path, state, router) = setup(ONE_TARGET);

    let held = state.writer.lock().await;
    let put = tokio::spawn(put_timeout(
        router.clone(),
        "/api/targets/api",
        r#"{"name":"api","timeout":"20s"}"#,
    ));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!put.is_finished(), "the edit did not wait for the lock");
    assert!(
        !std::fs::read_to_string(&path).unwrap().contains("20s"),
        "the edit wrote the file while the lock was held"
    );
    assert_eq!(
        timeout_of(&state, "api").await,
        None,
        "the edit reloaded the running set while the lock was held"
    );

    drop(held);
    let (status, body) = tokio::time::timeout(Duration::from_secs(5), put)
        .await
        .expect("the edit completes once the lock is released")
        .unwrap();
    assert_eq!(status, 200, "{body}");
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains(r#"timeout = "20s""#));
    assert_eq!(
        timeout_of(&state, "api").await,
        Some(Duration::from_secs(20))
    );
}

// Positive control: without the lock this usually passes too; it pins that
// both edits land, not the race.
#[tokio::test]
async fn two_edits_to_different_targets_both_land() {
    let (_dir, path, state, router) = setup(TWO_TARGETS);

    let (api, web) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            put_timeout(
                router.clone(),
                "/api/targets/api",
                r#"{"name":"api","timeout":"20s"}"#
            ),
            put_timeout(
                router.clone(),
                "/api/targets/web",
                r#"{"name":"web","timeout":"30s"}"#
            ),
        )
    })
    .await
    .expect("both edits complete");
    assert_eq!(api.0, 200, "{}", api.1);
    assert_eq!(web.0, 200, "{}", web.1);

    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains(r#"timeout = "20s""#), "{on_disk}");
    assert!(on_disk.contains(r#"timeout = "30s""#), "{on_disk}");
    assert_eq!(
        timeout_of(&state, "api").await,
        Some(Duration::from_secs(20))
    );
    assert_eq!(
        timeout_of(&state, "web").await,
        Some(Duration::from_secs(30))
    );
}

// Positive control: both edits to one target apply, in arrival order.
#[tokio::test]
async fn two_edits_to_one_target_both_apply_in_order() {
    let (_dir, path, state, router) = setup(ONE_TARGET);

    let held = state.writer.lock().await;
    let first = tokio::spawn(put_timeout(
        router.clone(),
        "/api/targets/api",
        r#"{"name":"api","timeout":"20s"}"#,
    ));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let second = tokio::spawn(put_timeout(
        router.clone(),
        "/api/targets/api",
        r#"{"name":"api","timeout":"30s"}"#,
    ));
    drop(held);

    let (first, second) = tokio::time::timeout(Duration::from_secs(5), async {
        (first.await.unwrap(), second.await.unwrap())
    })
    .await
    .expect("both edits complete");
    assert_eq!(first.0, 200, "{}", first.1);
    assert_eq!(second.0, 200, "{}", second.1);

    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains(r#"timeout = "30s""#), "{on_disk}");
    assert!(!on_disk.contains("20s"), "{on_disk}");
    assert_eq!(
        timeout_of(&state, "api").await,
        Some(Duration::from_secs(30))
    );
}
