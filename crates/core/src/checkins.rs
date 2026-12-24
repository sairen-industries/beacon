//! The seam a heartbeat plugin reads check-ins through.
//!
//! Rationale: the `/ping` endpoint writes check-ins to the store, and the
//! heartbeat plugin judges them. The plugin must never hold the store (it
//! could then read or write anything) or the router, so it sees only this
//! one-method trait. `StoreCheckIns` implements it over the store for the
//! running server, and adds the daemon's start time to every read: a
//! check-in sent while BEACON was down never reached the store, so the
//! plugin needs to know since when an absent check-in means anything.
//! `DetachedCheckIns` serves callers that load plugins but
//! never probe (replay, the generated-file checks), and fails every read so
//! a probe through it by mistake reads as unmeasured, never as a verdict.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::domain::HeartbeatToken;
use crate::store::{Store, StoreError};

/// What a heartbeat's job last reported.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckInFacts {
    /// When the token was first seen, by a check-in or by the first read.
    pub first_seen: DateTime<Utc>,
    /// The latest `/ping/<token>`, if any.
    pub last_ok: Option<DateTime<Utc>>,
    /// The latest `/ping/<token>/fail`, with the reason it sent, if any.
    pub last_fail: Option<(DateTime<Utc>, Option<String>)>,
    /// When this run of BEACON started: check-ins before it may have been
    /// sent and lost, so a missed deadline counts only from here.
    pub listening_since: DateTime<Utc>,
}

/// A check-in read that failed: BEACON's own fault, never the job's.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct CheckInError(pub String);

/// The seam a heartbeat plugin reads check-ins through.
#[async_trait]
pub trait CheckIns: Send + Sync {
    /// The facts for `token`, noting `now` as first seen if it has none.
    async fn read(
        &self,
        token: &HeartbeatToken,
        now: DateTime<Utc>,
    ) -> Result<CheckInFacts, CheckInError>;
}

/// `CheckIns` over the store: `checkin`, then `note_first_seen` when absent.
/// Every read carries `started` as its `listening_since`.
pub struct StoreCheckIns {
    store: Arc<dyn Store>,
    started: DateTime<Utc>,
}

impl StoreCheckIns {
    /// `started` is the daemon's start time for this run, taken once.
    pub fn new(store: Arc<dyn Store>, started: DateTime<Utc>) -> Self {
        Self { store, started }
    }
}

#[async_trait]
impl CheckIns for StoreCheckIns {
    async fn read(
        &self,
        token: &HeartbeatToken,
        now: DateTime<Utc>,
    ) -> Result<CheckInFacts, CheckInError> {
        let hash = token.hash();
        let error = |e: StoreError| CheckInError(e.to_string());
        // Writes only when the row is absent: a token that has checked in,
        // or was read before, already has its first-seen time.
        match self.store.checkin(&hash).await.map_err(error)? {
            Some(row) => Ok(CheckInFacts {
                first_seen: row.first_seen,
                last_ok: row.last_ok,
                last_fail: row.last_fail.map(|at| (at, row.fail_reason)),
                listening_since: self.started,
            }),
            None => Ok(CheckInFacts {
                first_seen: self
                    .store
                    .note_first_seen(&hash, now)
                    .await
                    .map_err(error)?,
                last_ok: None,
                last_fail: None,
                listening_since: self.started,
            }),
        }
    }
}

/// For callers that load plugins but never probe (replay, generated files):
/// every read is `Err("no check-in store attached")`.
pub struct DetachedCheckIns;

#[async_trait]
impl CheckIns for DetachedCheckIns {
    async fn read(
        &self,
        _token: &HeartbeatToken,
        _now: DateTime<Utc>,
    ) -> Result<CheckInFacts, CheckInError> {
        Err(CheckInError("no check-in store attached".into()))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::store::CheckInKind;
    use crate::testing::FakeStore;

    fn token() -> HeartbeatToken {
        HeartbeatToken::parse("q3M1x0y7Vb2dQeFhK9sTzA").unwrap()
    }

    fn at(ms: i64) -> DateTime<Utc> {
        Utc.timestamp_millis_opt(1_700_000_000_000 + ms).unwrap()
    }

    #[tokio::test]
    async fn read_notes_first_seen_once_and_reports_the_facts() {
        let store = Arc::new(FakeStore::new());
        let started = at(-3_600_000);
        let checkins = StoreCheckIns::new(store.clone(), started);

        let first = checkins.read(&token(), at(0)).await.unwrap();
        assert_eq!(
            first,
            CheckInFacts {
                first_seen: at(0),
                last_ok: None,
                last_fail: None,
                listening_since: started,
            },
            "a token with no row is first seen now, since the daemon's start"
        );

        let again = checkins.read(&token(), at(60_000)).await.unwrap();
        assert_eq!(again.first_seen, at(0), "the first read's time is kept");

        store
            .record_checkin(&token().hash(), CheckInKind::Ok, None, at(70_000))
            .await
            .unwrap();
        store
            .record_checkin(
                &token().hash(),
                CheckInKind::Fail,
                Some("disk full"),
                at(80_000),
            )
            .await
            .unwrap();

        let facts = checkins.read(&token(), at(90_000)).await.unwrap();
        assert_eq!(
            facts,
            CheckInFacts {
                first_seen: at(0),
                last_ok: Some(at(70_000)),
                last_fail: Some((at(80_000), Some("disk full".into()))),
                listening_since: started,
            },
            "a token with a row reads the daemon's start too"
        );
    }

    #[tokio::test]
    async fn a_store_failure_is_a_checkin_error() {
        let store = Arc::new(FakeStore::new());
        store.fail_checkin();
        let expected = StoreError::Query("checkins".into(), "scripted failure".into());
        let checkins = StoreCheckIns::new(store, at(0));

        let err = checkins.read(&token(), at(0)).await.unwrap_err();

        assert_eq!(err, CheckInError(expected.to_string()));
    }

    #[tokio::test]
    async fn detached_reads_fail() {
        let err = DetachedCheckIns.read(&token(), at(0)).await.unwrap_err();

        assert_eq!(err, CheckInError("no check-in store attached".into()));
    }
}
