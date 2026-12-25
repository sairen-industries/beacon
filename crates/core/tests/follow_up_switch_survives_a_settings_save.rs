//! A notifier's `follow_ups` switch lives only in `beacon.toml`: the
//! settings screen neither shows nor sends it. So a GUI save of the webhook
//! URL or of the email section must keep the switch the operator wrote, and
//! the notifiers rebuilt by that save must still take follow-ups.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const BASE: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"
"#;

const WEBHOOK_WITH_FOLLOW_UPS: &str = r#"
[[notifier.webhook]]
url = "http://127.0.0.1:9/old-hook"
follow_ups = true
"#;

const EMAIL_WITH_FOLLOW_UPS: &str = r#"
[notifier.email]
host = "127.0.0.1"
port = 2525
security = "none"
from = "beacon@example.com"
to = ["oncall@example.com"]
follow_ups = true
"#;

/// The seven defaults every settings `PUT` carries, with `extra` (a JSON
/// fragment starting with a comma) appended.
fn body(extra: &str) -> String {
    format!(
        r#"{{
            "interval": "30s",
            "timeout": "10s",
            "connect_timeout": "5s",
            "failure_threshold": 3,
            "recovery_threshold": 2,
            "degraded_threshold": 2,
            "alert_cooldown": "15m"{extra}
        }}"#
    )
}

fn config_file(contents: &str) -> (PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, contents).unwrap();
    (path, dir)
}

fn state_for(path: &Path) -> AppState {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory: MetricFactory =
        beacon_core::testing::scripted_metric_factory(beacon_core::domain::Outcome::Up {
            status: 200,
        });
    AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![])),
        token: None,
        writer: Arc::new(ConfigWriter::new(path.to_path_buf())),
        supervisor: Arc::new(Supervisor::new(
            store,
            vec![],
            factory,
            CancellationToken::new(),
        )),
        config_path: path.to_path_buf(),
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    }
}

async fn put(body: &str, state: AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri("/api/settings")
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

/// `(name, follow_ups)` of every notifier alerting uses after the save.
fn switches(state: &AppState) -> Vec<(String, bool)> {
    state
        .supervisor
        .notifiers()
        .snapshot()
        .iter()
        .map(|n| (n.name().to_string(), n.follow_ups()))
        .collect()
}

#[tokio::test]
async fn a_gui_webhook_save_keeps_follow_ups() {
    let (path, _dir) = config_file(&format!("{BASE}{WEBHOOK_WITH_FOLLOW_UPS}"));
    let state = state_for(&path);

    let (code, response) = put(
        &body(r#", "webhook_url": "http://127.0.0.1:9/new-hook""#),
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "{response}");

    let file = std::fs::read_to_string(&path).unwrap();
    assert!(file.contains("new-hook"), "the save took effect: {file}");
    assert!(file.contains("follow_ups = true"), "{file}");
    assert_eq!(switches(&state), vec![("webhook".to_string(), true)]);
}

#[tokio::test]
async fn a_gui_email_save_keeps_follow_ups() {
    let (path, _dir) = config_file(&format!("{BASE}{EMAIL_WITH_FOLLOW_UPS}"));
    let state = state_for(&path);

    let (code, response) = put(
        &body(
            r#", "email": {
                "host": "127.0.0.1",
                "port": 2626,
                "security": "none",
                "from": "beacon@example.com",
                "to": ["ops@example.com"]
            }"#,
        ),
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "{response}");

    let file = std::fs::read_to_string(&path).unwrap();
    assert!(
        file.contains("ops@example.com"),
        "the save took effect: {file}"
    );
    assert!(file.contains("follow_ups = true"), "{file}");
    assert_eq!(switches(&state), vec![("email".to_string(), true)]);
}

#[tokio::test]
async fn settings_put_omitting_connect_timeout_and_toggling_webhook_follow_ups() {
    let (path, _dir) = config_file(BASE);
    let state = state_for(&path);

    // Omitting `connect_timeout` succeeds and does not write a dead key under [defaults],
    // while `webhook_follow_ups: true` configures `follow_ups = true` on the webhook.
    let payload = r#"{
        "timeout": "10s",
        "failure_threshold": 3,
        "recovery_threshold": 2,
        "degraded_threshold": 2,
        "alert_cooldown": "15m",
        "webhook_url": "http://127.0.0.1:9/hook",
        "webhook_follow_ups": true
    }"#;
    let (code, response) = put(payload, state.clone()).await;
    assert_eq!(code, 200, "{response}");

    let file = std::fs::read_to_string(&path).unwrap();
    assert!(
        !file.contains("connect_timeout"),
        "should not write dead key: {file}"
    );
    assert!(file.contains("follow_ups = true"), "{file}");
    assert_eq!(switches(&state), vec![("webhook".to_string(), true)]);

    // GET /api/settings reports `webhook_follow_ups: true`.
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let res = router(state.clone())
        .oneshot(
            axum::http::Request::builder()
                .method("GET")
                .uri("/api/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["webhook_follow_ups"], true);
}
