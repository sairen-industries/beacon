//! The targets API creates, edits and shows heartbeat targets.
//!
//! Rationale: the GUI adds and edits targets only through this API, and
//! the operator cannot choose a heartbeat token through it: BEACON mints
//! one on `heartbeat: true`. The config view is the one API response that
//! carries the token, as the ping path the operator copies into the job.
//! Every cron job calls that path, so no edit short of a switch to a URL or
//! host may change or drop the token: a rename or a settings change keeps
//! it.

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

/// The token the config file gives `nightly backup`.
const TOKEN: &str = "q3M1x0y7Vb2dQeFhK9sTzA";

/// A URL target, a host target and a heartbeat target.
const CONFIG: &str = r#"[store]
path = "/tmp/beacon-heartbeat-targets.db"

[[target]]
name = "web"
url = "https://user:pass@example.com/health?key=abc"

[[target]]
name = "db"
host = "db.internal"
port = 5432

[[target]]
name = "nightly backup"
heartbeat = "q3M1x0y7Vb2dQeFhK9sTzA"
"#;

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

async fn post(body: &str, state: &AppState) -> (u16, String) {
    send("POST", "/api/targets", Some(body), state.clone()).await
}

async fn put(id: &str, body: &str, state: &AppState) -> (u16, String) {
    let id = id.replace(' ', "%20");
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
    let id = id.replace(' ', "%20");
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

/// The heartbeat token of the target named `name` on disk.
fn token_on_disk(state: &AppState, name: &str) -> String {
    on_disk(state, name)
        .heartbeat
        .unwrap_or_else(|| panic!("{name} has no heartbeat token on disk"))
}

fn file_text(state: &AppState) -> String {
    std::fs::read_to_string(&state.config_path).unwrap()
}

/// A minted token is 22 characters of unpadded base64url.
fn assert_minted(token: &str) {
    assert_eq!(token.len(), 22, "minted token length: {}", token.len());
    assert!(
        token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "a minted token is base64url"
    );
}

#[tokio::test]
async fn creating_a_heartbeat_mints_a_token_into_the_config() {
    let (_dir, state) = state();

    let (code, body) = post(r#"{"name":"weekly report","heartbeat":true}"#, &state).await;

    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "weekly report");
    assert_minted(&token_on_disk(&state, "weekly report"));
    assert_eq!(section.url, None, "a heartbeat target has no url key");
    assert_eq!(section.host, None, "a heartbeat target has no host key");
    assert_eq!(section.port, None, "a heartbeat target has no port key");

    let (code, body) = send("GET", "/api/targets", None, state.clone()).await;
    assert_eq!(code, 200, "body: {body}");
    let listed: Vec<Value> = serde_json::from_str(&body).unwrap();
    let weekly = listed
        .iter()
        .find(|t| t["name"] == "weekly report")
        .unwrap_or_else(|| panic!("weekly report not listed: {body}"));
    assert_eq!(weekly["address"], "heartbeat");
    assert_eq!(weekly["kind"], "heartbeat");
}

#[tokio::test]
async fn the_config_view_carries_the_ping_path() {
    let (_dir, state) = state();

    let view = config_view("nightly backup", &state).await;

    assert_eq!(view["kind"], "heartbeat");
    assert_eq!(view["ping_path"], format!("/ping/{TOKEN}"));
    assert_eq!(view["url"], "");
    assert_eq!(view["url_redacted"], false);
    assert_eq!(view["host"], Value::Null);
    assert_eq!(view["port"], Value::Null);

    // A URL and a host target have no ping path.
    assert_eq!(config_view("web", &state).await["ping_path"], Value::Null);
    assert_eq!(config_view("db", &state).await["ping_path"], Value::Null);

    // A created heartbeat's view carries the token BEACON minted.
    let (code, body) = post(r#"{"name":"weekly report","heartbeat":true}"#, &state).await;
    assert_eq!(code, 200, "body: {body}");
    let minted = token_on_disk(&state, "weekly report");
    let view = config_view("weekly report", &state).await;
    assert_eq!(view["ping_path"], format!("/ping/{minted}"));
}

#[tokio::test]
async fn create_rejects_heartbeat_beside_url_or_host() {
    let (_dir, state) = state();
    let before = file_text(&state);

    for (body, message) in [
        (
            r#"{"name":"x","url":"https://x.example.com/","heartbeat":true}"#,
            "give a url, a host or heartbeat, not more than one",
        ),
        (
            r#"{"name":"x","host":"x.internal","heartbeat":true}"#,
            "give a url, a host or heartbeat, not more than one",
        ),
        (
            r#"{"name":"x","url":"https://x.example.com/","host":"x.internal"}"#,
            "give a url, a host or heartbeat, not more than one",
        ),
        (
            r#"{"name":"x","heartbeat":true,"port":443}"#,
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
async fn create_rejects_none_of_the_three() {
    let (_dir, state) = state();
    let before = file_text(&state);

    for body in [
        r#"{"name":"x"}"#,
        // `heartbeat: false` counts as not given.
        r#"{"name":"x","heartbeat":false}"#,
        r#"{"name":"x","port":443}"#,
    ] {
        let (code, response) = post(body, &state).await;
        assert_eq!(code, 400, "{body} -> {response}");
        assert!(
            response.contains("give a url, a host or heartbeat"),
            "{body} -> {response}"
        );
        assert!(
            !response.contains("not more than one"),
            "{body} -> {response}"
        );
        assert_eq!(file_text(&state), before, "{body} changed the file");
    }
}

/// Review Focus 4: every cron job calls the token's URL, so a rename or a
/// settings edit must keep the token (and with it the check-ins, which
/// are keyed by its hash).
#[tokio::test]
async fn renaming_a_heartbeat_target_keeps_its_token() {
    let (_dir, state) = state();

    let (code, body) = put("nightly backup", r#"{"name":"new name"}"#, &state).await;
    assert_eq!(code, 200, "body: {body}");
    assert_eq!(token_on_disk(&state, "new name"), TOKEN);
    let section = on_disk(&state, "new name");
    assert_eq!(section.url, None);
    assert_eq!(section.host, None);

    let (code, body) = put(
        "new name",
        r#"{"name":"new name","failure_threshold":3,"settings":{"heartbeat":{"checkin":{"period":"1d","grace":"1h"}}}}"#,
        &state,
    )
    .await;
    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "new name");
    assert_eq!(section.heartbeat.as_deref(), Some(TOKEN));
    assert_eq!(section.failure_threshold, Some(3));
    assert!(
        section.settings.contains_key("heartbeat"),
        "the settings change was not written"
    );

    // `heartbeat: true` on a heartbeat target keeps its token too.
    let (code, body) = put(
        "new name",
        r#"{"name":"new name","heartbeat":true}"#,
        &state,
    )
    .await;
    assert_eq!(code, 200, "body: {body}");
    assert_eq!(token_on_disk(&state, "new name"), TOKEN);

    let view = config_view("new name", &state).await;
    assert_eq!(view["ping_path"], format!("/ping/{TOKEN}"));
}

#[tokio::test]
async fn switching_a_url_target_to_a_heartbeat_mints_and_back_removes_it() {
    let (_dir, state) = state();

    let (code, body) = put("web", r#"{"name":"web","heartbeat":true}"#, &state).await;
    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "web");
    assert_minted(&token_on_disk(&state, "web"));
    assert_eq!(section.url, None, "the url stayed beside the heartbeat");
    assert!(
        !file_text(&state).contains("user:pass"),
        "the old url is still in the file"
    );
    assert_eq!(config_view("web", &state).await["kind"], "heartbeat");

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
    assert_eq!(section.heartbeat, None, "the token stayed beside the url");
    let view = config_view("web", &state).await;
    assert_eq!(view["kind"], "url");
    assert_eq!(view["ping_path"], Value::Null);

    // A host target switches the same way, dropping its host and port.
    let (code, body) = put("db", r#"{"name":"db","heartbeat":true}"#, &state).await;
    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "db");
    assert_minted(&token_on_disk(&state, "db"));
    assert_eq!(section.host, None, "the host stayed beside the heartbeat");
    assert_eq!(section.port, None, "the port stayed beside the heartbeat");

    let (code, body) = put("db", r#"{"name":"db","host":"db.internal"}"#, &state).await;
    assert_eq!(code, 200, "body: {body}");
    let section = on_disk(&state, "db");
    assert_eq!(section.host.as_deref(), Some("db.internal"));
    assert_eq!(section.heartbeat, None, "the token stayed beside the host");
}

#[tokio::test]
async fn two_creates_get_different_tokens() {
    let (_dir, state) = state();

    for name in ["first job", "second job"] {
        let (code, body) = post(&format!(r#"{{"name":"{name}","heartbeat":true}}"#), &state).await;
        assert_eq!(code, 200, "{name}: {body}");
    }

    let first = token_on_disk(&state, "first job");
    let second = token_on_disk(&state, "second job");
    assert_minted(&first);
    assert_minted(&second);
    assert_ne!(first, second, "two creates got the same token");
    assert_ne!(first, TOKEN);
    assert_ne!(second, TOKEN);
}

/// The token rule: a token never appears in `Debug` output. The config
/// view is the one API type that carries it, so its `Debug` hides the
/// ping path's token and still says there is one.
#[test]
fn the_config_view_debug_hides_the_token() {
    use beacon_core::api::targets::TargetConfigView;
    use std::collections::BTreeMap;

    let view = TargetConfigView {
        name: "nightly backup".into(),
        url: String::new(),
        url_redacted: false,
        kind: "heartbeat".into(),
        host: None,
        port: None,
        ping_path: Some(format!("/ping/{TOKEN}")),
        interval: None,
        timeout: None,
        connect_timeout: None,
        degraded_above: None,
        expect_status: None,
        failure_threshold: Some(3),
        recovery_threshold: None,
        degraded_threshold: None,
        alert_cooldown: None,
        scope: None,
        settings: BTreeMap::new(),
    };

    let printed = format!("{view:?}");
    assert!(
        !printed.contains(TOKEN),
        "Debug printed the token: {printed}"
    );
    assert!(
        printed.contains("/ping/…"),
        "Debug no longer says there is a ping path: {printed}"
    );
    assert!(
        printed.contains("nightly backup") && printed.contains("failure_threshold: Some(3)"),
        "Debug dropped the other fields: {printed}"
    );
}

/// A `heartbeat` of the wrong shape is a target the daemon skips. Its
/// config view still reads as a heartbeat, so the form can open and fix
/// it, but it has no ping path: BEACON does not answer to that token, and
/// the view never shows it.
#[tokio::test]
async fn a_skipped_heartbeat_section_reads_as_heartbeat_without_its_token() {
    let (_dir, state) = state();
    std::fs::write(
        &state.config_path,
        format!("{CONFIG}\n[[target]]\nname = \"bad job\"\nheartbeat = \"short\"\n"),
    )
    .unwrap();

    let view = config_view("bad job", &state).await;

    assert_eq!(view["kind"], "heartbeat");
    assert_eq!(view["url"], "");
    assert_eq!(view["url_redacted"], false);
    assert_eq!(view["host"], Value::Null);
    assert_eq!(view["port"], Value::Null);
    assert_eq!(view["ping_path"], Value::Null);
    assert!(
        !view.to_string().contains("short"),
        "the view shows the bad token: {view}"
    );
}

/// A hand edit can leave a stray `heartbeat` beside a `url` or a `host`.
/// The daemon skips such a section and the form shows it as a website or
/// a host, so the stray token is not one any job calls. A switch to a
/// heartbeat mints a fresh token rather than keep it: kept, a malformed
/// or a duplicate stray token would fail every save, and the form has no
/// field to clear it.
#[tokio::test]
async fn switching_to_a_heartbeat_mints_over_a_stray_token() {
    let (_dir, state) = state();
    std::fs::write(
        &state.config_path,
        format!(
            "{CONFIG}\n[[target]]\nname = \"site\"\nurl = \"https://site.example.com/\"\n\
             heartbeat = \"short\"\n\n[[target]]\nname = \"cache\"\nhost = \"cache.internal\"\n\
             heartbeat = \"{TOKEN}\"\n"
        ),
    )
    .unwrap();

    for name in ["site", "cache"] {
        let (code, body) = put(
            name,
            &format!(r#"{{"name":"{name}","heartbeat":true}}"#),
            &state,
        )
        .await;
        assert_eq!(code, 200, "{name}: {body}");
        let token = token_on_disk(&state, name);
        assert_minted(&token);
        assert_ne!(token, TOKEN, "{name} kept the stray token");
        let section = on_disk(&state, name);
        assert_eq!(section.url, None, "{name}: the url stayed");
        assert_eq!(section.host, None, "{name}: the host stayed");
    }
    assert_eq!(token_on_disk(&state, "nightly backup"), TOKEN);
}

/// Two sections that share a token: the daemon runs the first in file
/// order and skips the second. The write keeps the edited section where
/// it stands, so an edit of the running first holder is judged the way
/// the daemon judges the file and succeeds. The error belongs to the
/// skipped copy, not to the target the daemon runs.
#[tokio::test]
async fn editing_the_first_holder_of_a_shared_token_succeeds() {
    let (_dir, state) = state();
    std::fs::write(
        &state.config_path,
        format!("{CONFIG}\n[[target]]\nname = \"copy\"\nheartbeat = \"{TOKEN}\"\n"),
    )
    .unwrap();

    let (code, body) = put(
        "nightly backup",
        r#"{"name":"nightly backup","failure_threshold":3}"#,
        &state,
    )
    .await;
    assert_eq!(code, 200, "a settings edit: {body}");
    assert_eq!(on_disk(&state, "nightly backup").failure_threshold, Some(3));

    let (code, body) = put("nightly backup", r#"{"name":"backup"}"#, &state).await;
    assert_eq!(code, 200, "a rename: {body}");
    assert_eq!(token_on_disk(&state, "backup"), TOKEN);

    // The skipped copy is still refused, and its error names the first.
    let (code, body) = put("copy", r#"{"name":"copy","failure_threshold":3}"#, &state).await;
    assert_eq!(code, 400, "the copy: {body}");
    assert!(
        body.contains("\"backup\""),
        "the error names the holder: {body}"
    );
    assert!(!body.contains(TOKEN), "the error shows the token: {body}");
}
