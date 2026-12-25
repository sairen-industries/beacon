//! A recovery the webhook refused reaches it after a restart, as the
//! recovery it was, through the production wiring.
//!
//! Rationale (alert delivery, plan Task 4): per-task tests prove each part
//! alone: the store keeps an owed recovery, and the scheduler retries one
//! against a fake notifier. The links between them are the real webhook's
//! refusal being recorded as owed, the debt surviving a real restart of the
//! store and supervisor, and the retried message reaching a real receiver as
//! an ordinary `state_change` from `down` whose `at` is in the past. A
//! receiver written against today's payloads must see nothing it has not
//! seen before: no new field, none missing or renamed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use beacon_core::checkins::StoreCheckIns;
use beacon_core::config::Config;
use beacon_core::domain::{HealthState, OwedRecovery, TargetId, TargetKey};
use beacon_core::notify::webhook::{WebhookConfig, WebhookNotifier};
use beacon_core::notify::Notifier;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_daemon::wiring::{build_supervisor, load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};
use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// The receiver's switch and what it accepted.
#[derive(Clone)]
struct Receiver {
    refusing: Arc<AtomicBool>,
    received: Arc<Mutex<Vec<Value>>>,
}

async fn hook(State(receiver): State<Receiver>, Json(body): Json<Value>) -> StatusCode {
    if receiver.refusing.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    receiver.received.lock().unwrap().push(body);
    StatusCode::OK
}

