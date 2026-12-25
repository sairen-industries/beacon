//! A target save whose metrics cannot be built is refused with a 400 before
//! `beacon.toml` is written, and the running target is left as it was.
//!
//! Rationale: the build used to be tried only after the write, so a refused
//! save answered "could not save" while the file held the bad value, the old
//! checks kept running until a restart, and after it nothing probed the
//! target. The check asks the supervisor's own factory, so a rule a plugin
//! enforces is never copied here.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::domain::{Outcome, Target, TargetId, TargetKey};
use beacon_core::plugin::Metric;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor, TaskCounts};
use beacon_core::testing::{FakeStore, ScriptedMetric};
use http_body_util::BodyExt;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const BASE: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"
"#;

/// `[target.settings.p.m] limit`, when it is an integer.
fn limit_of(t: &Target) -> Option<i64> {
    t.metric_settings("p", "m")?.get("limit")?.as_integer()
}

/// Every target gets `metric` as `p`/`m`; a `limit` above 100 fails the
/// build the way a plugin's `prepare` does.
fn factory(metric: Arc<ScriptedMetric>) -> MetricFactory {
    Arc::new(move |t: &Target| {
        if limit_of(t).is_some_and(|l| l > 100) {
            return Err(format!(
                "could not prepare p/m for target {}: limit must be 1 to 100",
                t.name
            ));
        }
        let key = TargetKey::new(t.id.clone(), "p", "m");
        let m: Arc<dyn Metric> = metric.clone();
        Ok(vec![(key, m, Duration::from_secs(30))])
    })
}

fn state_with(path: std::path::PathBuf, factory: MetricFactory) -> AppState {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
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

fn rig(
    contents: &str,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    AppState,
    Arc<ScriptedMetric>,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, contents).unwrap();
    let metric = Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]));
    let state = state_with(path.clone(), factory(Arc::clone(&metric)));
    (dir, path, state, metric)
}

