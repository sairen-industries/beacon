//! `beacon replay` splits an analyst's episodes by the cause of the nearest
//! diagnosed incident of the target, so false-positive candidates can be
//! told apart by category.
//!
//! Rationale (slice 20, spec "Replay"): the cause verifier stores a cause on
//! each incident it diagnoses. Replay reads those stored causes and never
//! invents one: history from before the verifier has no diagnosis and stays
//! `"uncategorised"`, even beside a recorded Down.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::cause::CAUSE_VERIFIER_ID;
use beacon_core::diagnosis::{Cause, IncidentRef, Verdict};
use beacon_core::domain::{
    AnalystStatus, DownReason, Outcome, ProbeResult, Severity, Signal, Target, TargetId, TargetKey,
};
use beacon_core::plugin::{Analyst, Measurement, Metric, Plugin, Sample, UiManifest};
use beacon_core::replay::{replay, ReplayError, ReplayOptions};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{DateTime, Duration as Chrono, TimeZone, Utc};

/// Signals whenever x > 100; ready after 10 observations.
#[derive(Default)]
struct Spike {
    seen: u64,
}

#[async_trait]
impl Analyst for Spike {
    fn id(&self) -> &str {
        "spike"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.seen += 1;
        if s[0] > 100.0 {
            vec![Signal {
                analyst_id: "spike".into(),
                severity: Severity::Info,
                summary: format!("x={}", s[0]),
                detail: None,
            }]
        } else {
            vec![]
        }
    }
    fn status(&self, _t: &TargetId) -> AnalystStatus {
        if self.seen >= 10 {
            AnalystStatus::Ready
        } else {
            AnalystStatus::Learning {
                seen: self.seen,
                needed: 10,
            }
        }
    }
}

/// A metric that is not an availability metric, so no probe is excluded
/// and every episode the history holds is raised.
struct M;

#[async_trait]
impl Metric for M {
    fn id(&self) -> &str {
        "m"
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn samples(&self) -> &[Sample] {
        const { &[Sample::count("x")] }
    }
    async fn probe(&self, _t: &Target) -> Measurement {
        unreachable!("replay never probes")
    }
}

struct TestPlugin;

impl Plugin for TestPlugin {
    fn id(&self) -> &str {
        "p"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(M)]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![Box::new(Spike::default())]
    }
    fn ui(&self) -> UiManifest {
        UiManifest {
            plugin_id: "p".into(),
            nav_label: "P".into(),
            settings_schema: vec![],
            target_kinds: Vec::new(),
        }
    }
}

fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![Arc::new(TestPlugin)]
}

fn t0() -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000, 0).unwrap()
}

fn at(secs: i64) -> DateTime<Utc> {
    t0() + Chrono::seconds(secs)
}

fn key(target: &str) -> TargetKey {
    TargetKey::new(TargetId(target.into()), "p", "m")
}

/// Four hours of `x` on `shop` every minute: 10, except a spike of 500 at
/// each of `spikes` (seconds after t0), each its own episode.
async fn history(store: &SqliteStore, spikes: &[i64]) {
    for secs in (0..=4 * 3_600).step_by(60) {
        let x = if spikes.contains(&secs) { 500.0 } else { 10.0 };
        store
            .record(&ProbeResult {
                key: key("shop"),
                at: at(secs),
                outcome: Outcome::Up { status: 200 },
                latency: None,
                samples: vec![("x".into(), x)],
            })
            .await
            .unwrap();
    }
}

/// A finished cause-verifier diagnosis of `target`'s incident that started
/// `secs` after t0.
async fn diagnosed(store: &SqliteStore, target: &str, secs: i64, cause: Cause) {
    diagnosed_by(store, target, secs, CAUSE_VERIFIER_ID, cause).await;
}

/// The incident of `target` that started `secs` after t0.
fn incident(target: &str, secs: i64) -> IncidentRef {
    IncidentRef {
        key: key(target),
        started_at: at(secs),
    }
}

/// A finished diagnosis by `diagnoser` of `target`'s incident that started
/// `secs` after t0.
async fn diagnosed_by(store: &SqliteStore, target: &str, secs: i64, diagnoser: &str, cause: Cause) {
    let incident = incident(target, secs);
    assert!(store
        .open_diagnosis(&incident, diagnoser, at(secs))
        .await
        .unwrap());
    store
        .finish_diagnosis(
            &incident,
            diagnoser,
            &Verdict {
                cause,
                evidence: vec![],
                explained_by: None,
                shared_with: vec![],
                planned_until: None,
            },
        )
        .await
        .unwrap();
}

