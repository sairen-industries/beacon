//! A silence created through `POST /api/silences` holds a running probe's
//! Down alarm until the silence ends, and the alarm then goes out exactly
//! once, through the production wiring.
//!
//! Rationale: the API writes a silence and the scheduler reads it at send
//! time, each built and tested on its own. This drives the link between
//! them: one `SqliteStore` shared by the router and `build_supervisor`, so
//! a silence the API stored is the one the scheduler's check finds.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use beacon_core::api::test_support::test_router_with_supervisor;
use beacon_core::domain::{DownReason, HealthState, Outcome, Target};
use beacon_core::notify::{AlertEvent, Notifier};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, RecordingNotifier, StubPlugin};
use beacon_daemon::wiring::build_supervisor;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// Always Down: the connection is refused.
struct DownMetric;

#[async_trait]
impl Metric for DownMetric {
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
        Measurement {
            outcome: Outcome::Down {
                reason: DownReason::ConnectRefused,
            },
            latency: None,
            samples: Vec::new(),
        }
    }
}

struct DownPlugin;

impl Plugin for DownPlugin {
    fn id(&self) -> &str {
        "down"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(DownMetric)]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

/// The Down alarms the notifier has received so far.
fn down_alarms(notifier: &RecordingNotifier) -> Vec<AlertEvent> {
    notifier
        .sent()
        .into_iter()
        .filter(|e| e.state_change().is_some_and(|c| c.to == HealthState::Down))
        .collect()
}

/// Sleep until just past the next whole second.
///
/// Silences are stored in whole seconds: the API cuts `now` and `ends_at`
/// to the second. So a `1s` silence posted at x.7 s ends at x+1 s, only
/// 0.3 s of real silence. Posted just past a whole second, it lasts about
/// 1 s, which leaves room to check that the alarm is held at 500 ms.
async fn sleep_until_just_past_a_second() {
    let into_second = u64::from(Utc::now().timestamp_subsec_millis().min(999));
    tokio::time::sleep(Duration::from_millis(1000 - into_second + 20)).await;
}

#[tokio::test]
async fn a_silence_created_through_the_api_holds_a_real_alarm_until_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> =
        Arc::new(SqliteStore::open(&dir.path().join("silence.db")).unwrap());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(DownPlugin)];
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    let target = sample_target(); // "api", failure_threshold 3

    let supervisor = Arc::new(build_supervisor(
        Arc::clone(&store),
        notifiers,
        plugins.clone(),
        CancellationToken::new(),
    ));
    let app = test_router_with_supervisor(
        Arc::clone(&store),
        vec![target.clone()],
        plugins,
        Arc::clone(&supervisor),
    );

    // The silence goes in through the API before the target runs at all.
    sleep_until_just_past_a_second().await;
    let res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/silences")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "target": "api", "duration": "1s" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8(bytes.to_vec()).unwrap();
    assert_eq!(status, 201, "the silence is created: {body}");
    let silence: Value = serde_json::from_str(&body).unwrap();
    let ends_at: DateTime<Utc> = silence["ends_at"].as_str().unwrap().parse().unwrap();

    assert!(supervisor
        .apply(vec![target.clone()])
        .await
        .failed
        .is_empty());

    // Down is confirmed within about 60 ms at a 20 ms interval; the alarm
    // must still be held half a second in.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let checked_at = Utc::now();
    assert!(
        checked_at < ends_at,
        "test timing: the hold check at {checked_at} ran after the silence ended at {ends_at}"
    );
    assert!(
        down_alarms(&notifier).is_empty(),
        "no Down alarm inside the silence: {:?}",
        notifier.sent()
    );

    // Once the silence ends, the held alarm goes out, once, stamped with
    // a probe time at or after the end.
    let mut sent_at = None;
    for _ in 0..150 {
        if let Some(alarm) = down_alarms(&notifier).first() {
            sent_at = alarm.state_change().map(|c| c.at);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let sent_at = sent_at.expect("the held Down alarm goes out after the silence ends");
    assert!(
        sent_at >= ends_at,
        "the alarm was sent for a probe at {sent_at}, before the silence ended at {ends_at}"
    );

    // Later probes stay Down but the cooldown (900 s) paces any retry.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let _ = supervisor.apply(vec![]).await;
    assert_eq!(
        down_alarms(&notifier).len(),
        1,
        "exactly one Down alarm: {:?}",
        notifier.sent()
    );
}
