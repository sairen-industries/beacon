//! A target PUT's `null` removes a core setting or a port; absent keeps it.
//!
//! Rationale: the edit form shows a target's own overrides with the real
//! default as the placeholder, and a field the operator empties must go
//! back to that default. The only way to say so is `null`, which removes
//! the key from `beacon.toml`. An absent field must still mean "leave it
//! alone", so a form that did not load a value can never wipe a threshold
//! that decides when the customer is paged.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::{Config, TargetSection};
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use serde_json::Value;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

/// A host target that overrides every core tuning key and sets a port, and
/// a URL target that overrides none.
const CONFIG: &str = r#"[store]
path = "/tmp/beacon-null-removes.db"

[[target]]
name = "db"
host = "db.internal"
port = 5432
timeout = "7s"
failure_threshold = 5
recovery_threshold = 4
degraded_threshold = 6
alert_cooldown = "2h"

[[target]]
name = "web"
url = "https://web.example.com/health"
"#;

/// The five core tuning keys a PUT can now remove with `null`.
const CORE_KEYS: [&str; 5] = [
    "timeout",
    "failure_threshold",
    "recovery_threshold",
    "degraded_threshold",
    "alert_cooldown",
];

/// `AppState` over a real `beacon.toml` in a tempdir, as
/// `api_host_targets.rs` builds it. The tempdir is returned so it lives as
/// long as the test.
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

async fn send(method: &str, path: &str, body: Option<&str>, state: AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let mut req = axum::http::Request::builder().method(method).uri(path);
    let body = match body {
        Some(body) => {
            req = req.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let res = router(state)
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn put(id: &str, body: &str, state: &AppState) -> (u16, String) {
    send(
        "PUT",
        &format!("/api/targets/{id}"),
        Some(body),
        state.clone(),
    )
    .await
}

/// `GET /api/targets/{id}/config` as JSON.
async fn config_view(id: &str, state: &AppState) -> Value {
    let (code, body) = send(
        "GET",
        &format!("/api/targets/{id}/config"),
        None,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "config view: {body}");
    serde_json::from_str(&body).unwrap()
}

/// The `[[target]]` named `name` as it is on disk now.
fn on_disk(state: &AppState, name: &str) -> TargetSection {
    Config::load(&state.config_path)
        .unwrap()
        .target
        .into_iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no target {name} on disk"))
}

/// The keys of the `[[target]]` named `name`, as written in the file.
fn keys_on_disk(state: &AppState, name: &str) -> Vec<String> {
    let text = std::fs::read_to_string(&state.config_path).unwrap();
    let doc: toml::Table = toml::from_str(&text).unwrap();
    let targets = doc["target"].as_array().expect("[[target]] array");
    let table = targets
        .iter()
        .filter_map(toml::Value::as_table)
        .find(|t| t.get("name").and_then(toml::Value::as_str) == Some(name))
        .unwrap_or_else(|| panic!("no target {name} in the file"));
    table.keys().cloned().collect()
}

#[tokio::test]
async fn null_removes_each_core_setting_from_the_file() {
    let (_dir, state) = state();

    let (code, body) = put(
        "db",
        r#"{"name":"db","timeout":null,"failure_threshold":null,"recovery_threshold":null,
            "degraded_threshold":null,"alert_cooldown":null}"#,
        &state,
    )
    .await;

    assert_eq!(code, 200, "body: {body}");
    let keys = keys_on_disk(&state, "db");
    for key in CORE_KEYS {
        assert!(
            !keys.contains(&key.to_string()),
            "`{key}` is still in the file: {keys:?}"
        );
    }
    let view = config_view("db", &state).await;
    for key in CORE_KEYS {
        assert!(view[key].is_null(), "`{key}` still reported: {view}");
    }
    // The address is untouched.
    let section = on_disk(&state, "db");
    assert_eq!(section.host.as_deref(), Some("db.internal"));
    assert_eq!(section.port, Some(5432));
}

#[tokio::test]
async fn absent_keeps_each_core_setting() {
    let (_dir, state) = state();

    let (code, body) = put("db", r#"{"name":"db"}"#, &state).await;

    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "db");
    assert_eq!(section.timeout, Some(Duration::from_secs(7)));
    assert_eq!(section.failure_threshold, Some(5));
    assert_eq!(section.recovery_threshold, Some(4));
    assert_eq!(section.degraded_threshold, Some(6));
    assert_eq!(section.alert_cooldown, Some(Duration::from_secs(7200)));
    assert_eq!(section.port, Some(5432));
}

#[tokio::test]
async fn null_removes_the_port() {
    let (_dir, state) = state();

    // Beside a host.
    let (code, body) = put(
        "db",
        r#"{"name":"db","host":"db.internal","port":null}"#,
        &state,
    )
    .await;
    assert_eq!(code, 200, "body: {body}");
    assert!(
        !keys_on_disk(&state, "db").contains(&"port".to_string()),
        "port is still in the file"
    );
    let section = on_disk(&state, "db");
    assert_eq!(section.host.as_deref(), Some("db.internal"));
    assert_eq!(section.port, None);

    // With no address sent, on a host target that has a port again.
    let (code, body) = put("db", r#"{"name":"db","port":6432}"#, &state).await;
    assert_eq!(code, 200, "body: {body}");
    assert_eq!(on_disk(&state, "db").port, Some(6432));
    let (code, body) = put("db", r#"{"name":"db","port":null}"#, &state).await;
    assert_eq!(code, 200, "body: {body}");
    assert!(
        !keys_on_disk(&state, "db").contains(&"port".to_string()),
        "a null port with no address sent kept the port"
    );
    let section = on_disk(&state, "db");
    assert_eq!(section.host.as_deref(), Some("db.internal"));
    assert_eq!(section.port, None);
    assert!(config_view("db", &state).await["port"].is_null());
}

#[tokio::test]
async fn an_absent_port_keeps_the_port() {
    let (_dir, state) = state();

    let (code, body) = put("db", r#"{"name":"db","host":"db.internal"}"#, &state).await;

    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "db");
    assert_eq!(section.host.as_deref(), Some("db.internal"));
    assert_eq!(section.port, Some(5432), "the host edit dropped the port");
    assert_eq!(config_view("db", &state).await["port"], 5432);
}

#[tokio::test]
async fn null_is_a_noop_for_an_unset_key() {
    let (_dir, state) = state();
    let before = keys_on_disk(&state, "web");

    let (code, body) = put(
        "web",
        r#"{"name":"web","timeout":null,"failure_threshold":null,"recovery_threshold":null,
            "degraded_threshold":null,"alert_cooldown":null,"port":null}"#,
        &state,
    )
    .await;

    assert_eq!(code, 200, "a null for an unset key is refused: {body}");
    assert_eq!(keys_on_disk(&state, "web"), before);
    let section = on_disk(&state, "web");
    assert_eq!(
        section.url.as_deref(),
        Some("https://web.example.com/health")
    );
    assert_eq!(section.port, None);
    assert_eq!(section.host, None);

    // A null port beside a url is accepted and ignored; a number is not.
    let (code, body) = put(
        "web",
        r#"{"name":"web","url":"https://web.example.com/health","port":null}"#,
        &state,
    )
    .await;
    assert_eq!(code, 200, "a null port beside a url is refused: {body}");
    assert_eq!(on_disk(&state, "web").port, None);
    let (code, body) = put(
        "web",
        r#"{"name":"web","url":"https://web.example.com/health","port":443}"#,
        &state,
    )
    .await;
    assert_eq!(code, 400, "a port beside a url is accepted: {body}");
}
