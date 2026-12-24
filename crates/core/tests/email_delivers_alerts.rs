//! An alert sent through `[notifier.email]` arrives as one plain-text email,
//! and a server that refuses it is a failed delivery the scheduler retries,
//! never one it records as delivered.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use chrono::{TimeZone, Utc};

use beacon_core::domain::{DownReason, HealthState, Outcome, TargetKey};
use beacon_core::notify::email::EmailNotifier;
use beacon_core::notify::{AlertEvent, AlertKind, Notifier};
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::state::StateChange;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeSmtp, FakeStore, ScriptedMetric};

fn down_event() -> AlertEvent {
    AlertEvent {
        target_name: "shop".into(),
        target_address: "https://shop.example.com/".into(),
        plugin: "web-vitals".into(),
        metric: "uptime".into(),
        kind: AlertKind::StateChange(StateChange {
            from: HealthState::Up,
            to: HealthState::Down,
            reason: Some(DownReason::ConnectRefused),
            at: Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
        }),
        headline: "x".into(),
        samples: vec![],
        outage: None,
        incident: None,
    }
}

#[tokio::test]
async fn a_down_alert_arrives_as_one_email() {
    let smtp = FakeSmtp::start().await;
    let notifier = EmailNotifier::new(&smtp.section()).unwrap();
    notifier.send(&down_event()).await.unwrap();
    let messages = smtp.messages();
    assert_eq!(messages.len(), 1);
    assert!(
        messages[0].contains("Subject: [BEACON] DOWN shop: x"),
        "{}",
        messages[0]
    );
    assert!(
        messages[0].contains("From: beacon@example.com"),
        "{}",
        messages[0]
    );
    assert!(
        messages[0].contains("To: oncall@example.com"),
        "{}",
        messages[0]
    );
    assert!(
        messages[0].contains("Reason: connection refused"),
        "{}",
        messages[0]
    );
}

#[tokio::test]
async fn a_rejected_recipient_is_a_failed_delivery() {
    let smtp = FakeSmtp::rejecting_recipients().await;
    let notifier = EmailNotifier::new(&smtp.section()).unwrap();
    assert!(notifier.send(&down_event()).await.is_err());
    assert!(smtp.messages().is_empty());
}

/// A server that answered "try again later" was reached. Saying it could not
/// be reached sends the operator to check the network instead of the
/// server's reply (whole-branch minor finding, slice 5).
#[tokio::test]
async fn a_deferred_recipient_names_the_reply_not_a_network_failure() {
    let smtp = FakeSmtp::deferring_recipients().await;
    let notifier = EmailNotifier::new(&smtp.section()).unwrap();
    let error = notifier.send(&down_event()).await.unwrap_err().to_string();
    assert!(!error.contains("could not reach"), "{error}");
    assert!(error.contains("450"), "{error}");
    assert!(smtp.messages().is_empty());
}

#[tokio::test]
async fn a_rejected_email_is_retried_not_recorded_as_delivered() {
    let smtp = FakeSmtp::rejecting_recipients().await;
    let target = sample_target();
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Down {
        reason: DownReason::ConnectRefused,
    }]));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifiers: Vec<Arc<dyn Notifier>> =
        vec![Arc::new(EmailNotifier::new(&smtp.section()).unwrap())];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..3 {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }

    let state = store.load_state(&key).await.unwrap();
    assert_eq!(
        state.state,
        HealthState::Down,
        "three failures confirm Down"
    );
    assert_eq!(
        state.last_alert_at, None,
        "a rejected email is not a delivered alert"
    );
    assert!(
        state.last_alarm_attempt_at.is_some(),
        "the alarm was attempted, so the retry path paces the next try"
    );
}

#[test]
fn the_notifier_is_named_email() {
    let section = beacon_core::config::EmailSection {
        host: "127.0.0.1".into(),
        port: Some(2525),
        security: beacon_core::config::Security::Plaintext,
        username: None,
        password: None,
        from: "beacon@example.com".into(),
        to: vec!["oncall@example.com".into()],
        follow_ups: false,
    };
    assert_eq!(EmailNotifier::new(&section).unwrap().name(), "email");
}

#[test]
fn an_invalid_section_builds_no_notifier() {
    let section = beacon_core::config::EmailSection {
        host: "127.0.0.1".into(),
        port: Some(2525),
        security: beacon_core::config::Security::Plaintext,
        username: None,
        password: None,
        from: "beacon@example.com".into(),
        to: vec![],
        follow_ups: false,
    };
    assert!(EmailNotifier::new(&section).is_err());
}
