//! History reasons read as the status view's do.
//!
//! Rationale: the store keeps a Down reason as a serialized `DownReason`
//! (`{"kind":"ConnectRefused"}`), and `/api/status` turned it into text
//! while history passed the stored form straight through, so the target
//! page's history table showed JSON. Both now read the same.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{DownReason, Outcome, ProbeResult, TargetId, TargetKey};
use beacon_core::plugin::Plugin;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, TwoMetricPlugin};
use chrono::{Duration, Utc};
use serde_json::Value;

async fn record(store: &Arc<dyn Store>, seconds_ago: i64, outcome: Outcome) {
    store
        .record(&ProbeResult {
            key: TargetKey::new(TargetId("api".into()), "web-vitals", "uptime"),
            at: Utc::now() - Duration::seconds(seconds_ago),
            outcome,
            latency: None,
            samples: Vec::new(),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn history_reasons_are_the_readable_text_status_shows() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    record(
        &store,
        20,
        Outcome::Down {
            reason: DownReason::ConnectRefused,
        },
    )
    .await;
    record(
        &store,
        10,
        Outcome::Down {
            reason: DownReason::Check("certificate expires in 3 days".into()),
        },
    )
    .await;
    record(
        &store,
        0,
        Outcome::Unmeasured {
            reason: "could not build the HTTP client".into(),
        },
    )
    .await;

    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TwoMetricPlugin)];
    let app = test_router_with(store, vec![sample_target()], plugins, None);
    let res = test_get(
        &app,
        "/api/targets/api/history?plugin=web-vitals&metric=uptime",
    )
    .await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let body: Value = res.json();
    let reasons: Vec<&str> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["reason"].as_str().unwrap())
        .collect();

    // Newest first.
    assert_eq!(
        reasons,
        vec![
            "could not build the HTTP client".to_string(),
            DownReason::Check("certificate expires in 3 days".into()).to_string(),
            DownReason::ConnectRefused.to_string(),
        ]
    );
    assert!(
        !res.text().contains("\"kind\""),
        "no serialized DownReason may reach the history body: {}",
        res.text()
    );
}
