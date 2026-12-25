//! A webhook changed through `PUT /api/settings` is the one an
//! already-running probe task alerts next, through the production wiring.
//!
//! Rationale: the settings API writes the file, `api::reload` rebuilds the
//! notifiers from it and swaps them into the supervisor's `NotifierSet`, and
//! each probe takes a fresh snapshot of that set before it alerts. Each piece
//! is tested on its own. This drives the whole chain, so a save that lands
//! on disk but never reaches the running tasks (alerts still going to the old
//! webhook until a restart) fails here.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::Config;
use beacon_core::domain::{DownReason, HealthState, Outcome, Target, TargetKey};
use beacon_core::notify;
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::StubPlugin;
use beacon_daemon::wiring::build_supervisor;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// Measures Up until switched to Down.
struct SwitchableMetric(Arc<AtomicBool>);

#[async_trait]
impl Metric for SwitchableMetric {
    fn id(&self) -> &str {
        "probe"
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(20)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        let outcome = if self.0.load(Ordering::SeqCst) {
            Outcome::Down {
                reason: DownReason::ConnectRefused,
            }
        } else {
            Outcome::Up { status: 200 }
        };
        Measurement {
            outcome,
            latency: None,
            samples: Vec::new(),
        }
    }
}

struct SwitchPlugin(Arc<AtomicBool>);

impl Plugin for SwitchPlugin {
    fn id(&self) -> &str {
        "switch"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(SwitchableMetric(self.0.clone()))]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

type Received = Arc<Mutex<Vec<Value>>>;

async fn record(State(received): State<Received>, Json(body): Json<Value>) {
    received.lock().unwrap().push(body);
}

/// A local webhook receiver: every `POST /hook` body lands in the returned list.
async fn receiver() -> (String, Received) {
    let received: Received = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/hook", post(record))
        .with_state(received.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/hook"), received)
}

/// Send `method path` with an optional JSON body through a fresh router.
async fn call(state: &AppState, method: &str, path: &str, body: Option<Value>) -> (u16, String) {
    let mut req = axum::http::Request::builder().method(method).uri(path);
    let body = match body {
        Some(json) => {
            req = req.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let res = router(state.clone())
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn downs(received: &Received) -> Vec<Value> {
    received
        .lock()
        .unwrap()
        .iter()
        .filter(|b| b["kind"] == "state_change" && b["to"] == "down")
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_webhook_saved_in_settings_gets_the_next_alert_from_a_running_task() {
    let (url_a, received_a) = receiver().await;
    let (url_b, received_b) = receiver().await;

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("beacon.toml");
    std::fs::write(
        &config_path,
        format!(
            r#"[store]
path = "{db}"

[[target]]
name = "api"
url = "https://example.com/health"

[[notifier.webhook]]
url = "{url_a}"
"#,
            db = dir.path().join("t.db").display(),
        ),
    )
    .unwrap();

    let config = Config::load(&config_path).unwrap();
    let (notifiers, warnings) = notify::build(&config.notifier);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(notifiers.len(), 1, "one webhook, to A");
    let (targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(targets.len(), 1);
    let key = TargetKey::new(targets[0].id.clone(), "switch", "probe");

    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("t.db")).unwrap());
    let down = Arc::new(AtomicBool::new(false));
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(SwitchPlugin(down.clone()))];
    let supervisor = Arc::new(build_supervisor(
        Arc::clone(&store),
        notifiers,
        plugins.clone(),
        CancellationToken::new(),
    ));
    assert!(supervisor.apply(targets.clone()).await.failed.is_empty());

    let state = AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(targets.clone())),
        token: None,
        writer: Arc::new(ConfigWriter::new(config_path.clone())),
        supervisor: Arc::clone(&supervisor),
        config_path: config_path.clone(),
        plugins: Arc::new(plugins),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };

    // The task is running and has confirmed Up before anything changes.
    let mut up = false;
    for _ in 0..200 {
        up = store.load_state(&key).await.unwrap().state == HealthState::Up;
        if up {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(up, "the target must confirm Up before the settings save");

    // Save the current defaults unchanged, with the webhook moved to B.
    let (code, body) = call(&state, "GET", "/api/settings", None).await;
    assert_eq!(code, 200, "{body}");
    let mut input: Value = serde_json::from_str::<Value>(&body).unwrap()["defaults"].clone();
    input["webhook_url"] = json!(url_b);
    let (code, body) = call(&state, "PUT", "/api/settings", Some(input)).await;
    assert_eq!(code, 200, "the settings save succeeds: {body}");

    // The save left the target's definition alone, so the task that alerts
    // next is the one that was already running, not a fresh one.
    let report = supervisor.apply(targets).await;
    assert_eq!(
        report.unchanged,
        vec!["api".to_string()],
        "the reload kept the running task: {report:?}"
    );

    down.store(true, Ordering::SeqCst);
    for _ in 0..200 {
        if !downs(&received_a).is_empty() || !downs(&received_b).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Room for a stray second delivery to show up before judging.
    tokio::time::sleep(Duration::from_millis(200)).await;
    supervisor.shutdown().await;

    let at_a = downs(&received_a);
    let at_b = downs(&received_b);
    assert!(
        at_a.is_empty(),
        "the old webhook A still got the alert after the save: {at_a:?}"
    );
    assert_eq!(
        at_b.len(),
        1,
        "the new webhook B gets exactly the one Down alert: {at_b:?}"
    );
}
