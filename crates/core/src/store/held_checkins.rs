//! Heartbeat check-ins the database refused, held in memory beside it.
//!
//! Rationale: when the database cannot take a write (a full disk, a
//! read-only volume), `/ping` answers 503 and the check-in is not stored.
//! The heartbeat reads check-ins through `Store::checkin`, so a forgotten
//! one reads as a missed check-in once `period + grace` passes, and the
//! failure count held in memory (`held::HeldStates`) carries that to a Down
//! alarm for a job that did check in: BEACON's own fault reported as an
//! outage. `SqliteStore` keeps here, per token, the first refused
//! check-in's time, the latest refused Ok, and the latest refused Fail with
//! its reason, and `checkin` lays them over the row. A refused `/fail` is
//! held the same way, so the job's own failure report still reads Down.
//!
//! Nothing is ever removed. Each is a true check-in BEACON received, the
//! later-of rule makes a newer stored one win, and there is at most one
//! entry per token. The map dies with the process: after a restart only
//! the stored check-ins are known.
//!
//! Times are cut to the milliseconds the `checkins` table stores, so a
//! held check-in reads back as the stored one would have.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, SubsecRound, Utc};

use crate::store::{CheckInKind, CheckInRow};

/// The check-ins the database refused, by token hash.
pub(crate) struct HeldCheckIns {
    tokens: Mutex<HashMap<String, Refused>>,
}

/// One token's refused check-ins.
#[derive(Clone)]
struct Refused {
    /// The first refused check-in's time: `first_seen` when there is no row.
    first: DateTime<Utc>,
    /// The latest refused Ok.
    last_ok: Option<DateTime<Utc>>,
    /// The latest refused Fail, with its reason.
    last_fail: Option<(DateTime<Utc>, Option<String>)>,
}

impl HeldCheckIns {
    pub(crate) fn new() -> Self {
        Self {
            tokens: Mutex::new(HashMap::new()),
        }
    }

    /// The database refused this check-in.
    pub(crate) fn refused(
        &self,
        token_hash: &str,
        kind: CheckInKind,
        reason: Option<&str>,
        at: DateTime<Utc>,
    ) {
        let at = at.trunc_subsecs(3);
        let mut tokens = self.lock();
        let held = tokens.entry(token_hash.to_string()).or_insert(Refused {
            first: at,
            last_ok: None,
            last_fail: None,
        });
        match kind {
            CheckInKind::Ok => held.last_ok = held.last_ok.max(Some(at)),
            CheckInKind::Fail => {
                if held.last_fail.as_ref().is_none_or(|(t, _)| at >= *t) {
                    held.last_fail = Some((at, reason.map(str::to_string)));
                }
            }
        }
    }

    /// `row` with the refused check-ins for `token_hash` laid over it: the
    /// later Ok, and the later Fail with its own reason. With no row, the
    /// held check-ins make one; with nothing held, `row` as it is.
    pub(crate) fn lay_over(&self, token_hash: &str, row: Option<CheckInRow>) -> Option<CheckInRow> {
        let Some(held) = self.lock().get(token_hash).cloned() else {
            return row;
        };
        let mut row = row.unwrap_or(CheckInRow {
            first_seen: held.first,
            last_ok: None,
            last_fail: None,
            fail_reason: None,
        });
        row.last_ok = row.last_ok.max(held.last_ok);
        if let Some((at, reason)) = held.last_fail {
            if row.last_fail.is_none_or(|stored| at > stored) {
                row.last_fail = Some(at);
                row.fail_reason = reason;
            }
        }
        Some(row)
    }

    /// The map, never held across an `await` or a database call.
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Refused>> {
        self.tokens.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use chrono::{TimeDelta, TimeZone};

    use super::*;

    fn at(ms: i64) -> DateTime<Utc> {
        Utc.timestamp_millis_opt(1_700_000_000_000 + ms).unwrap()
    }

    fn row(last_ok: Option<i64>, last_fail: Option<(i64, &str)>) -> CheckInRow {
        CheckInRow {
            first_seen: at(0),
            last_ok: last_ok.map(at),
            last_fail: last_fail.map(|(t, _)| at(t)),
            fail_reason: last_fail.map(|(_, r)| r.to_string()),
        }
    }

    #[test]
    fn nothing_held_answers_the_row_as_it_is() {
        let held = HeldCheckIns::new();
        held.refused("other", CheckInKind::Ok, None, at(9_000));
        let stored = Some(row(Some(1_000), Some((2_000, "disk full"))));
        assert_eq!(held.lay_over("a", stored.clone()), stored);
        assert_eq!(held.lay_over("a", None), None);
    }

    #[test]
    fn with_no_row_the_first_refused_check_in_is_first_seen() {
        let held = HeldCheckIns::new();
        held.refused("a", CheckInKind::Fail, Some("boom"), at(1_000));
        held.refused("a", CheckInKind::Ok, None, at(3_000));
        assert_eq!(
            held.lay_over("a", None),
            Some(CheckInRow {
                first_seen: at(1_000),
                last_ok: Some(at(3_000)),
                last_fail: Some(at(1_000)),
                fail_reason: Some("boom".into()),
            })
        );
    }

    #[test]
    fn the_later_of_each_kind_wins() {
        let held = HeldCheckIns::new();
        held.refused("a", CheckInKind::Ok, None, at(5_000));
        held.refused("a", CheckInKind::Fail, Some("held"), at(1_000));
        let laid = held
            .lay_over("a", Some(row(Some(2_000), Some((4_000, "stored")))))
            .unwrap();
        assert_eq!(laid.first_seen, at(0), "the row keeps its first_seen");
        assert_eq!(laid.last_ok, Some(at(5_000)), "the held Ok is later");
        assert_eq!(
            (laid.last_fail, laid.fail_reason.as_deref()),
            (Some(at(4_000)), Some("stored")),
            "the stored Fail is later and keeps its reason"
        );

        held.refused("a", CheckInKind::Fail, None, at(6_000));
        let laid = held
            .lay_over("a", Some(row(Some(9_000), Some((4_000, "stored")))))
            .unwrap();
        assert_eq!(laid.last_ok, Some(at(9_000)), "the stored Ok is later");
        assert_eq!(
            (laid.last_fail, laid.fail_reason),
            (Some(at(6_000)), None),
            "the held Fail is later and carries its own (absent) reason"
        );
    }

    #[test]
    fn an_earlier_refusal_never_replaces_a_later_one() {
        let held = HeldCheckIns::new();
        held.refused("a", CheckInKind::Ok, None, at(5_000));
        held.refused("a", CheckInKind::Ok, None, at(1_000));
        held.refused("a", CheckInKind::Fail, Some("late"), at(5_000));
        held.refused("a", CheckInKind::Fail, Some("early"), at(1_000));
        let laid = held.lay_over("a", None).unwrap();
        assert_eq!(laid.first_seen, at(5_000), "first refused, as received");
        assert_eq!(laid.last_ok, Some(at(5_000)));
        assert_eq!(laid.fail_reason.as_deref(), Some("late"));
    }

    #[test]
    fn times_keep_the_stored_milliseconds() {
        let held = HeldCheckIns::new();
        held.refused(
            "a",
            CheckInKind::Ok,
            None,
            at(1_234) + TimeDelta::microseconds(999),
        );
        let laid = held.lay_over("a", None).unwrap();
        assert_eq!(
            (laid.first_seen, laid.last_ok),
            (at(1_234), Some(at(1_234)))
        );
    }
}
