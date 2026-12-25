//! The targets API creates, edits and shows host targets as well as URL
//! targets.
//!
//! Rationale: the GUI adds and edits targets only through this API, so a
//! host target the config file accepts must be one the API can create,
//! switch to and from, and show. The edit form never sees a URL target's
//! configured URL (the config view redacts it), so no edit may write a URL
//! the operator did not type: switching a URL target to a host drops the
//! URL, and only a typed URL switches it back.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::{Config, TargetSection};
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use serde_json::Value;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

/// A URL target whose URL the config view redacts, and a host target.
const CONFIG: &str = r#"[store]
path = "/tmp/beacon-host-targets.db"

[[target]]
name = "web"
url = "https://user:pass@example.com/health?key=abc"

[[target]]
name = "db"
host = "db.internal"
port = 5432
"#;

/// `AppState` over a real `beacon.toml` in a tempdir, as
/// `api_writes_reload_targets.rs` builds it. The tempdir is returned so it
/// lives as long as the test.
fn state() -> (tempfile::TempDir, AppState) {
    state_with(CONFIG)
}

/// As [`state`], over `config` instead of [`CONFIG`].
fn state_with(config: &str) -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, config).unwrap();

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

async fn post(body: &str, state: &AppState) -> (u16, String) {
    send("POST", "/api/targets", Some(body), state.clone()).await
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

fn file_text(state: &AppState) -> String {
    std::fs::read_to_string(&state.config_path).unwrap()
}

#[tokio::test]
async fn creating_a_host_target_writes_it_and_serves_it() {
    let (_dir, state) = state();

    let (code, body) = post(
        r#"{"name":"cache","host":"cache.internal","port":6379}"#,
        &state,
    )
    .await;

    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "cache");
    assert_eq!(section.host.as_deref(), Some("cache.internal"));
    assert_eq!(section.port, Some(6379));
    assert_eq!(section.url, None, "a host target has no url key");

    let (code, body) = send("GET", "/api/targets", None, state.clone()).await;
    assert_eq!(code, 200, "body: {body}");
    let listed: Vec<Value> = serde_json::from_str(&body).unwrap();
    let cache = listed
        .iter()
        .find(|t| t["name"] == "cache")
        .unwrap_or_else(|| panic!("cache not listed: {body}"));
    assert_eq!(cache["address"], "cache.internal:6379");
    assert_eq!(cache["kind"], "host");

    let view = config_view("cache", &state).await;
    assert_eq!(view["kind"], "host");
    assert_eq!(view["host"], "cache.internal");
    assert_eq!(view["port"], 6379);
    assert_eq!(view["url"], "");
    assert_eq!(view["url_redacted"], false);
}

#[tokio::test]
async fn create_rejects_both_neither_and_port_without_host() {
    let (_dir, state) = state();
    let before = file_text(&state);

    for (body, message) in [
        (
            r#"{"name":"x","url":"https://x.example.com/","host":"x.internal"}"#,
            "give a url, a host or heartbeat, not more than one",
        ),
        (r#"{"name":"x"}"#, "give a url, a host or heartbeat"),
        (
            r#"{"name":"x","url":"https://x.example.com/","port":443}"#,
            "port applies to a host",
        ),
    ] {
        let (code, response) = post(body, &state).await;
        assert_eq!(code, 400, "{body} -> {response}");
        assert!(
            response.contains(message),
            "{body} -> {response}, expected {message:?}"
        );
        assert_eq!(file_text(&state), before, "{body} changed the file");
    }
}

#[tokio::test]
async fn create_rejects_a_port_in_host() {
    let (_dir, state) = state();
    let before = file_text(&state);

    let (code, body) = post(r#"{"name":"x","host":"x.internal:5432"}"#, &state).await;

    assert_eq!(code, 400, "body: {body}");
    assert!(body.contains("port = …"), "body: {body}");
    assert_eq!(
        file_text(&state),
        before,
        "a rejected write changed the file"
    );
}

#[tokio::test]
async fn editing_switches_url_to_host_and_back() {
    let (_dir, state) = state();

    let (code, body) = put(
        "web",
        r#"{"name":"web","host":"web.internal","port":8443}"#,
        &state,
    )
    .await;
    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "web");
    assert_eq!(section.host.as_deref(), Some("web.internal"));
    assert_eq!(section.port, Some(8443));
    assert_eq!(section.url, None, "the url stayed beside the host");
    let view = config_view("web", &state).await;
    assert_eq!(view["kind"], "host");
    assert_eq!(view["host"], "web.internal");
    assert_eq!(view["port"], 8443);

    let (code, body) = put(
        "web",
        r#"{"name":"web","url":"https://web.example.com/health"}"#,
        &state,
    )
    .await;
    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "web");
    assert_eq!(
        section.url.as_deref(),
        Some("https://web.example.com/health")
    );
    assert_eq!(section.host, None, "the host stayed beside the url");
    assert_eq!(section.port, None, "the port stayed beside the url");
    let view = config_view("web", &state).await;
    assert_eq!(view["kind"], "url");
    assert_eq!(view["url"], "https://web.example.com/health");
    assert_eq!(view["host"], Value::Null);
    assert_eq!(view["port"], Value::Null);
}