/// A local webhook receiver: `POST /hook` answers 503 while refusing, and
/// records the body otherwise.
async fn receiver() -> (url::Url, Receiver) {
    let receiver = Receiver {
        refusing: Arc::new(AtomicBool::new(false)),
        received: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/hook", post(hook))
        .with_state(receiver.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/hook").parse().unwrap(), receiver)
}

/// A local site whose every answer has the status in the returned switch.
async fn site() -> (u16, Arc<AtomicU16>) {
    let status = Arc::new(AtomicU16::new(500));
    let app = Router::new()
        .route(
            "/",
            get(|State(status): State<Arc<AtomicU16>>| async move {
                StatusCode::from_u16(status.load(Ordering::SeqCst)).unwrap()
            }),
        )
        .with_state(status.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, status)
}

fn is_uptime_down(body: &Value) -> bool {
    body["kind"] == "state_change" && body["metric"] == "uptime" && body["to"] == "down"
}

fn is_uptime_recovery(body: &Value) -> bool {
    body["kind"] == "state_change"
        && body["metric"] == "uptime"
        && body["from"] == "down"
        && body["to"] == "up"
}

fn time(body: &Value, field: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(body[field].as_str().unwrap_or_default())
        .unwrap_or_else(|e| panic!("{field} is RFC 3339 ({e}): {body}"))
        .with_timezone(&Utc)
}

/// Build and start a supervisor for the configured targets on `store`.
async fn start(
    config_text: &str,
    store: &Arc<dyn Store>,
    hook_url: &url::Url,
) -> beacon_core::supervisor::Supervisor {
    let config: Config = toml::from_str(config_text).unwrap();
    let (targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    let plugins = load_plugins(
        CONFIGURED_PLUGIN_IDS,
        &PluginDeps {
            checkins: Arc::new(StoreCheckIns::new(Arc::clone(store), Utc::now())),
            proxmox: None,
        },
    )
    .unwrap();
    let notifiers: Vec<Arc<dyn Notifier>> = vec![Arc::new(
        WebhookNotifier::new(WebhookConfig {
            url: hook_url.clone(),
            follow_ups: false,
        })
        .unwrap(),
    )];
    let supervisor = build_supervisor(
        Arc::clone(store),
        notifiers,
        plugins,
        CancellationToken::new(),
    );
    assert!(supervisor.apply(targets).await.failed.is_empty());
    supervisor
}

#[tokio::test]
async fn a_recovery_refused_by_the_webhook_arrives_after_a_restart() {
    let (hook_url, receiver) = receiver().await;
    let (port, status) = site().await;
    let config_text = format!(
        r#"
[defaults]
failure_threshold = 2
recovery_threshold = 1
alert_cooldown = "1s"

[[target]]
name = "api"
url = "http://127.0.0.1:{port}/"

[target.settings.web-vitals.uptime]
interval = "200ms"
"#
    );
    let key = TargetKey::new(TargetId("api".into()), "web-vitals", "uptime");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("e2e.db");

    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
    let supervisor = start(&config_text, &store, &hook_url).await;

    // Bounded at 15 s: the outage is confirmed within a second.
    let mut alarmed = false;
    for _ in 0..750 {
        alarmed = receiver.received.lock().unwrap().iter().any(is_uptime_down);
        if alarmed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        alarmed,
        "timed out waiting for the uptime Down alarm; received: {:?}",
        receiver.received.lock().unwrap()
    );

    // The receiver goes away, and the site comes back.
    receiver.refusing.store(true, Ordering::SeqCst);
    status.store(200, Ordering::SeqCst);

    let mut owed: Option<OwedRecovery> = None;
    for _ in 0..750 {
        let state = store.load_state(&key).await.unwrap();
        if state.state == HealthState::Up && state.owed_recovery.is_some() {
            owed = state.owed_recovery;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let owed = owed.expect("timed out waiting for the refused recovery to be owed");

    // BEACON stops, and starts again later on the same file.
    let _ = supervisor.apply(vec![]).await;
    drop(supervisor);
    drop(store);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let accepting_from = Utc::now();
    receiver.refusing.store(false, Ordering::SeqCst);
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
    let supervisor = start(&config_text, &store, &hook_url).await;

    let mut recovery: Option<Value> = None;
    for _ in 0..750 {
        recovery = receiver
            .received
            .lock()
            .unwrap()
            .iter()
            .find(|b| is_uptime_recovery(b))
            .cloned();
        if recovery.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The body is seen before the save that clears the debt has run, so
    // wait for it (bounded at 15 s) before stopping the supervisor.
    let mut owed_now = store.load_state(&key).await.unwrap().owed_recovery;
    for _ in 0..750 {
        if recovery.is_none() || owed_now.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        owed_now = store.load_state(&key).await.unwrap().owed_recovery;
    }
    let _ = supervisor.apply(vec![]).await;
    let recovery = recovery.unwrap_or_else(|| {
        panic!(
            "timed out waiting for the owed recovery; received: {:?}",
            receiver.received.lock().unwrap()
        )
    });

    assert_eq!(recovery["kind"], "state_change", "{recovery}");
    let at = time(&recovery, "at");
    assert_eq!(at, owed.at, "the time the target recovered: {recovery}");
    assert!(
        accepting_from - at >= chrono::Duration::seconds(2),
        "its `at` is in the past: {recovery}"
    );
    assert_eq!(time(&recovery, "down_since"), owed.down_since, "{recovery}");
    assert!(recovery["down_for_secs"].is_u64(), "{recovery}");
    let headline = recovery["headline"].as_str().unwrap_or_default();
    let expected_prefix = format!("api (127.0.0.1:{port}) is back up after ");
    assert!(headline.starts_with(&expected_prefix), "{recovery}");
    assert!(recovery.get("incident").is_none(), "{recovery}");

    // Exactly the fields a recovery carries today (`samples` only when the
    // sending probe measured any).
    let keys: BTreeSet<&str> = recovery
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .filter(|k| *k != "samples")
        .collect();
    let expected: BTreeSet<&str> = [
        "kind",
        "target",
        "address",
        "plugin",
        "metric",
        "from",
        "to",
        "reason",
        "at",
        "headline",
        "down_since",
        "down_for_secs",
    ]
    .into_iter()
    .collect();
    assert_eq!(keys, expected, "{recovery}");
    assert!(recovery["reason"].is_null(), "{recovery}");

    let state = store.load_state(&key).await.unwrap();
    assert_eq!(state.owed_recovery, None, "delivered: {state:?}");
}
