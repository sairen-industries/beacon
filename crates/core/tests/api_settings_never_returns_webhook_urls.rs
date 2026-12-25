//! Webhook URLs frequently carry tokens in the path. They are write-only: the
//! API confirms one is configured and names the host, never the full URL.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const WITH_WEBHOOK: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"

[[notifier.webhook]]
url = "https://hooks.example.com/services/T00/B00/XXXXSECRETTOKENXXXX"
"#;

#[tokio::test]
async fn the_settings_response_never_contains_the_webhook_url() {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, WITH_WEBHOOK).unwrap();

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

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8(bytes.to_vec()).unwrap();

    assert!(
        !body.contains("XXXXSECRETTOKENXXXX"),
        "webhook token leaked: {body}"
    );
    assert!(!body.contains("/services/"), "webhook path leaked: {body}");
    assert!(
        body.contains("hooks.example.com"),
        "host should be shown so the user knows which one"
    );
    assert!(body.contains("true"), "configured flag should be set");
}

#[tokio::test]
async fn every_configurable_default_appears_in_the_response() {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, WITH_WEBHOOK).unwrap();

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

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8(bytes.to_vec()).unwrap();

    // A GUI cannot offer a setting the API does not report, so the view must
    // stay in step with DefaultsSection.
    for field in [
        "interval",
        "timeout",
        "connect_timeout",
        "failure_threshold",
        "recovery_threshold",
        "degraded_threshold",
        "alert_cooldown",
    ] {
        assert!(body.contains(field), "missing default `{field}` in: {body}");
    }
}

fn state_for(path: std::path::PathBuf) -> AppState {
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

async fn put(path: &str, body: &str, state: AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router(state)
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

async fn get(path: &str, state: AppState) -> (u16, String) {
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
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

const DEFAULTS_ONLY_BODY: &str = r#"{
    "interval": "45s",
    "timeout": "12s",
    "connect_timeout": "6s",
    "failure_threshold": 4,
    "recovery_threshold": 3,
    "degraded_threshold": 3,
    "alert_cooldown": "20m"
}"#;

/// CRITICAL 2: a PUT that changes defaults must not touch the webhook.
#[tokio::test]
async fn a_put_updating_defaults_leaves_the_webhook_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, WITH_WEBHOOK).unwrap();

    let (code, body) = put("/api/settings", DEFAULTS_ONLY_BODY, state_for(path.clone())).await;
    assert_eq!(code, 200, "settings update should succeed: {body}");

    let config = beacon_core::config::Config::load(&path).unwrap();
    assert_eq!(config.defaults.interval, std::time::Duration::from_secs(45));
    assert_eq!(
        config.notifier.webhook.len(),
        1,
        "webhook must survive a defaults-only PUT"
    );
    assert_eq!(
        config.notifier.webhook[0].url,
        "https://hooks.example.com/services/T00/B00/XXXXSECRETTOKENXXXX",
        "webhook URL must be unchanged"
    );
}

/// CRITICAL 2: a PUT with a new webhook URL replaces it, and it is still
/// never echoed back by a subsequent GET.
#[tokio::test]
async fn a_put_with_a_new_webhook_replaces_it_and_get_still_omits_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, WITH_WEBHOOK).unwrap();

    let body_with_webhook = r#"{
        "interval": "30s",
        "timeout": "10s",
        "connect_timeout": "5s",
        "failure_threshold": 3,
        "recovery_threshold": 2,
        "degraded_threshold": 2,
        "alert_cooldown": "15m",
        "webhook_url": "https://new.example.com/hooks/NEWSECRET"
    }"#;

    let (code, body) = put("/api/settings", body_with_webhook, state_for(path.clone())).await;
    assert_eq!(code, 200, "settings update should succeed: {body}");

    let config = beacon_core::config::Config::load(&path).unwrap();
    assert_eq!(config.notifier.webhook.len(), 1);
    assert_eq!(
        config.notifier.webhook[0].url,
        "https://new.example.com/hooks/NEWSECRET"
    );

    let (code, get_body) = get("/api/settings", state_for(path)).await;
    assert_eq!(code, 200);
    assert!(
        !get_body.contains("NEWSECRET"),
        "new webhook url leaked on GET: {get_body}"
    );
    assert!(
        !get_body.contains("XXXXSECRETTOKENXXXX"),
        "old webhook url leaked on GET: {get_body}"
    );
}

