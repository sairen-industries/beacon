//! The previous reading per target, for counter-based metrics.
//!
//! Rationale (spec §4): a counter says nothing on its own; `cpu`,
//! `disk_io` and `traffic` judge the change between two scrapes. Each
//! keeps its last reading per target here, in memory only: after a
//! restart, an edit that changes what was read (the URL, or `traffic`'s
//! counter or status label) or a failed scrape, the next reading is a
//! first sample, which waits for a second rather than being judged
//! against a stale one. `forget` drops a stopped target's reading, so the map holds
//! only running targets.
//!
//! An edit keeps the target's id (its name), and core re-spawns an edited
//! target's tasks without calling `forget`, so each reading carries its
//! source: what was scraped and summed (the URL, and for `traffic` its
//! counter and status label). A reading from another source is no
//! previous reading, so repointing a target at another host never pairs
//! one host's counters with the other's. An edit that leaves the source
//! alone (a threshold) keeps the reading, which is still the same
//! counter's.

use std::collections::HashMap;
use std::sync::Mutex;

use beacon_core::domain::TargetId;
use chrono::{DateTime, Utc};

/// The previous reading per target, for counter-based metrics.
#[derive(Debug)]
pub struct Readings<T> {
    last: Mutex<HashMap<TargetId, Reading<T>>>,
}

/// One reading, with the source it was read from.
#[derive(Debug)]
struct Reading<T> {
    source: String,
    at: DateTime<Utc>,
    value: T,
}

impl<T: Clone> Default for Readings<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone> Readings<T> {
    pub fn new() -> Self {
        Self {
            last: Mutex::new(HashMap::new()),
        }
    }

    /// Store `value`, read from `source` at `at`, and return the previous
    /// (at, value) when it was read from the same source.
    pub fn swap(
        &self,
        target: &TargetId,
        source: &str,
        at: DateTime<Utc>,
        value: T,
    ) -> Option<(DateTime<Utc>, T)> {
        let reading = Reading {
            source: source.to_string(),
            at,
            value,
        };
        self.lock()
            .insert(target.clone(), reading)
            .filter(|prev| prev.source == source)
            .map(|prev| (prev.at, prev.value))
    }

    /// Drop the reading (after a failed scrape, so the next is a first sample).
    pub fn clear(&self, target: &TargetId) {
        self.lock().remove(target);
    }

    /// Drop a stopped target's reading, so the map holds running targets only.
    pub fn forget(&self, target: &TargetId) {
        self.lock().remove(target);
    }

    /// The map; a poisoned lock still holds whole readings, as each
    /// operation is one map call.
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<TargetId, Reading<T>>> {
        self.last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000 + secs, 0).unwrap()
    }

    const A: &str = "http://a.internal:9100/metrics";

    #[test]
    fn swap_returns_the_previous() {
        let readings: Readings<u32> = Readings::new();
        let db = TargetId("db".into());
        let web = TargetId("web".into());

        assert_eq!(readings.swap(&db, A, at(0), 1), None, "a first sample");
        assert_eq!(readings.swap(&db, A, at(30), 2), Some((at(0), 1)));
        assert_eq!(readings.swap(&db, A, at(60), 3), Some((at(30), 2)));

        // Per target: another target's reading is its own.
        assert_eq!(readings.swap(&web, A, at(60), 7), None);
        assert_eq!(readings.swap(&db, A, at(90), 4), Some((at(60), 3)));
        assert_eq!(readings.swap(&web, A, at(90), 8), Some((at(60), 7)));
    }

    #[test]
    fn clear_and_forget() {
        let readings: Readings<u32> = Readings::new();
        let db = TargetId("db".into());
        let web = TargetId("web".into());
        readings.swap(&db, A, at(0), 1);
        readings.swap(&web, A, at(0), 5);

        readings.clear(&db);
        assert_eq!(
            readings.swap(&db, A, at(30), 2),
            None,
            "cleared: the next reading is a first sample"
        );
        assert_eq!(readings.swap(&db, A, at(60), 3), Some((at(30), 2)));

        readings.forget(&db);
        assert_eq!(readings.swap(&db, A, at(90), 4), None, "forgotten");

        // Neither touched the other target.
        assert_eq!(readings.swap(&web, A, at(90), 6), Some((at(0), 5)));
    }
}
