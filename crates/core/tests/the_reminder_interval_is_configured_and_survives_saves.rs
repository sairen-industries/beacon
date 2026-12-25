//! `remind_every` is read from `[defaults]`, and a `[[target]]` may set its
//! own; absent or zero means no reminders. The setting lives only in
//! `beacon.toml`: neither the settings screen nor the target form shows or
//! sends it. So a save from either must keep the key as the operator wrote
//! it, and the targets republished by that save must still carry it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::Config;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const FOUR_HOURS: Duration = Duration::from_secs(4 * 3600);
const THIRTY_MINUTES: Duration = Duration::from_secs(30 * 60);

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

/// Each target's resolved reminder interval, by name, with the errors
/// `into_targets` reported.
fn resolved(config: &str) -> (Vec<(String, Option<Duration>)>, Vec<String>) {
    let config: Config = toml::from_str(config).unwrap();
    let (targets, errors) = config.into_targets();
    (
        targets
            .into_iter()
            .map(|t| (t.name, t.remind_every))
            .collect(),
        errors.iter().map(ToString::to_string).collect(),
    )
}

/// The reminder interval of the target `name` as the API last published it.
async fn published(state: &AppState, name: &str) -> Option<Duration> {
    state
        .targets
        .read()
        .await
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("target {name} is published"))
        .remind_every
}

/// The reminder interval `[[target]]` `name` carries in the file.
fn on_disk(path: &Path, name: &str) -> Option<Duration> {
    Config::load(path)
        .unwrap()
        .target
        .into_iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("target {name} is in the file"))
        .remind_every
}

/// Positive control: an upgrade changes nothing until the operator sets it.
#[test]
fn reminders_are_off_unless_set() {
    let (targets, errors) = resolved(
        r#"
[defaults]
alert_cooldown = "15m"

[[target]]
name = "api"
url = "https://api.example.com/health"

[[target]]
name = "web"
url = "https://web.example.com/"
alert_cooldown = "5m"
"#,
    );

    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        targets,
        vec![("api".to_string(), None), ("web".to_string(), None)]
    );
}

/// Review Focus 6: a target's own value beats the default, and its `"0s"`
/// means off.
#[test]
fn a_default_applies_and_a_target_can_override_it() {
    let (targets, errors) = resolved(
        r#"
[defaults]
remind_every = "4h"

[[target]]
name = "inherits"
url = "https://a.example.com/"

[[target]]
name = "sooner"
url = "https://b.example.com/"
remind_every = "30m"

[[target]]
name = "never"
url = "https://c.example.com/"
remind_every = "0s"
"#,
    );

    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        targets,
        vec![
            ("inherits".to_string(), Some(FOUR_HOURS)),
            ("sooner".to_string(), Some(THIRTY_MINUTES)),
            ("never".to_string(), None),
        ]
    );
}

/// Positive control: zero is off in `[defaults]` too.
#[test]
fn a_zero_default_is_off() {
    let (targets, errors) = resolved(
        r#"
[defaults]
remind_every = "0s"

[[target]]
name = "api"
url = "https://api.example.com/health"
"#,
    );

    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(targets, vec![("api".to_string(), None)]);
}

#[tokio::test]
async fn the_default_survives_a_settings_save() {
    const LINE: &str = r#"remind_every = "4h" # on-call asked for this"#;
    let (path, _dir) = config_file(&format!(
        r#"[store]
path = "/tmp/beacon-test.db"

[defaults]
alert_cooldown = "15m"
{LINE}

[[target]]
name = "api"
url = "https://api.example.com/health"
"#
    ));
    let state = state_for(&path);

    let (code, response) = put(
        "/api/settings",
        r#"{
            "interval": "30s",
            "timeout": "10s",
            "connect_timeout": "5s",
            "failure_threshold": 3,
            "recovery_threshold": 2,
            "degraded_threshold": 2,
            "alert_cooldown": "20m"
        }"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "{response}");

    let file = std::fs::read_to_string(&path).unwrap();
    assert!(
        file.contains(r#"alert_cooldown = "20m""#),
        "the save took effect: {file}"
    );
    assert!(file.contains(LINE), "the save kept the line: {file}");
    assert_eq!(
        Config::load(&path).unwrap().defaults.remind_every,
        Some(FOUR_HOURS)
    );
    assert_eq!(
        published(&state, "api").await,
        Some(FOUR_HOURS),
        "the target republished by the save still has its reminder interval"
    );
}

#[tokio::test]
async fn a_targets_override_survives_a_target_save_and_a_rename() {
    const LINE: &str = r#"remind_every = "30m" # the database pages on its own"#;
    let (path, _dir) = config_file(&format!(
        r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"
{LINE}
"#
    ));
    let state = state_for(&path);

    let (code, response) = put(
        "/api/targets/api",
        r#"{"name":"api","url":"https://api.example.com/health2"}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "{response}");

    let file = std::fs::read_to_string(&path).unwrap();
    assert!(file.contains("health2"), "the save took effect: {file}");
    assert!(file.contains(LINE), "the save kept the line: {file}");
    assert_eq!(on_disk(&path, "api"), Some(THIRTY_MINUTES));
    assert_eq!(
        published(&state, "api").await,
        Some(THIRTY_MINUTES),
        "the target republished by the save still has its reminder interval"
    );

    let (code, response) = put(
        "/api/targets/api",
        r#"{"name":"api2","url":"https://api.example.com/health2"}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "{response}");

    let file = std::fs::read_to_string(&path).unwrap();
    assert!(
        file.contains(r#"name = "api2""#),
        "the rename took effect: {file}"
    );
    assert!(file.contains(LINE), "the rename kept the line: {file}");
    assert_eq!(on_disk(&path, "api2"), Some(THIRTY_MINUTES));
    assert_eq!(
        published(&state, "api2").await,
        Some(THIRTY_MINUTES),
        "the renamed target still has its reminder interval"
    );
}