async fn send(method: &str, path: &str, body: &str, state: AppState) -> (u16, String) {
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

async fn reload(state: &AppState) {
    let held = state.writer.lock().await;
    beacon_core::api::reload(state, &held).await.unwrap();
}

fn forgot(metric: &ScriptedMetric, id: &str) -> bool {
    metric
        .forgotten()
        .iter()
        .any(|(t, _)| *t == TargetId(id.into()))
}

#[tokio::test]
async fn adding_a_target_that_cannot_be_built_is_refused_and_nothing_is_written() {
    let (_dir, path, state, _metric) = rig(BASE);
    reload(&state).await;
    let before = std::fs::read(&path).unwrap();

    let (code, body) = send(
        "POST",
        "/api/targets",
        r#"{"name":"web","url":"https://web.example.com/","settings":{"p":{"m":{"limit":185}}}}"#,
        state.clone(),
    )
    .await;

    assert_eq!(code, 400, "{body}");
    assert!(body.contains("limit must be 1 to 100"), "{body}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a refused add must leave the file as it was"
    );
    let (_, list) = send("GET", "/api/targets", "", state).await;
    assert!(!list.contains("web"), "a refused add is listed: {list}");
}

#[tokio::test]
async fn the_same_name_can_be_added_once_it_is_fixed() {
    let (_dir, _path, state, _metric) = rig(BASE);
    reload(&state).await;
    // Refused: asserted in the test above.
    send(
        "POST",
        "/api/targets",
        r#"{"name":"web","url":"https://web.example.com/","settings":{"p":{"m":{"limit":185}}}}"#,
        state.clone(),
    )
    .await;

    let (code, body) = send(
        "POST",
        "/api/targets",
        r#"{"name":"web","url":"https://web.example.com/","settings":{"p":{"m":{"limit":85}}}}"#,
        state,
    )
    .await;
    assert_eq!(code, 200, "the corrected add must be accepted: {body}");
}

#[tokio::test]
async fn a_refused_edit_leaves_the_running_target_and_its_caches_alone() {
    let (_dir, path, state, metric) = rig(BASE);
    reload(&state).await;
    let before = std::fs::read(&path).unwrap();

    let (code, body) = send(
        "PUT",
        "/api/targets/api",
        r#"{"name":"api","settings":{"p":{"m":{"limit":185}}}}"#,
        state.clone(),
    )
    .await;

    assert_eq!(code, 400, "{body}");
    assert!(body.contains("limit must be 1 to 100"), "{body}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a refused edit must leave the file as it was"
    );
    assert_eq!(
        state.supervisor.task_counts().await,
        TaskCounts {
            running: 1,
            stopped: 0
        }
    );
    assert!(
        !forgot(&metric, "api"),
        "the running target was forgotten: {:?}",
        metric.forgotten()
    );
}

#[tokio::test]
async fn a_save_that_corrects_the_setting_is_accepted() {
    let (_dir, _path, state, _metric) =
        rig(&format!("{BASE}\n[target.settings.p.m]\nlimit = 185\n"));
    reload(&state).await;

    let (code, body) = send(
        "PUT",
        "/api/targets/api",
        r#"{"name":"api","timeout":"9s"}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 400, "{body}");
    assert!(body.contains("limit must be 1 to 100"), "{body}");

    let (code, body) = send(
        "PUT",
        "/api/targets/api",
        r#"{"name":"api","settings":{"p":{"m":{"limit":85}}}}"#,
        state,
    )
    .await;
    assert_eq!(code, 200, "the correcting save must be accepted: {body}");
}

// Positive control: passes before the fix too.
#[tokio::test]
async fn a_buildable_save_is_still_saved() {
    let (_dir, path, state, metric) = rig(BASE);
    reload(&state).await;

    let (code, body) = send(
        "PUT",
        "/api/targets/api",
        r#"{"name":"api","timeout":"9s"}"#,
        state,
    )
    .await;

    assert_eq!(code, 200, "{body}");
    assert!(std::fs::read_to_string(&path).unwrap().contains("9s"));
    assert!(
        !forgot(&metric, "api"),
        "the running target was forgotten: {:?}",
        metric.forgotten()
    );
}

// Positive control (lead's ruling C): the check judges only the target
// being saved, so one already unbuildable on disk never blocks another.
#[tokio::test]
async fn an_unbuildable_target_elsewhere_does_not_block_this_save() {
    let (_dir, _path, state, _metric) = rig(&format!(
        "{BASE}\n[[target]]\nname = \"bad\"\nurl = \"https://bad.example.com/\"\n\n[target.settings.p.m]\nlimit = 185\n"
    ));
    reload(&state).await;

    let (code, body) = send(
        "POST",
        "/api/targets",
        r#"{"name":"web","url":"https://web.example.com/"}"#,
        state.clone(),
    )
    .await;
    assert_eq!(code, 200, "adding another target was refused: {body}");

    let (code, body) = send(
        "PUT",
        "/api/targets/api",
        r#"{"name":"api","timeout":"9s"}"#,
        state,
    )
    .await;
    assert_eq!(code, 200, "editing another target was refused: {body}");
}

// Regression guard, written after the fix: a build that passes the dry run
// and fails in the `apply` after the write is still reported as written.
#[tokio::test]
async fn a_build_that_fails_only_after_the_write_is_still_a_502() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, BASE).unwrap();
    let web_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&web_calls);
    let factory: MetricFactory = Arc::new(move |t: &Target| {
        if t.name == "web" && calls.fetch_add(1, Ordering::SeqCst) > 0 {
            return Err(format!("could not prepare p/m for target {}: gone", t.name));
        }
        let key = TargetKey::new(t.id.clone(), "p", "m");
        let m: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]));
        Ok(vec![(key, m, Duration::from_secs(30))])
    });
    let state = state_with(path.clone(), factory);
    reload(&state).await;

    let (code, body) = send(
        "POST",
        "/api/targets",
        r#"{"name":"web","url":"https://web.example.com/"}"#,
        state,
    )
    .await;

    assert_eq!(code, 502, "{body}");
    assert!(
        body.contains("was written but could not be started"),
        "{body}"
    );
    assert!(std::fs::read_to_string(&path).unwrap().contains("web"));
    assert_eq!(
        web_calls.load(Ordering::SeqCst),
        2,
        "the dry run, then the apply"
    );
}
