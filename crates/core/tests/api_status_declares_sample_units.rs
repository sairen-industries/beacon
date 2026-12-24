//! `/api/status` carries each declared sample's unit and label, and the
//! series endpoint still checks a sample by its name.
//!
//! Rationale (row 12.7): the dashboard formats and labels a sample from what
//! its plugin declares, so the declaration must reach the API whole. The
//! stored name stays the key everywhere else.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{Outcome, Target};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest, Unit};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, StubPlugin};
use serde_json::{json, Value};

/// A metric "disk" declaring one sample, `free_bytes`, in bytes.
struct Disk;

#[async_trait]
impl Metric for Disk {
    fn id(&self) -> &str {
        "disk"
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn samples(&self) -> &[Sample] {
        const { &[Sample::new("free_bytes", Unit::Bytes, "Disk free")] }
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: None,
            samples: Vec::new(),
        }
    }
}

/// A plugin "p" holding only `Disk`.
struct P;

impl Plugin for P {
    fn id(&self) -> &str {
        "p"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(Disk)]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

/// The router over plugin `P` and the target `api`, with its store's
/// directory kept alive beside it.
fn app() -> (tempfile::TempDir, axum::Router) {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
    let router = test_router_with(store, vec![sample_target()], vec![Arc::new(P)], None);
    (dir, router)
}

#[tokio::test]
async fn status_carries_each_samples_unit_and_label() {
    let (_dir, app) = app();
    let body: Value = test_get(&app, "/api/status").await.json();
    assert_eq!(body[0]["metrics"][0]["metric"], "disk", "{body}");
    assert_eq!(
        body[0]["metrics"][0]["declared_samples"],
        json!([{"name": "free_bytes", "unit": "bytes", "label": "Disk free"}]),
        "{body}"
    );
}

#[tokio::test]
async fn series_still_checks_the_sample_by_name() {
    let (_dir, app) = app();
    let res = test_get(
        &app,
        "/api/targets/api/series?plugin=p&metric=disk&sample=free_bytes&range=24h",
    )
    .await;
    assert_eq!(res.status(), 200, "a declared name: {}", res.text());

    let res = test_get(
        &app,
        "/api/targets/api/series?plugin=p&metric=disk&sample=nope&range=24h",
    )
    .await;
    assert_eq!(res.status(), 400, "an undeclared name: {}", res.text());
    let text = res.text();
    assert!(
        text.contains("allowed: free_bytes"),
        "names the allowed sample by name: {text}"
    );
}
