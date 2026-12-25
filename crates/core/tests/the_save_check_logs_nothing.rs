//! A save's dry-run build logs nothing; the `apply` after an accepted save
//! logs what the plugins say, once.
//!
//! Rationale (the lead's ruling E): the dry run must have no effect an
//! operator could observe on the running target. Several `prepare`s warn
//! (`perf` when it and `uptime` both judge slowness, a malformed `uptime`
//! block), so without muting, every save of such a target would log the
//! warning twice, and a refused save would log a warning for a target
//! whose running checks did not change.
//!
//! A capturing subscriber installed once as the global default, with a
//! per-thread buffer, as `settings_keys_are_validated_against_registered_plugins.rs`
//! does and for the reason its doc gives.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::domain::{Outcome, Target, TargetKey};
use beacon_core::plugin::Metric;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{FakeStore, ScriptedMetric};
use http_body_util::BodyExt;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

struct MessageVisitor(String);

impl tracing::field::Visit for MessageVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

thread_local! {
    static CAPTURED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct CapturingSubscriber;

impl tracing::Subscriber for CapturingSubscriber {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = MessageVisitor(String::new());
        event.record(&mut visitor);
        CAPTURED.with(|c| c.borrow_mut().push(visitor.0));
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

fn capture_from_now() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        tracing::subscriber::set_global_default(CapturingSubscriber)
            .expect("no other global default subscriber must be set in this test binary");
    });
    CAPTURED.with(|c| c.borrow_mut().clear());
}

fn warned_lines() -> usize {
    CAPTURED.with(|c| {
        c.borrow()
            .iter()
            .filter(|m| m.contains("prepare warned"))
            .count()
    })
}

const BASE: &str = r#"[store]
path = "/tmp/beacon-test.db"

[[target]]
name = "api"
url = "https://api.example.com/health"
"#;

/// Warns on every call, as a plugin's `prepare` can; a `limit` above 100
/// fails the build.
fn warning_factory() -> MetricFactory {
    Arc::new(move |t: &Target| {
        tracing::warn!(target = %t.name, "prepare warned");
        let limit = t
            .metric_settings("p", "m")
            .and_then(|v| v.get("limit"))
            .and_then(toml::Value::as_integer);
        if limit.is_some_and(|l| l > 100) {
            return Err(format!(
                "could not prepare p/m for target {}: limit must be 1 to 100",
                t.name
            ));
        }
        let key = TargetKey::new(t.id.clone(), "p", "m");
        let m: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]));
        Ok(vec![(key, m, Duration::from_secs(30))])
    })
}

async fn rig() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, BASE).unwrap();
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let state = AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![])),
        token: None,
        writer: Arc::new(ConfigWriter::new(path.clone())),
        supervisor: Arc::new(Supervisor::new(
            store,
            vec![],
            warning_factory(),
            CancellationToken::new(),
        )),
        config_path: path,
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };
    let held = state.writer.lock().await;
    beacon_core::api::reload(&state, &held).await.unwrap();
    drop(held);
    (dir, state)
}

async fn put(body: &str, state: AppState) -> u16 {
    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .method("PUT")
                .uri("/api/targets/api")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status().as_u16();
    let _ = res.into_body().collect().await.unwrap();
    status
}

#[tokio::test]
async fn a_refused_save_logs_nothing_from_its_dry_run() {
    let (_dir, state) = rig().await;
    capture_from_now();

    let code = put(
        r#"{"name":"api","settings":{"p":{"m":{"limit":185}}}}"#,
        state,
    )
    .await;

    assert_eq!(code, 400);
    assert_eq!(
        warned_lines(),
        0,
        "the dry run of a refused save logged: {:?}",
        CAPTURED.with(|c| c.borrow().clone())
    );
}

#[tokio::test]
async fn an_accepted_save_logs_the_plugins_warning_once() {
    let (_dir, state) = rig().await;
    capture_from_now();

    let code = put(r#"{"name":"api","timeout":"9s"}"#, state).await;

    assert_eq!(code, 200);
    assert_eq!(
        warned_lines(),
        1,
        "only the apply after the write may log: {:?}",
        CAPTURED.with(|c| c.borrow().clone())
    );
}
