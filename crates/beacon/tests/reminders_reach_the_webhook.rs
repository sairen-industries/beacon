//! A reminder set in the configuration file reaches a real webhook receiver
//! through the production wiring.
//!
//! Rationale (roadmap row 5.7, reminders while still down): per-task tests
//! prove each part alone: the parser resolves `remind_every` onto a target,
//! the store keeps the reminder times, the webhook serialises a reminder it
//! is handed, and the scheduler sends one for a target built by hand. The
//! links between them are the configured value reaching the scheduler
//! through `Config::into_targets` and the supervisor, and the scheduler's
//! reminder reaching the receiver as `"kind": "reminder"` with the real
//! uptime metric's headline. If a link breaks, the setting is accepted and
//! silently does nothing, and no per-task test notices.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use beacon_core::checkins::StoreCheckIns;
use beacon_core::config::Config;
use beacon_core::domain::{TargetId, TargetKey};
use beacon_core::notify::webhook::{WebhookConfig, WebhookNotifier};
use beacon_core::notify::Notifier;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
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

fn is_uptime_reminder(body: &Value) -> bool {
    body["kind"] == "reminder" && body["metric"] == "uptime"
}

#[tokio::test]
async fn a_configured_reminder_reaches_the_webhook() {
    let (hook_url, received) = receiver().await;

    // The target comes from configuration text, so the setting crosses the
    // real parser and `into_targets`.
    let port = closed_port().await;
    let config: Config = toml::from_str(&format!(
        r#"
[defaults]
failure_threshold = 2
remind_every = "2s"

[[target]]
name = "api"
url = "http://127.0.0.1:{port}/"

[target.settings.web-vitals.uptime]
interval = "200ms"
"#
    ))
    .unwrap();
    let (targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "{errors:?}");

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
    let supervisor = build_supervisor(
        Arc::clone(&store),
        notifiers,
        plugins,
        CancellationToken::new(),
    );
    assert!(supervisor.apply(targets).await.failed.is_empty());

    // Bounded at 15 s: the outage is confirmed within a second, and its
    // first reminder is due two seconds after its alarm.
    let mut reminded = false;
    for _ in 0..750 {
        reminded = received.lock().unwrap().iter().any(is_uptime_reminder);
        if reminded {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = supervisor.apply(vec![]).await;

    let bodies = received.lock().unwrap().clone();
    assert!(
        reminded,
        "timed out waiting for an uptime reminder; received: {bodies:?}"
    );
    let down_at = bodies
        .iter()
        .position(is_uptime_down)
        .unwrap_or_else(|| panic!("no uptime down alert; received: {bodies:?}"));
    let reminder_at = bodies
        .iter()
        .position(is_uptime_reminder)
        .expect("polled for above");
    assert!(
        down_at < reminder_at,
        "the Down alert comes first: {bodies:?}"
    );
    let down = &bodies[down_at];
    let reminder = &bodies[reminder_at];

    let headline = reminder["headline"].as_str().unwrap_or_default();
    let expected_prefix = format!(
        "Reminder: api (127.0.0.1:{port}) is not responding: connection refused (down for "
    );
    assert!(headline.starts_with(&expected_prefix), "{reminder}");
    // Stored times are whole seconds, so a reminder two seconds after its
    // alarm can report as little as one whole second down.
    assert!(
        reminder["down_for_secs"].as_u64().is_some_and(|s| s >= 1),
        "{reminder}"
    );
    let down_since = reminder["down_since"].as_str().unwrap_or_default();
    assert!(
        chrono::DateTime::parse_from_rfc3339(down_since).is_ok(),
        "{reminder}"
    );
    assert!(
        reminder.get("from").is_none() && reminder.get("to").is_none(),
        "a reminder is not a change: {reminder}"
    );
    assert!(reminder["incident"].is_object(), "{reminder}");
    assert_eq!(
        reminder["incident"], down["incident"],
        "the incident its Down alert named"
    );

    let key = TargetKey::new(TargetId("api".into()), "web-vitals", "uptime");
    let state = store.load_state(&key).await.unwrap();
    assert!(
        state.last_reminder_at.is_some(),
        "the delivered reminder is recorded: {state:?}"
    );
}
