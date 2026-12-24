//! Counting uptime never holds the store for the whole count.
//!
//! Rationale (whole-branch finding 5): a probe's `load_state` runs on the
//! store's reader pool, beside every dashboard read. Uptime reads 30 days of
//! probes for every key, and retention keeps 90, so a count that held a
//! reader from first key to last would, with a few open dashboards, pin the
//! pool and delay every probe's verdict, and so its alert, by the whole
//! count. The count checks out one reader per key, so a probe's read waits
//! for at most one key's share, never the whole count. The fixture has
//! several keys and rows older than 30 days, which a one-key, 30-day fixture
//! never shows.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use beacon_core::domain::{TargetId, TargetKey};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{OutcomeCounts, Store};
use chrono::{DateTime, TimeZone, Utc};

const KEYS: usize = 8;
const STEP: i64 = 120;
const DAY: i64 = 86_400;

fn now() -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_002_800, 0).unwrap()
}

fn key(target: &str) -> TargetKey {
    TargetKey::new(TargetId(target.into()), "p", "m")
}

/// Every `STEP` seconds for 90 days, one probe per key (every 100th down),
/// plus a key whose probes all predate the 30-day window. Written with one
/// transaction on a second connection: half a million `record` calls would take
/// minutes.
fn fill(path: &Path, now: i64) {
    let mut conn = rusqlite::Connection::open(path).unwrap();
    let tx = conn.transaction().unwrap();
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO probe_results (target_id, plugin_id, metric_id, at, outcome)
                 VALUES (?1, 'p', 'm', ?2, ?3)",
            )
            .unwrap();
        let mut at = now - 90 * DAY;
        while at < now {
            let outcome = if (at / STEP) % 100 == 0 { "down" } else { "up" };
            for k in 0..KEYS {
                stmt.execute(rusqlite::params![format!("t{k}"), at, outcome])
                    .unwrap();
            }
            if at < now - 31 * DAY {
                stmt.execute(rusqlite::params!["gone", at, "up"]).unwrap();
            }
            at += STEP;
        }
    }
    tx.commit().unwrap();
}

/// The counts `fill` wrote for one key in the window starting `since`.
fn expected(now: i64, since: i64) -> OutcomeCounts {
    let mut c = OutcomeCounts::default();
    let mut at = now - 90 * DAY;
    while at < now {
        if at >= since {
            if (at / STEP) % 100 == 0 {
                c.down += 1;
            } else {
                c.up += 1;
            }
        }
        at += STEP;
    }
    c
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_probe_waits_for_at_most_one_key_of_an_uptime_count() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.db");
    let store = Arc::new(SqliteStore::open(&path).unwrap());
    let t = now().timestamp();
    fill(&path, t);

    // Counts are right across every key, and a key with nothing in the last
    // 30 days is left out, as before.
    let rows = store.uptime(now()).await.unwrap();
    let keys: Vec<_> = rows.iter().map(|r| r.key.target.0.clone()).collect();
    let want: Vec<_> = (0..KEYS).map(|k| format!("t{k}")).collect();
    assert_eq!(keys, want);
    for r in &rows {
        assert_eq!(r.day, expected(t, t - DAY), "{}", r.key);
        assert_eq!(r.week, expected(t, t - 7 * DAY), "{}", r.key);
        assert_eq!(r.month, expected(t, t - 30 * DAY), "{}", r.key);
    }

    // How long a count takes on its own, warm.
    let mut alone = Duration::MAX;
    for _ in 0..2 {
        let begun = Instant::now();
        store.uptime(now()).await.unwrap();
        alone = alone.min(begun.elapsed());
    }

    // A probe's state read issued a tenth of the way into a count.
    let counting = {
        let store = Arc::clone(&store);
        tokio::spawn(async move { store.uptime(now()).await.unwrap() })
    };
    tokio::time::sleep(alone / 10).await;
    let begun = Instant::now();
    store.load_state(&key("t0")).await.unwrap();
    let waited = begun.elapsed();
    counting.await.unwrap();

    // Holding the store for the whole count, the read waits about nine
    // tenths of it; per key, about one key's share (an eighth).
    assert!(
        waited < alone / 2,
        "load_state waited {waited:?} behind an uptime count that takes {alone:?} alone"
    );
}
