//! Editing a target never loses its credentials, and a setting can be removed.
//!
//! Rationale: the edit form never sees the configured URL (the config view
//! redacts it), so it omits `url` unless the operator types a new one. An
//! omitted `url` must therefore keep the configured one, credentials, query
//! and all, including across a rename. And a setting the form clears is sent
//! as JSON `null`, which must remove that key from `beacon.toml` rather than
//! be rejected or carried forward.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::{Config, TargetSection};
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const CONFIG: &str = r#"[store]
path = "/tmp/beacon-edit.db"

[[target]]
name = "secret"
url = "https://user:pass@example.com/health?key=abc"

[target.settings.web-vitals.tls]
warn_days = 20
critical_days = 5
"#;

const SECRET_URL: &str = "https://user:pass@example.com/health?key=abc";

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

async fn send(method: &str, path: &str, body: &str, state: AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .method(method)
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

async fn put(path: &str, body: &str, state: AppState) -> (u16, String) {
    send("PUT", path, body, state).await
}

/// Every `[[target]]` in `beacon.toml` as it is on disk now.
fn targets_on_disk(state: &AppState) -> Vec<TargetSection> {
    Config::load(&state.config_path).unwrap().target
}

fn only_target(state: &AppState) -> TargetSection {
    let targets = targets_on_disk(state);
    assert_eq!(targets.len(), 1, "expected exactly one target: {targets:?}");
    targets.into_iter().next().unwrap()
}

/// The TOML table `[target.settings.<plugin>.<metric>]`, if present.
fn metric_table(section: &TargetSection, plugin: &str, metric: &str) -> Option<toml::Table> {
    section
        .settings
        .get(plugin)
        .and_then(|m| m.get(metric))
        .map(|v| v.as_table().expect("metric settings are a table").clone())
}

fn tls_table(warn_days: Option<i64>, critical_days: Option<i64>) -> toml::Table {
    let mut table = toml::Table::new();
    if let Some(n) = warn_days {
        table.insert("warn_days".into(), toml::Value::Integer(n));
    }
    if let Some(n) = critical_days {
        table.insert("critical_days".into(), toml::Value::Integer(n));
    }
    table
}

#[tokio::test]
async fn an_omitted_url_keeps_credentials_and_query() {
    let (_dir, state) = state();

    let (code, body) = put(
        "/api/targets/secret",
        r#"{"name":"secret","timeout":"7s"}"#,
        state.clone(),
    )
    .await;

    assert_eq!(code, 200, "body: {body}");
    let target = only_target(&state);
    assert_eq!(target.name, "secret");
    assert_eq!(target.url.as_deref(), Some(SECRET_URL));
    assert_eq!(target.timeout, Some(Duration::from_secs(7)));
}

#[tokio::test]
async fn a_rename_with_the_url_omitted_keeps_the_old_url() {
    let (_dir, state) = state();

    let (code, body) = put(
        "/api/targets/secret",
        r#"{"name":"renamed"}"#,
        state.clone(),
    )
    .await;

    assert_eq!(code, 200, "body: {body}");
    let target = only_target(&state);
    assert_eq!(target.name, "renamed");
    assert_eq!(target.url.as_deref(), Some(SECRET_URL));
}

#[tokio::test]
async fn null_clears_a_key_and_prunes_empty_blocks() {
    let (_dir, state) = state();

    let (code, body) = put(
        "/api/targets/secret",
        r#"{"name":"secret","settings":{"web-vitals":{"tls":{"warn_days":null}}}}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "body: {body}");
    let target = only_target(&state);
    assert_eq!(
        metric_table(&target, "web-vitals", "tls"),
        Some(tls_table(None, Some(5)))
    );
    assert_eq!(target.url.as_deref(), Some(SECRET_URL));

    let (code, body) = put(
        "/api/targets/secret",
        r#"{"name":"secret","settings":{"web-vitals":{"tls":{"critical_days":null}}}}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "body: {body}");
    let target = only_target(&state);
    assert!(
        !target.settings.contains_key("web-vitals"),
        "empty plugin block left behind: {:?}",
        target.settings
    );
    let on_disk = std::fs::read_to_string(&state.config_path).unwrap();
    assert!(
        !on_disk.contains("web-vitals"),
        "empty settings block written to beacon.toml:\n{on_disk}"
    );
}

#[tokio::test]
async fn null_for_an_unset_key_is_a_no_op_and_omitted_keys_are_unchanged() {
    let (_dir, state) = state();

    let (code, body) = put(
        "/api/targets/secret",
        r#"{"name":"secret","settings":{"web-vitals":{"dns":{"expected_addresses":null}}}}"#,
        state.clone(),
    )
    .await;

    assert_eq!(code, 200, "body: {body}");
    let target = only_target(&state);
    assert_eq!(
        metric_table(&target, "web-vitals", "tls"),
        Some(tls_table(Some(20), Some(5)))
    );
    assert_eq!(
        metric_table(&target, "web-vitals", "dns"),
        None,
        "a null for an unset key created a dns block"
    );
    assert_eq!(target.url.as_deref(), Some(SECRET_URL));
}

#[tokio::test]
async fn an_omitted_url_on_an_unknown_target_is_a_400() {
    let (_dir, state) = state();
    let before = std::fs::read_to_string(&state.config_path).unwrap();

    let (code, body) = put("/api/targets/nope", r#"{"name":"nope"}"#, state.clone()).await;

    assert_eq!(code, 400, "body: {body}");
    assert!(
        body.contains("give a url, a host or heartbeat"),
        "body: {body}"
    );
    let after = std::fs::read_to_string(&state.config_path).unwrap();
    assert_eq!(before, after, "the file changed on a rejected write");
}

#[tokio::test]
async fn create_still_requires_a_url() {
    let (_dir, state) = state();
    let before = std::fs::read_to_string(&state.config_path).unwrap();

    let (code, body) = send("POST", "/api/targets", r#"{"name":"new"}"#, state.clone()).await;

    assert_eq!(code, 400, "body: {body}");
    assert!(
        body.contains("give a url, a host or heartbeat"),
        "body: {body}"
    );
    let after = std::fs::read_to_string(&state.config_path).unwrap();
    assert_eq!(before, after, "the file changed on a rejected write");
}
