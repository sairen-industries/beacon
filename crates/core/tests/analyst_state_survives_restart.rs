//! An analyst's learned state is saved by its host and restored after a
//! restart, and a bad checkpoint never blocks or breaks the analyst.
//!
//! Rationale (row 3.5): a stateful analyst may need hundreds of samples to
//! warm up. A restart that relearns from zero costs hours of silence.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::analyst_host::{AnalystHost, AnalystSlot, HostConfig};
use beacon_core::api::test_get;
use beacon_core::api::test_support::test_router_with_supervisor;
use beacon_core::domain::{
    AnalystStatus, Outcome, ProbeResult, Signal, Target, TargetId, TargetKey,
};
use beacon_core::plugin::{Analyst, Checkpoint, Measurement, Metric, Sample};
use beacon_core::status_board::AnalystStatusBoard;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::supervisor::{AnalystFactory, MetricFactory, Supervisor};
use beacon_core::testing::sample_target;
use chrono::Utc;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// Counts observations; its checkpoint is the count as text, format 1.
struct Counter {
    seen: u64,
    restored: Arc<Mutex<Option<u64>>>,
    panic_on_restore: bool,
}

#[async_trait]
impl Analyst for Counter {
    fn id(&self) -> &str {
        "counter"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.seen += 1;
        vec![]
    }
    fn checkpoint(&self, _t: &TargetId) -> Option<Checkpoint> {
        Some(Checkpoint {
            format: 1,
            bytes: self.seen.to_string().into_bytes(),
        })
    }
    fn restore(&mut self, _t: &TargetId, cp: &Checkpoint) -> Result<(), String> {
        if self.panic_on_restore {
            panic!("restore exploded");
        }
        if cp.format != 1 {
            return Err(format!("unknown format {}", cp.format));
        }
        let n: u64 = std::str::from_utf8(&cp.bytes)
            .map_err(|e| e.to_string())?
            .parse()
            .map_err(|e: std::num::ParseIntError| e.to_string())?;
        self.seen = n;
        *self.restored.lock().unwrap() = Some(n);
        Ok(())
    }
    fn steps(&self, _t: &TargetId) -> u64 {
        self.seen
    }
}

fn counter(restored: &Arc<Mutex<Option<u64>>>, panic_on_restore: bool) -> Vec<AnalystSlot> {
    vec![AnalystSlot::Run {
        plugin_id: "p".into(),
        analyst: Box::new(Counter {
            seen: 0,
            restored: Arc::clone(restored),
            panic_on_restore,
        }),
    }]
}

/// Counts observations under its own id, so it shares a host with a
/// `Counter` without sharing its checkpoint.
struct Bystander {
    seen: u64,
}

#[async_trait]
impl Analyst for Bystander {
    fn id(&self) -> &str {
        "bystander"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.seen += 1;
        vec![]
    }
    fn checkpoint(&self, _t: &TargetId) -> Option<Checkpoint> {
        Some(Checkpoint {
            format: 1,
            bytes: self.seen.to_string().into_bytes(),
        })
    }
    fn restore(&mut self, _t: &TargetId, _cp: &Checkpoint) -> Result<(), String> {
        Ok(())
    }
    fn steps(&self, _t: &TargetId) -> u64 {
        self.seen
    }
}

fn result() -> ProbeResult {
    ProbeResult {
        key: TargetKey::new(TargetId("t".into()), "p", "m"),
        at: Utc::now(),
        outcome: Outcome::Up { status: 200 },
        latency: None,
        samples: vec![("x".into(), 1.0)],
    }
}

fn fast() -> HostConfig {
    HostConfig {
        save_every: Duration::from_millis(50),
        ..HostConfig::default()
    }
}

