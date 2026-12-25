//! An unmatched `/api/*` path must 404 as JSON, not fall through to the SPA
//! shell. A client library or script hitting a typo'd endpoint should be able
//! to tell the request failed rather than parse an HTML page as data. Every
//! non-API path keeps the SPA fallback the hash router relies on.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use beacon_core::api::{router, AppState};
use beacon_core::store::Store;
use beacon_core::testing::FakeStore;
use tokio::sync::RwLock;

async fn get(path: &str, state: AppState) -> (u16, String, Option<String>) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status().as_u16();
    let content_type = res
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8(bytes.to_vec()).unwrap();
    (status, body, content_type)
}

fn state() -> AppState {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, "[store]\npath = \"/tmp/t.db\"\n").unwrap();
    std::mem::forget(dir); // keep the temp dir alive for the test's lifetime

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory = beacon_core::testing::scripted_metric_factory(beacon_core::domain::Outcome::Up {
        status: 200,
    });

    AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![])),
        token: None,
        writer: Arc::new(beacon_core::config::writer::ConfigWriter::new(path.clone())),
        supervisor: Arc::new(beacon_core::supervisor::Supervisor::new(
            store,
            vec![],
            factory,
            tokio_util::sync::CancellationToken::new(),
        )),
        config_path: path,
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    }
}

#[tokio::test]
async fn an_unmatched_api_path_returns_404_json() {
    let (status, body, content_type) = get("/api/does-not-exist", state()).await;

    assert_eq!(status, 404);
    assert_eq!(content_type.as_deref(), Some("application/json"));
    assert!(body.contains("not found"), "body was: {body}");
    assert!(
        !body.contains("<html"),
        "SPA shell leaked into API 404: {body}"
    );
}

#[tokio::test]
async fn an_unmatched_api_prefix_with_no_trailing_segment_also_404s() {
    let (status, _body, _ct) = get("/api", state()).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn a_non_api_path_still_falls_back_to_the_spa_shell() {
    let (status, body, _ct) = get("/targets/some-target", state()).await;

    assert_eq!(status, 200);
    assert!(body.contains("<html") || body.contains("<!doctype") || body.contains("<!DOCTYPE"));
}