fn counts(pairs: &[(&str, u32)]) -> BTreeMap<String, u32> {
    pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

/// Episode A (1 h) has a crash 10 min before it and a clean stop 20 min
/// after it: the nearest, the crash, names it. Episode B (3 h) has only a
/// crash 40 min before it (outside the 30 min window) and another target's
/// clean stop at the same moment, so it stays uncategorised.
#[tokio::test]
async fn episodes_near_a_diagnosed_crash_are_counted_as_crash() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    {
        let store = SqliteStore::open(&path).unwrap();
        history(&store, &[3_600, 3 * 3_600]).await;
        diagnosed(&store, "shop", 3_600 - 600, Cause::Crash).await;
        diagnosed(&store, "shop", 3_600 + 1_200, Cause::CleanStop).await;
        diagnosed(&store, "shop", 3 * 3_600 - 2_400, Cause::Crash).await;
        diagnosed(&store, "other", 3 * 3_600, Cause::CleanStop).await;
    }

    let report = replay(&path, &plugins(), &ReplayOptions::default())
        .await
        .unwrap();

    let a = &report.targets[0].analysts[0];
    assert_eq!(a.episodes.len(), 2, "{a:?}");
    assert_eq!(
        a.by_cause,
        counts(&[("crash", 1), ("uncategorised", 1)]),
        "{a:?}"
    );
}

/// History with no diagnosis is uncategorised, even when a recorded Down
/// explains the episode: replay never infers a cause from probe outcomes.
#[tokio::test]
async fn history_before_the_verifier_is_uncategorised() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    {
        let store = SqliteStore::open(&path).unwrap();
        history(&store, &[3_600, 3 * 3_600]).await;
        store
            .record(&ProbeResult {
                key: key("shop"),
                at: at(3_600 + 30),
                outcome: Outcome::Down {
                    reason: DownReason::ConnectRefused,
                },
                latency: None,
                samples: vec![],
            })
            .await
            .unwrap();
    }

    let report = replay(&path, &plugins(), &ReplayOptions::default())
        .await
        .unwrap();

    let a = &report.targets[0].analysts[0];
    assert_eq!(a.episodes.len(), 2, "{a:?}");
    assert_eq!(a.explained, 1, "the Down explains episode A: {a:?}");
    assert_eq!(a.by_cause, counts(&[("uncategorised", 2)]), "{a:?}");
}

/// A stored verdict this build cannot read, bad JSON or a cause tag it does
/// not know, fails the whole replay: replay never guesses a cause, and a
/// split that silently dropped a row would undercount that cause.
#[tokio::test]
async fn an_unreadable_verdict_fails_the_replay() {
    for verdict in ["not json", r#"{"cause":"gremlins"}"#] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.db");
        {
            let store = SqliteStore::open(&path).unwrap();
            history(&store, &[3_600]).await;
            diagnosed(&store, "shop", 3_600 - 600, Cause::Crash).await;
        }
        let conn = rusqlite::Connection::open(&path).unwrap();
        let changed = conn
            .execute("UPDATE diagnoses SET verdict = ?1", [verdict])
            .unwrap();
        assert_eq!(changed, 1);
        drop(conn);

        let result = replay(&path, &plugins(), &ReplayOptions::default()).await;

        match result {
            Err(ReplayError::Query(msg)) => {
                assert!(msg.contains("unreadable verdict"), "{verdict}: {msg}")
            }
            other => panic!("{verdict}: expected a Query error, got {other:?}"),
        }
    }
}

/// Only the cause verifier's diagnoses name a cause: another diagnoser's
/// verdict on an incident right beside the episode is ignored.
#[tokio::test]
async fn another_diagnosers_verdict_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    {
        let store = SqliteStore::open(&path).unwrap();
        history(&store, &[3_600]).await;
        diagnosed_by(&store, "shop", 3_600 - 600, "someone-else", Cause::Crash).await;
    }

    let report = replay(&path, &plugins(), &ReplayOptions::default())
        .await
        .unwrap();

    let a = &report.targets[0].analysts[0];
    assert_eq!(a.episodes.len(), 1, "{a:?}");
    assert_eq!(a.by_cause, counts(&[("uncategorised", 1)]), "{a:?}");
}

/// A diagnosis still pending has no cause yet, so the episode beside it
/// stays uncategorised and the replay still runs.
#[tokio::test]
async fn an_episode_next_to_a_pending_diagnosis_is_uncategorised() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r.db");
    {
        let store = SqliteStore::open(&path).unwrap();
        history(&store, &[3_600]).await;
        assert!(store
            .open_diagnosis(&incident("shop", 3_600 - 600), CAUSE_VERIFIER_ID, at(3_000))
            .await
            .unwrap());
    }

    let report = replay(&path, &plugins(), &ReplayOptions::default())
        .await
        .unwrap();

    let a = &report.targets[0].analysts[0];
    assert_eq!(a.episodes.len(), 1, "{a:?}");
    assert_eq!(a.by_cause, counts(&[("uncategorised", 1)]), "{a:?}");
}