#[tokio::test]
async fn state_saved_before_a_restart_is_restored_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.db");
    let restored = Arc::new(Mutex::new(None));
    {
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
        let host = AnalystHost::spawn(
            TargetId("t".into()),
            counter(&restored, false),
            BTreeSet::new(),
            store,
            AnalystStatusBoard::default(),
            fast(),
            &CancellationToken::new(),
        );
        for _ in 0..7 {
            host.feed().offer(&result());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        host.stop().await; // saves on stop
    }
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
    let host = AnalystHost::spawn(
        TargetId("t".into()),
        counter(&restored, false),
        BTreeSet::new(),
        store,
        AnalystStatusBoard::default(),
        fast(),
        &CancellationToken::new(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    host.stop().await;
    assert_eq!(
        *restored.lock().unwrap(),
        Some(7),
        "the restarted analyst must resume from 7 observations"
    );
}

#[tokio::test]
async fn the_timer_saves_without_a_stop() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
    let restored = Arc::new(Mutex::new(None));
    let host = AnalystHost::spawn(
        TargetId("t".into()),
        counter(&restored, false),
        BTreeSet::new(),
        Arc::clone(&store),
        AnalystStatusBoard::default(),
        fast(),
        &CancellationToken::new(),
    );
    host.feed().offer(&result());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let cp = store
        .load_analyst_state(&TargetId("t".into()), "p", "counter")
        .await
        .unwrap();
    host.stop().await;
    assert_eq!(
        cp.map(|c| c.bytes),
        Some(b"1".to_vec()),
        "a periodic save must land while the host runs"
    );
}

#[tokio::test]
async fn a_corrupt_or_foreign_checkpoint_starts_fresh_and_keeps_running() {
    for bad in [
        Checkpoint {
            format: 1,
            bytes: b"not a number".to_vec(),
        },
        Checkpoint {
            format: 99,
            bytes: b"5".to_vec(),
        },
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
        store
            .save_analyst_state(&TargetId("t".into()), "p", "counter", &bad, 5, Utc::now())
            .await
            .unwrap();
        let restored = Arc::new(Mutex::new(None));
        let host = AnalystHost::spawn(
            TargetId("t".into()),
            counter(&restored, false),
            BTreeSet::new(),
            Arc::clone(&store),
            AnalystStatusBoard::default(),
            fast(),
            &CancellationToken::new(),
        );
        host.feed().offer(&result());
        tokio::time::sleep(Duration::from_millis(200)).await;
        host.stop().await;
        assert_eq!(*restored.lock().unwrap(), None);
        let cp = store
            .load_analyst_state(&TargetId("t".into()), "p", "counter")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            cp.bytes,
            b"1".to_vec(),
            "the analyst started fresh and kept observing and saving"
        );
    }
}

#[tokio::test]
async fn a_panicking_restore_is_contained() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
    store
        .save_analyst_state(
            &TargetId("t".into()),
            "p",
            "counter",
            &Checkpoint {
                format: 1,
                bytes: b"3".to_vec(),
            },
            3,
            Utc::now(),
        )
        .await
        .unwrap();
    let restored = Arc::new(Mutex::new(None));
    let host = AnalystHost::spawn(
        TargetId("t".into()),
        counter(&restored, true)
            .into_iter()
            .chain([AnalystSlot::Run {
                plugin_id: "p".into(),
                analyst: Box::new(Bystander { seen: 0 }),
            }])
            .collect(),
        BTreeSet::new(),
        Arc::clone(&store),
        AnalystStatusBoard::default(),
        fast(),
        &CancellationToken::new(),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    host.feed().offer(&result());
    tokio::time::sleep(Duration::from_millis(200)).await;
    let bystander = store
        .load_analyst_state(&TargetId("t".into()), "p", "bystander")
        .await
        .unwrap();
    host.stop().await; // must return: the panic did not take the host down
    assert_eq!(
        bystander.map(|c| c.bytes),
        Some(b"1".to_vec()),
        "the host loop must survive the panic: another analyst keeps observing and saving"
    );
}

#[tokio::test]
async fn prune_ages_out_state_that_has_not_been_saved_recently() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("s.db")).unwrap();
    let cp = Checkpoint {
        format: 1,
        bytes: b"1".to_vec(),
    };
    store
        .save_analyst_state(
            &TargetId("gone".into()),
            "p",
            "a",
            &cp,
            1,
            Utc::now() - chrono::Duration::days(100),
        )
        .await
        .unwrap();
    store
        .save_analyst_state(&TargetId("live".into()), "p", "a", &cp, 1, Utc::now())
        .await
        .unwrap();
    store.prune(Duration::from_secs(90 * 86_400)).await.unwrap();
    assert!(store
        .load_analyst_state(&TargetId("gone".into()), "p", "a")
        .await
        .unwrap()
        .is_none());
    assert!(store
        .load_analyst_state(&TargetId("live".into()), "p", "a")
        .await
        .unwrap()
        .is_some());
}

