//! Keeps a target's outages out of what the analysts learn.
//!
//! Rationale (slice 20): an outage and the minutes after it are not normal,
//! so an analyst that learns from them shifts its idea of normal toward the
//! outage. Metrics run on their own intervals, so the exclusion is a time
//! window per target, not a round of probes. It opens on the first failing
//! probe of any availability metric (one that says whether the target is
//! there at all), whether or not the failure is ever confirmed, and it closes
//! a settling period after every availability metric of the target is back.
//! It works from outcomes alone, never from incidents or causes, so the live
//! analyst host and `beacon replay` derive the same windows from the same
//! probes. Excluding a little too much only costs learning, never an alert.

use std::collections::BTreeSet;
use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::domain::Outcome;

/// How long after every availability metric of a target is back up its
/// probes stay excluded.
///
/// The measured maximum plus a margin (the proof, 2026-11-11): `beacon
/// replay --recoveries` over a copy of the live database (691,342 probes,
/// 2026-10-31 to 2026-11-11) gave 81 recoveries, back to normal after
/// median 1 s, maximum 1171 s (Text to speech), 6 never measured; the
/// other targets' maxima were 360 s or less. 25 min is 1171 s plus 28 %.
/// `tests::settle_is_the_measured_maximum_plus_a_margin` pins it with the
/// numbers; change it only with a new measurement.
pub const SETTLE: Duration = Duration::from_secs(1500);

/// What the runner does with one probe of the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admit {
    /// Outside any window: the analysts learn from it as usual.
    Learn,
    /// Inside the window: no analyst sees it and the bus is not updated.
    Exclude,
    /// The first admitted probe after one or more excluded ones: learned
    /// from, but the step since the last learned probe spans the window.
    LearnAfterGap,
}

/// The exclusion window of one target.
///
/// The probe that opens the window, and the one that closes `failing`, are
/// themselves excluded. Decisions are made in the order probes are offered.
#[derive(Debug, Clone)]
pub struct ExclusionWindow {
    /// Availability metrics whose latest probe was not a success.
    failing: BTreeSet<(String, String)>,
    /// When the settling period after the latest recovery ends.
    settle_until: Option<DateTime<Utc>>,
    /// The settling period.
    settle: Duration,
    /// Whether a probe was excluded since the last one learned from.
    excluded_since_last_learn: bool,
}

impl ExclusionWindow {
    /// A window with no failures seen, closing `settle` after recovery.
    pub fn new(settle: Duration) -> Self {
        Self {
            failing: BTreeSet::new(),
            settle_until: None,
            settle,
            excluded_since_last_learn: false,
        }
    }

    /// Decide whether the probe of `(plugin, metric)` at `at` is learned.
    ///
    /// `availability` says whether `(plugin, metric)` is an availability
    /// metric. Only those open or close the window; every probe of the
    /// target is excluded while it is open.
    pub fn admit(
        &mut self,
        plugin: &str,
        metric: &str,
        availability: bool,
        outcome: &Outcome,
        at: DateTime<Utc>,
    ) -> Admit {
        if availability {
            let key = (plugin.to_owned(), metric.to_owned());
            if outcome.is_success() {
                if self.failing.remove(&key) && self.failing.is_empty() {
                    let until = self.settle_end(at);
                    // A recovery offered late never shortens the settle.
                    self.settle_until = Some(self.settle_until.map_or(until, |u| u.max(until)));
                }
            } else {
                self.failing.insert(key);
            }
        }
        let settling = self.settle_until.is_some_and(|until| at < until);
        if !self.failing.is_empty() || settling {
            self.excluded_since_last_learn = true;
            Admit::Exclude
        } else if std::mem::take(&mut self.excluded_since_last_learn) {
            Admit::LearnAfterGap
        } else {
            Admit::Learn
        }
    }

    /// Whether an availability metric's latest probe was not a success.
    ///
    /// `beacon replay --recoveries` measures from the probe after which
    /// this turns false: the target's recovery, before its settle.
    pub fn is_failing(&self) -> bool {
        !self.failing.is_empty()
    }