/// Review Focus 3: the form cannot send back a redacted URL, so a host
/// target edited with neither `url` nor `host` stays a host. The URL it
/// had before it was switched is never written back.
#[tokio::test]
async fn switching_back_to_url_requires_a_url() {
    let (_dir, state) = state();

    let (code, body) = put("web", r#"{"name":"web","host":"web.internal"}"#, &state).await;
    assert_eq!(code, 200, "body: {body}");

    let (code, body) = put("web", r#"{"name":"web","timeout":"7s"}"#, &state).await;
    assert_eq!(code, 200, "body: {body}");

    let section = on_disk(&state, "web");
    assert_eq!(section.host.as_deref(), Some("web.internal"));
    assert_eq!(section.url, None, "a url came back without being typed");
    assert_eq!(section.timeout, Some(std::time::Duration::from_secs(7)));
    assert!(
        !file_text(&state).contains("user:pass"),
        "the old url was written back"
    );
    let view = config_view("web", &state).await;
    assert_eq!(view["kind"], "host");
    assert_eq!(view["url"], "");
    assert_eq!(view["url_redacted"], false);

    // A hand-written host target edited the same way also stays a host.
    let (code, body) = put("db", r#"{"name":"db"}"#, &state).await;
    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "db");
    assert_eq!(section.host.as_deref(), Some("db.internal"));
    assert_eq!(section.port, Some(5432));
    assert_eq!(section.url, None);
}

#[tokio::test]
async fn editing_a_host_targets_port_alone_keeps_its_host() {
    let (_dir, state) = state();

    let (code, body) = put("db", r#"{"name":"db","port":6432}"#, &state).await;

    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "db");
    assert_eq!(section.host.as_deref(), Some("db.internal"));
    assert_eq!(section.port, Some(6432));
    assert_eq!(section.url, None);
    let view = config_view("db", &state).await;
    assert_eq!(view["kind"], "host");
    assert_eq!(view["port"], 6432);
}

/// A URL target hand-edited to carry a stray `port` (and `host`): the
/// daemon skips it as invalid, and the form shows it as a website.
const STRAY: &str = r#"[store]
path = "/tmp/beacon-host-targets.db"

[[target]]
name = "web"
url = "https://example.com/health"
port = 8080
"#;

#[tokio::test]
async fn a_url_targets_view_shows_no_host_or_port_even_when_the_file_has_them() {
    let (_dir, state) = state_with(STRAY);

    let view = config_view("web", &state).await;

    assert_eq!(view["kind"], "url");
    assert!(view["host"].is_null(), "{view}");
    assert!(view["port"].is_null(), "a url carries its own port: {view}");
}

#[tokio::test]
async fn saving_a_url_target_untouched_drops_a_stray_port() {
    let (_dir, state) = state_with(STRAY);

    // The Website form sends no url (it is kept) and no host or port.
    let (code, body) = put("web", r#"{"name":"web","timeout":"7s"}"#, &state).await;

    assert_eq!(code, 200, "the form has no field to clear the port: {body}");
    let section = on_disk(&state, "web");
    assert_eq!(section.url.as_deref(), Some("https://example.com/health"));
    assert_eq!(section.port, None);
    assert_eq!(section.host, None);
}
