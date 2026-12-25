//! A web-vitals metric's own headline reaches a real webhook receiver through
//! the production wiring.
//!
//! Rationale (row 5.1): per-task tests prove each side alone — web-vitals'
//! `describe` returns the right words, and the webhook serialises whatever
//! `headline` it is given. The link between them is
//! `scheduler::deliver_state_alert` asking the registered metric to describe
//! its alert. If that link breaks, every alert silently falls back to core's
//! generic headline and no per-task test notices.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use beacon_core::checkins::StoreCheckIns;
use beacon_core::notify::webhook::{WebhookConfig, WebhookNotifier};
use beacon_core::notify::Notifier;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::sample_target;
use beacon_daemon::wiring::{build_supervisor, load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

type Received = Arc<Mutex<Vec<Value>>>;

async fn record(State(received): State<Received>, Json(body): Json<Value>) {
    received.lock().unwrap().push(body);
}

/// A local webhook receiver: every `POST /hook` body lands in the returned list.
async fn receiver() -> (url::Url, Received) {
    let received: Received = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/hook", post(record))
        .with_state(received.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/hook").parse().unwrap(), received)
}

/// A loopback port nothing listens on: bound, read, then released.
async fn closed_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

fn is_uptime_down(body: &Value) -> bool {
    body["kind"] == "state_change" && body["metric"] == "uptime" && body["to"] == "down"
}

#[tokio::test]
async fn an_uptime_outage_reaches_the_webhook_with_its_own_headline() {
    let (hook_url, received) = receiver().await;

    let mut target = sample_target();
    let port = closed_port().await;
    target.address =
        beacon_core::domain::Address::Url(format!("http://127.0.0.1:{port}/").parse().unwrap());
    target.failure_threshold = 2;
    target.interval = Duration::from_millis(200);
    let uptime = toml::Value::try_from(BTreeMap::from([(
        "interval".to_string(),
        "200ms".to_string(),
    )]))
    .unwrap();
    target.settings.insert(
        "web-vitals".to_string(),
        BTreeMap::from([("uptime".to_string(), uptime)]),
    );

    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("e2e.db")).unwrap());
    let plugins = load_plugins(
        CONFIGURED_PLUGIN_IDS,
        &PluginDeps {
            checkins: Arc::new(StoreCheckIns::new(Arc::clone(&store), chrono::Utc::now())),
            proxmox: None,
        },
    )
    .unwrap();
    let notifiers: Vec<Arc<dyn Notifier>> = vec![Arc::new(
        WebhookNotifier::new(WebhookConfig {
            url: hook_url,
            follow_ups: false,
        })
        .unwrap(),
    )];
    let supervisor = build_supervisor(store, notifiers, plugins, CancellationToken::new());
    assert!(supervisor.apply(vec![target]).await.failed.is_empty());

    let mut down = None;
    for _ in 0..200 {
        down = received
            .lock()
            .unwrap()
            .iter()
            .find(|b| is_uptime_down(b))
            .cloned();
        if down.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = supervisor.apply(vec![]).await;

    let body = down.unwrap_or_else(|| {
        panic!(
            "timed out waiting for an uptime down alert; received: {:?}",
            received.lock().unwrap()
        )
    });
    assert_eq!(
        body["headline"],
        format!("api (127.0.0.1:{port}) is not responding: connection refused"),
        "{body}"
    );
}