    /// Keep only the failures of metrics still in `availability`.
    ///
    /// For an edit that takes a failing availability metric off the
    /// target: nothing would report its recovery, so the window would
    /// never close. When that empties `failing`, the settling period runs
    /// from `at`, and, as for a recovery, never ends earlier than it did.
    pub fn retain(&mut self, availability: &BTreeSet<(String, String)>, at: DateTime<Utc>) {
        let was_failing = !self.failing.is_empty();
        self.failing.retain(|key| availability.contains(key));
        if was_failing && self.failing.is_empty() {
            let until = self.settle_end(at);
            self.settle_until = Some(self.settle_until.map_or(until, |u| u.max(until)));
        }
    }

    /// `at` plus the settling period, saturating at the latest time.
    fn settle_end(&self, at: DateTime<Utc>) -> DateTime<Utc> {
        chrono::Duration::from_std(self.settle)
            .ok()
            .and_then(|d| at.checked_add_signed(d))
            .unwrap_or(DateTime::<Utc>::MAX_UTC)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::domain::DownReason;
    use chrono::{Duration as Chrono, TimeZone};

    fn window() -> ExclusionWindow {
        ExclusionWindow::new(Duration::from_secs(300))
    }

    /// The settling period is the measured maximum plus a margin (plan,
    /// "After the pipeline", step 6). Measured on 2026-11-11 by `beacon
    /// replay --recoveries` over a copy of the live database (691,342
    /// probes, 2026-10-31 to 2026-11-11): 81 recoveries, back to normal
    /// after median 1 s, maximum 1171 s (Text to speech, one of its 16;
    /// its median 1 s), 6 never measured. Per target the maximum was
    /// otherwise 360 s (media-server), 240 s (Media, Gateway), 120 s (Home
    /// Assistant), 60 s or less (the rest). 1171 s plus a 28 % margin is
    /// 25 min. Change this number only with a new measurement.
    #[test]
    fn settle_is_the_measured_maximum_plus_a_margin() {
        assert_eq!(SETTLE, Duration::from_secs(1500));
    }
    fn t0() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 2, 7, 12, 0).unwrap()
    }
    fn secs(s: i64) -> DateTime<Utc> {
        t0() + Chrono::seconds(s)
    }
    fn up() -> Outcome {
        Outcome::Up { status: 200 }
    }
    fn down() -> Outcome {
        Outcome::Down {
            reason: DownReason::ConnectRefused,
        }
    }

    #[test]
    fn a_failing_availability_probe_opens_the_window() {
        let mut w = window();
        assert_eq!(
            w.admit("web-vitals", "uptime", true, &down(), t0()),
            Admit::Exclude
        );
    }

    #[test]
    fn every_metric_of_the_target_is_excluded_inside_the_window() {
        let mut w = window();
        w.admit("web-vitals", "uptime", true, &down(), t0());
        assert_eq!(
            w.admit("web-vitals", "perf", false, &up(), secs(10)),
            Admit::Exclude
        );
    }

    #[test]
    fn the_window_closes_a_settling_period_after_recovery() {
        let mut w = window();
        w.admit("web-vitals", "uptime", true, &down(), t0());
        let t1 = 60;
        assert_eq!(
            w.admit("web-vitals", "uptime", true, &up(), secs(t1)),
            Admit::Exclude
        );
        assert_eq!(
            w.admit("web-vitals", "perf", false, &up(), secs(t1 + 299)),
            Admit::Exclude
        );
        assert_eq!(
            w.admit("web-vitals", "perf", false, &up(), secs(t1 + 300)),
            Admit::LearnAfterGap
        );
        assert_eq!(
            w.admit("web-vitals", "perf", false, &up(), secs(t1 + 330)),
            Admit::Learn
        );
    }

    #[test]
    fn a_blip_that_never_confirms_is_still_excluded() {
        let mut w = window();
        assert_eq!(
            w.admit("web-vitals", "uptime", true, &down(), t0()),
            Admit::Exclude
        );
        let up_at = 30;
        assert_eq!(
            w.admit("web-vitals", "uptime", true, &up(), secs(up_at)),
            Admit::Exclude
        );
        // The settle runs from the Up, not from the Down.
        assert_eq!(
            w.admit("web-vitals", "perf", false, &up(), secs(up_at + 299)),
            Admit::Exclude
        );
        assert_eq!(
            w.admit("web-vitals", "perf", false, &up(), secs(up_at + 300)),
            Admit::LearnAfterGap
        );
    }

    #[test]
    fn unmeasured_and_skipped_on_an_availability_metric_open_it() {
        let unmeasured = Outcome::Unmeasured {
            reason: "probe could not run".into(),
        };
        let skipped = Outcome::Skipped {
            reason: "no response".into(),
        };
        for outcome in [unmeasured, skipped] {
            let mut w = window();
            assert_eq!(
                w.admit("web-vitals", "uptime", true, &outcome, t0()),
                Admit::Exclude,
                "{outcome:?} opens the window"
            );
            assert_eq!(
                w.admit("web-vitals", "perf", false, &up(), secs(10)),
                Admit::Exclude,
                "{outcome:?} keeps it open"
            );
        }
    }

    #[test]
    fn a_failing_non_availability_metric_opens_nothing() {
        let mut w = window();
        assert_eq!(
            w.admit("web-vitals", "tls", false, &down(), t0()),
            Admit::Learn
        );
        assert_eq!(
            w.admit("web-vitals", "perf", false, &up(), secs(10)),
            Admit::Learn
        );
    }

    #[test]
    fn two_availability_metrics_both_must_recover() {
        let mut w = window();
        w.admit("network", "port", true, &down(), t0());
        w.admit("network", "ping", true, &down(), secs(5));
        assert_eq!(
            w.admit("network", "ping", true, &up(), secs(60)),
            Admit::Exclude
        );
        // Port is still down well past a settle from ping's recovery.
        assert_eq!(
            w.admit("network", "ping", true, &up(), secs(400)),
            Admit::Exclude
        );
        assert_eq!(
            w.admit("network", "port", true, &up(), secs(500)),
            Admit::Exclude
        );
        assert_eq!(
            w.admit("network", "ping", true, &up(), secs(800)),
            Admit::LearnAfterGap
        );
    }

    /// Regression guard: results arrive in completion order, so a recovery
    /// can be offered after a later one (plan deviation 1). Shown red by
    /// replacing the `max` in `admit` with `Some(until)` (ledger).
    #[test]
    fn a_recovery_offered_late_never_shortens_the_settle() {
        let mut w = window();
        w.admit("network", "ping", true, &down(), t0());
        // Ping is back at 200 s: the settle runs to 500 s.
        assert_eq!(
            w.admit("network", "ping", true, &up(), secs(200)),
            Admit::Exclude
        );
        // Port's blip, at 150 s and 160 s, is offered only now. Its
        // recovery alone would end the settle at 460 s.
        assert_eq!(
            w.admit("network", "port", true, &down(), secs(150)),
            Admit::Exclude
        );
        assert_eq!(
            w.admit("network", "port", true, &up(), secs(160)),
            Admit::Exclude
        );
        assert_eq!(
            w.admit("network", "ping", true, &up(), secs(480)),
            Admit::Exclude
        );
        assert_eq!(
            w.admit("network", "ping", true, &up(), secs(500)),
            Admit::LearnAfterGap
        );
    }

    /// Positive control: passes against the always-Learn stub by design. It
    /// also catches a window that treats every availability success as a
    /// recovery.
    #[test]
    fn with_no_failures_everything_is_learned() {
        let mut w = window();
        for (i, (plugin, metric, availability)) in [
            ("web-vitals", "uptime", true),
            ("web-vitals", "perf", false),
            ("network", "ping", true),
            ("web-vitals", "tls", false),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                w.admit(plugin, metric, availability, &up(), secs(i as i64 * 30)),
                Admit::Learn,
                "{plugin}/{metric}"
            );
        }
    }
}