/// Emits one named sample every 15 ms.
struct Emits(Sample);

#[async_trait]
impl Metric for Emits {
    fn id(&self) -> &str {
        "m"
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(15)
    }
    fn samples(&self) -> &[Sample] {
        std::slice::from_ref(&self.0)
    }
    async fn probe(&self, _t: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: None,
            samples: vec![(self.0.name.into(), 1.0)],
        }
    }
}

fn emitting(sample: &'static str) -> MetricFactory {
    Arc::new(move |t: &Target| {
        let m: Arc<dyn Metric> = Arc::new(Emits(Sample::count(sample)));
        Ok(vec![(
            TargetKey::new(t.id.clone(), "p", "m"),
            m,
            Duration::from_millis(15),
        )])
    })
}

/// Counts observations of `x`, checkpoints the count and reports it as
/// learning progress, so a restored count shows on `/analysts`.
struct Remembers {
    seen: u64,
}

#[async_trait]
impl Analyst for Remembers {
    fn id(&self) -> &str {
        "remembers"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.seen += 1;
        vec![]
    }
    fn checkpoint(&self, _t: &TargetId) -> Option<Checkpoint> {
        Some(Checkpoint {
            format: 1,
            bytes: self.seen.to_string().into_bytes(),
        })
    }
    fn restore(&mut self, _t: &TargetId, cp: &Checkpoint) -> Result<(), String> {
        self.seen = std::str::from_utf8(&cp.bytes)
            .map_err(|e| e.to_string())?
            .parse()
            .map_err(|e: std::num::ParseIntError| e.to_string())?;
        Ok(())
    }
    fn status(&self, _t: &TargetId) -> AnalystStatus {
        AnalystStatus::Learning {
            seen: self.seen,
            needed: 1_000_000,
        }
    }
}

fn remembers() -> AnalystFactory {
    Arc::new(|_t: &Target| {
        vec![AnalystSlot::Run {
            plugin_id: "p".into(),
            analyst: Box::new(Remembers { seen: 0 }),
        }]
    })
}

/// The supervisor hands its `HostConfig` to every host it spawns: with a
/// fast `save_every`, learning is saved while the first daemon still runs,
/// and a second daemon on the same database shows it restored on
/// `/analysts` though the first was never shut down (a crash, not a stop).
#[tokio::test]
async fn a_supervisors_host_config_reaches_its_hosts_and_saves_before_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.db");
    let target = TargetId("api".into());

    let first_store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
    let first = Supervisor::new(
        Arc::clone(&first_store),
        vec![],
        emitting("x"),
        CancellationToken::new(),
    )
    .with_analyst_factory(remembers())
    .with_host_config(fast());
    first.apply(vec![sample_target()]).await;

    let mut saved = 0;
    for _ in 0..300 {
        if let Some(cp) = first_store
            .load_analyst_state(&target, "p", "remembers")
            .await
            .unwrap()
        {
            saved = std::str::from_utf8(&cp.bytes).unwrap().parse().unwrap();
            if saved >= 3 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        saved >= 3,
        "a periodic save must land while the first daemon runs; saved {saved}"
    );

    // The second daemon's metric emits only `y`, so its analyst never
    // observes: any progress it shows was restored.
    let second_store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
    let second = Arc::new(
        Supervisor::new(
            Arc::clone(&second_store),
            vec![],
            emitting("y"),
            CancellationToken::new(),
        )
        .with_analyst_factory(remembers()),
    );
    second.apply(vec![sample_target()]).await;
    let app = test_router_with_supervisor(
        second_store,
        vec![sample_target()],
        vec![],
        Arc::clone(&second),
    );
    let mut body = Value::Null;
    let mut seen = 0;
    for _ in 0..200 {
        body = test_get(&app, "/api/targets/api/analysts").await.json();
        seen = body
            .as_array()
            .and_then(|a| a.iter().find(|e| e["analyst"] == "remembers"))
            .and_then(|e| e["status"]["seen"].as_u64())
            .unwrap_or(0);
        if seen > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    second.shutdown().await;
    first.shutdown().await;
    assert!(
        seen >= saved,
        "the second daemon must resume from at least {saved} observations: {body}"
    );
}
