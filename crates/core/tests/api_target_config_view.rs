//! The edit form reads a target as configured, with secrets hidden.
//!
//! Rationale: the edit form pre-fills from this view, so it must show the
//! target's own `[[target]]` section (absent overrides as `null`, not the
//! resolved defaults), and it must never carry a credential out of the
//! process: userinfo, query and fragment are stripped, and `url_redacted`
//! tells the form that something was hidden.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const CONFIG: &str = r#"[store]
path = "/tmp/beacon-view.db"

[[target]]
name = "secret"
url = "https://user:pass@example.com/health?key=abc"
timeout = "5s"
failure_threshold = 4

[target.settings.web-vitals.tls]
warn_days = 20

[[target]]
name = "plain"
url = "https://example.com/"

[[target]]
name = "bare"
url = "https://example.com"

[[target]]
name = "broken"
url = "https://user:pass@exa mple.com/?key=abc"
"#;

/// Build `AppState` over a real `beacon.toml` in a tempdir, as
/// `api_writes_reload_targets.rs` does. The tempdir is returned so it lives
/// as long as the test.
fn state() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, CONFIG).unwrap();

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory: MetricFactory =
        beacon_core::testing::scripted_metric_factory(beacon_core::domain::Outcome::Up {
            status: 200,
        });
    let state = AppState {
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
    };
    (dir, state)
}

async fn get(path: &str, state: AppState) -> (u16, String) {
    let (status, _, body) = get_with_type(path, state).await;
    (status, body)
}

/// Like `get`, also returning the response's content-type, if any.
async fn get_with_type(path: &str, state: AppState) -> (u16, Option<String>, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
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
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        content_type,
        String::from_utf8(bytes.to_vec()).unwrap(),
    )
}

#[tokio::test]
async fn a_target_reads_back_as_configured_with_its_url_redacted() {
    let (_dir, state) = state();

    let (code, body) = get("/api/targets/secret/config", state).await;
    assert_eq!(code, 200, "body: {body}");
    let view: serde_json::Value = serde_json::from_str(&body).unwrap();

    assert_eq!(view["name"], "secret");
    assert_eq!(view["url"], "https://example.com/health");
    assert_eq!(view["url_redacted"], true);
    assert_eq!(view["timeout"], "5s");
    assert_eq!(view["failure_threshold"], 4);
    for absent in [
        "interval",
        "connect_timeout",
        "degraded_above",
        "expect_status",
        "recovery_threshold",
        "degraded_threshold",
        "alert_cooldown",
    ] {
        assert!(
            view.get(absent).is_some_and(serde_json::Value::is_null),
            "{absent} is present and null when not configured: {view}"
        );
    }
    assert_eq!(
        view["settings"],
        serde_json::json!({"web-vitals": {"tls": {"warn_days": 20}}})
    );

    for secret in ["user", "pass", "key=abc"] {
        assert!(!body.contains(secret), "body leaks {secret:?}: {body}");
    }
}

#[tokio::test]
async fn a_url_with_nothing_to_hide_is_not_flagged() {
    let (_dir, state) = state();

    let (code, body) = get("/api/targets/plain/config", state).await;
    assert_eq!(code, 200, "body: {body}");
    let view: serde_json::Value = serde_json::from_str(&body).unwrap();

    assert_eq!(view["url"], "https://example.com/");
    assert_eq!(view["url_redacted"], false);
    assert_eq!(view["settings"], serde_json::json!({}));
}

/// The parser only normalises `https://example.com` (it gains its `/`), so
/// nothing was hidden and the form must not warn that it was.
#[tokio::test]
async fn a_url_the_parser_only_normalises_is_not_flagged() {
    let (_dir, state) = state();

    let (code, body) = get("/api/targets/bare/config", state).await;
    assert_eq!(code, 200, "body: {body}");
    let view: serde_json::Value = serde_json::from_str(&body).unwrap();

    assert_eq!(view["url"], "https://example.com/");
    assert_eq!(view["url_redacted"], false, "body: {body}");
}

#[tokio::test]
async fn an_unparseable_url_is_never_echoed() {
    let (_dir, state) = state();

    let (code, body) = get("/api/targets/broken/config", state).await;
    assert_eq!(code, 200, "body: {body}");
    let view: serde_json::Value = serde_json::from_str(&body).unwrap();

    assert_eq!(view["url"], "https://…");
    assert_eq!(view["url_redacted"], true);
    for secret in ["user", "pass", "key=abc", "exa mple"] {
        assert!(!body.contains(secret), "body leaks {secret:?}: {body}");
    }
}

#[tokio::test]
async fn an_unknown_target_is_404() {
    let (_dir, state) = state();

    let (code, content_type, body) = get_with_type("/api/targets/nope/config", state).await;
    assert_eq!(code, 404, "body: {body}");
    assert_eq!(
        content_type.as_deref(),
        Some("application/json"),
        "body: {body}"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({"error": "not found"}),
        "the unknown-target 404 is the API's JSON 404"
    );
}
