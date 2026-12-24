//! Repeated signals collapse into episodes.
//!
//! Rationale (row 3.9): an analyst that notices one unusual hour says so on
//! every probe of that hour, and 120 rows saying the same thing bury the one
//! fact worth reading. The first signal opens an episode, repeats extend it,
//! and it closes after a quiet gap of `EPISODE_GAP`. This is one pure
//! function shared by the live store and `beacon replay`, so the two cannot
//! disagree about what an episode is.

use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::domain::{Severity, Signal};

/// How long an analyst must stay quiet before its episode closes.
pub const EPISODE_GAP: Duration = Duration::from_secs(15 * 60);

/// One run of repeated signals from one analyst about one target.
#[derive(Clone, Debug, PartialEq)]
pub struct Episode {
    /// When the first signal of the episode was observed.
    pub first_at: DateTime<Utc>,
    /// When the latest signal of the episode was observed.
    pub last_at: DateTime<Utc>,
    /// How many signals the episode holds.
    pub count: u64,
    /// The worst severity seen in the episode.
    pub severity: Severity,
    /// The latest signal's summary.
    pub summary: String,
    /// The latest signal's detail.
    pub detail: Option<String>,
}

/// What the store must do with a new signal.
#[derive(Debug, PartialEq)]
pub enum EpisodeWrite {
    /// Replace the open episode with this one.
    Extend(Episode),
    /// Start a new episode.
    Open(Episode),
}

/// Fold `signal`, observed at `now`, into the analyst's open episode.
///
/// `open` is the analyst's latest episode for this target, if any. A signal
/// no more than `EPISODE_GAP` after its `last_at` extends it: the count
/// grows, the severity is the worst seen, and the words are the latest. A
/// clock that went backwards still extends, and never moves `last_at` back.
/// Anything later opens a new episode of one signal.
pub fn extend_or_open(open: Option<&Episode>, signal: &Signal, now: DateTime<Utc>) -> EpisodeWrite {
    if let Some(e) = open {
        let quiet = now.signed_duration_since(e.last_at);
        if quiet <= chrono::Duration::from_std(EPISODE_GAP).unwrap_or(chrono::Duration::MAX) {
            return EpisodeWrite::Extend(Episode {
                first_at: e.first_at,
                last_at: e.last_at.max(now),
                count: e.count + 1,
                severity: e.severity.max(signal.severity),
                summary: signal.summary.clone(),
                detail: signal.detail.clone(),
            });
        }
    }
    EpisodeWrite::Open(Episode {
        first_at: now,
        last_at: now,
        count: 1,
        severity: signal.severity,
        summary: signal.summary.clone(),
        detail: signal.detail.clone(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::domain::{Severity, Signal};
    use chrono::{Duration as Chrono, TimeZone, Utc};

    fn sig(sev: Severity, summary: &str) -> Signal {
        Signal {
            analyst_id: "a".into(),
            severity: sev,
            summary: summary.into(),
            detail: None,
        }
    }
    fn t(min: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000, 0).unwrap() + Chrono::minutes(min)
    }
    fn open_at(min: i64) -> Episode {
        Episode {
            first_at: t(0),
            last_at: t(min),
            count: 3,
            severity: Severity::Warning,
            summary: "old".into(),
            detail: None,
        }
    }

    #[test]
    fn with_nothing_open_a_signal_opens_an_episode() {
        let w = extend_or_open(None, &sig(Severity::Info, "s"), t(0));
        assert_eq!(
            w,
            EpisodeWrite::Open(Episode {
                first_at: t(0),
                last_at: t(0),
                count: 1,
                severity: Severity::Info,
                summary: "s".into(),
                detail: None
            })
        );
    }

    #[test]
    fn within_the_gap_it_extends_keeping_the_worst_severity_and_the_latest_words() {
        let w = extend_or_open(Some(&open_at(10)), &sig(Severity::Info, "new"), t(25));
        let EpisodeWrite::Extend(e) = w else {
            panic!("expected extend, got {w:?}")
        };
        assert_eq!((e.first_at, e.last_at, e.count), (t(0), t(25), 4));
        assert_eq!(
            e.severity,
            Severity::Warning,
            "an info repeat must not downgrade a warning episode"
        );
        assert_eq!(e.summary, "new");
    }

    #[test]
    fn exactly_at_the_gap_still_extends_and_past_it_opens() {
        assert!(matches!(
            extend_or_open(Some(&open_at(10)), &sig(Severity::Info, "s"), t(25)),
            EpisodeWrite::Extend(_)
        ));
        assert!(matches!(
            extend_or_open(Some(&open_at(10)), &sig(Severity::Info, "s"), t(26)),
            EpisodeWrite::Open(_)
        ));
    }

    #[test]
    fn a_clock_that_went_backwards_extends_without_moving_last_at_back() {
        let w = extend_or_open(Some(&open_at(10)), &sig(Severity::Info, "s"), t(5));
        let EpisodeWrite::Extend(e) = w else {
            panic!("{w:?}")
        };
        assert_eq!(e.last_at, t(10));
    }
}