/// CRITICAL 2: a PUT with no webhook field leaves the existing webhook in
/// place -- omission must not be interpreted as "delete."
#[tokio::test]
async fn a_put_with_no_webhook_field_leaves_the_existing_webhook_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, WITH_WEBHOOK).unwrap();

    let (code, body) = put("/api/settings", DEFAULTS_ONLY_BODY, state_for(path.clone())).await;
    assert_eq!(code, 200, "{body}");

    let config = beacon_core::config::Config::load(&path).unwrap();
    assert_eq!(
        config.notifier.webhook.len(),
        1,
        "webhook must not be deleted by omission"
    );
    assert_eq!(
        config.notifier.webhook[0].url,
        "https://hooks.example.com/services/T00/B00/XXXXSECRETTOKENXXXX"
    );
}

/// CRITICAL 2: the written config must still load cleanly through
/// `Config::load` -- a settings write must never corrupt the file.
#[tokio::test]
async fn the_written_config_still_loads_with_no_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, WITH_WEBHOOK).unwrap();

    let body_with_webhook = r#"{
        "interval": "1m",
        "timeout": "20s",
        "connect_timeout": "8s",
        "failure_threshold": 6,
        "recovery_threshold": 5,
        "degraded_threshold": 4,
        "alert_cooldown": "30m",
        "webhook_url": "https://another.example.com/hook"
    }"#;

    let (code, body) = put("/api/settings", body_with_webhook, state_for(path.clone())).await;
    assert_eq!(code, 200, "{body}");

    // Must load without error, and the pre-existing target must survive too.
    let config = beacon_core::config::Config::load(&path).unwrap();
    assert_eq!(config.target.len(), 1);
    assert_eq!(config.target[0].name, "api");
    let (targets, errors) = config.into_targets();
    assert!(
        errors.is_empty(),
        "written config should validate cleanly: {errors:?}"
    );
    assert_eq!(targets.len(), 1);
}

/// The Settings page no longer shows the target-wide interval (no ticker
/// reads it), so its PUT omits `interval`: absent keeps the configured
/// `[defaults] interval`, and a file that sets none gains none.
#[tokio::test]
async fn settings_put_without_interval_keeps_it() {
    const NO_INTERVAL_BODY: &str = r#"{
        "timeout": "12s",
        "connect_timeout": "6s",
        "failure_threshold": 4,
        "recovery_threshold": 3,
        "degraded_threshold": 3,
        "alert_cooldown": "20m"
    }"#;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(
        &path,
        format!("{WITH_WEBHOOK}\n[defaults]\ninterval = \"45s\"\n"),
    )
    .unwrap();

    let (code, body) = put("/api/settings", NO_INTERVAL_BODY, state_for(path.clone())).await;
    assert_eq!(code, 200, "a PUT without interval is refused: {body}");
    let config = beacon_core::config::Config::load(&path).unwrap();
    assert_eq!(config.defaults.interval, std::time::Duration::from_secs(45));
    assert_eq!(config.defaults.timeout, std::time::Duration::from_secs(12));

    // A file with no `[defaults] interval` gains none.
    let path = dir.path().join("unset.toml");
    std::fs::write(&path, WITH_WEBHOOK).unwrap();
    let (code, body) = put("/api/settings", NO_INTERVAL_BODY, state_for(path.clone())).await;
    assert_eq!(code, 200, "a PUT without interval is refused: {body}");
    let text = std::fs::read_to_string(&path).unwrap();
    let doc: toml::Table = toml::from_str(&text).unwrap();
    assert!(
        doc["defaults"].get("interval").is_none(),
        "an interval was written: {text}"
    );
    assert_eq!(
        beacon_core::config::Config::load(&path)
            .unwrap()
            .defaults
            .failure_threshold,
        4
    );
}
