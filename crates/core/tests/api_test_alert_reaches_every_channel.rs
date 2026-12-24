//! `POST /api/notifiers/test` sends one test alert through every configured
//! notifier and reports each one's result on its own, so a broken channel
//! cannot hide behind a working one. It writes nothing to the store.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::test_support::{test_post, test_router_with_supervisor};
use beacon_core::config::{EmailSection, Security};
use beacon_core::domain::Outcome;
use beacon_core::notify::email::EmailNotifier;
use beacon_core::notify::webhook::{WebhookConfig, WebhookNotifier};
use beacon_core::notify::{AlertEvent, AlertKind, Notifier, NotifyError};
use beacon_core::store::Store;
use beacon_core::supervisor::Supervisor;
use beacon_core::testing::{scripted_metric_factory, FakeStore, RecordingNotifier};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

/// A notifier whose endpoint cannot be reached.
struct FailingNotifier;

#[async_trait::async_trait]
impl Notifier for FailingNotifier {
    fn name(&self) -> &str {
        "failing"
    }
    async fn send(&self, _event: &AlertEvent) -> Result<(), NotifyError> {
        Err(NotifyError::Transport(
            "failing".into(),
            "endpoint unreachable".into(),
        ))
    }
}

/// A router over a supervisor that alerts through `notifiers`.
fn app(store: Arc<FakeStore>, notifiers: Vec<Arc<dyn Notifier>>) -> axum::Router {
    let store: Arc<dyn Store> = store;
    let supervisor = Arc::new(Supervisor::new(
        Arc::clone(&store),
        notifiers,
        scripted_metric_factory(Outcome::Up { status: 200 }),
        CancellationToken::new(),
    ));
    test_router_with_supervisor(store, Vec::new(), Vec::new(), supervisor)
}

#[tokio::test]
async fn one_working_and_one_failing_channel_report_each() {
    let recording = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![
        Arc::clone(&recording) as Arc<dyn Notifier>,
        Arc::new(FailingNotifier),
    ];
    let app = app(Arc::new(FakeStore::new()), notifiers);

    let res = test_post(&app, "/api/notifiers/test").await;

    assert_eq!(res.status(), 200);
    let body: Value = res.json();
    assert_eq!(
        body[0],
        json!({"kind": "recording", "host": null, "ok": true, "error": null})
    );
    assert_eq!(body[1]["kind"], "failing");
    assert_eq!(body[1]["ok"], false);
    let error = body[1]["error"].as_str().expect("an error string");
    assert!(
        error.contains("endpoint unreachable"),
        "error names the transport problem: {error}"
    );
    assert_eq!(body.as_array().map(Vec::len), Some(2));

    let sent = recording.sent();
    assert_eq!(sent.len(), 1, "exactly one test alert: {sent:?}");
    assert!(
        matches!(sent[0].kind, AlertKind::Test { .. }),
        "a test alert, not a state change: {:?}",
        sent[0].kind
    );
}

#[tokio::test]
async fn nothing_configured_is_an_empty_list() {
    let app = app(Arc::new(FakeStore::new()), Vec::new());

    let res = test_post(&app, "/api/notifiers/test").await;

    assert_eq!(res.status(), 200);
    let body: Value = res.json();
    assert_eq!(body, json!([]));
}

#[tokio::test]
async fn a_test_alert_writes_no_state() {
    let store = Arc::new(FakeStore::new());
    let recording = Arc::new(RecordingNotifier::new());
    let app = app(
        Arc::clone(&store),
        vec![Arc::clone(&recording) as Arc<dyn Notifier>],
    );
    assert!(store.status().await.unwrap().is_empty());
    assert!(store.recorded().is_empty());

    let res = test_post(&app, "/api/notifiers/test").await;

    assert_eq!(res.status(), 200);
    assert!(store.status().await.unwrap().is_empty());
    assert!(store.recorded().is_empty());
}

#[test]
fn a_webhook_reports_its_host() {
    let notifier = WebhookNotifier::new(WebhookConfig {
        url: "https://hooks.example.com/x".parse().unwrap(),
        follow_ups: false,
    })
    .unwrap();

    assert_eq!(notifier.host(), Some("hooks.example.com".to_string()));
}

#[test]
fn an_email_notifier_reports_its_smtp_host() {
    let notifier = EmailNotifier::new(&EmailSection {
        host: "smtp.example.com".into(),
        port: Some(2525),
        security: Security::Plaintext,
        username: None,
        password: None,
        from: "beacon@example.com".into(),
        to: vec!["oncall@example.com".into()],
        follow_ups: false,
    })
    .unwrap();

    assert_eq!(notifier.host(), Some("smtp.example.com".to_string()));
}

#[tokio::test]
async fn a_failed_webhook_never_reports_its_url() {
    // A local port with nothing listening: the connection is refused.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let webhook = WebhookNotifier::new(WebhookConfig {
        url: format!("http://127.0.0.1:{port}/hooks/secret-token?key=hunter2")
            .parse()
            .unwrap(),
        follow_ups: false,
    })
    .unwrap();
    let app = app(Arc::new(FakeStore::new()), vec![Arc::new(webhook)]);

    let res = test_post(&app, "/api/notifiers/test").await;

    assert_eq!(res.status(), 200);
    let text = res.text();
    let body: Value = res.json();
    assert_eq!(body[0]["kind"], "webhook");
    assert_eq!(body[0]["host"], "127.0.0.1");
    assert_eq!(body[0]["ok"], false);
    assert!(
        !text.contains("secret-token") && !text.contains("hunter2"),
        "the webhook URL is write-only: {text}"
    );
}
