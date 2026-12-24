//! The floor an analyst applies: when a slow response is worth showing.
//!
//! Rationale: each analyst's own test says a sample is unusual *for this
//! target*. That is not the same as worth a person's attention. On a LAN
//! target answering in 3 ms, 6 ms is far outside the pattern and means
//! nothing; and one slow response among fast ones is a hiccup, not a
//! slowdown. So a signal is shown only when the response is slower than
//! expected by an amount a person could act on (`is_real_jump`), on two
//! observations in a row (`Persistence`).
//!
//! The rule lives here, in the plugin, for two reasons:
//!
//! - **Core cannot apply it.** A `Signal` is words, with no numbers to
//!   judge, and core does not know what a latency is. The analyst has the
//!   observed and the expected value in hand where it builds the signal.
//! - **One copy.** `baseline` calls this module rather than keeping a floor
//!   of its own. And because the call is inside each analyst's `observe`,
//!   the daemon and `beacon replay`,
//!   which both run `observe`, apply it alike: a replay reports the episodes
//!   the dashboard would list.
//!
//! The floor decides what is shown, never what is learned. Each analyst
//! learns from every sample exactly as it did without it, and a target's
//! run of qualifying observations is kept beside the learned state, not in
//! it: no checkpoint holds it, and a restart starts it over.
//!
//! It is one-sided. A response faster than expected is nothing to act on,
//! so a two-sided floor would end every real slowdown with a signal calling
//! the recovery unusual.

use std::collections::HashMap;

use beacon_core::domain::TargetId;

/// The least an observed value must exceed its expected value by, in ms.
///
/// A fast site's expected value can be a few milliseconds, so without a
/// floor a 1 ms wobble (7 ms over 6 ms) reads as a surprise. 50 ms is
/// below what a person notices on a page load and above timer jitter.
///
/// Measured on eleven days of one instance's history (15 targets on a home
/// LAN, 2026-10-31 to 2026-11-11), replayed before this floor existed:
/// 354 episodes, 345 of them with no outage near them. Of the listed
/// episodes, one clears 50 ms ("latency 79 ms, expected ~8 ms"); the next
/// largest are 46 ms against 1 ms and 44 ms against 10 ms.
pub const MIN_JUMP_MS: f64 = 50.0;

/// The least an observed value must exceed its expected value by, as a
/// percentage of the expected value.
///
/// A slow site's expected value can be seconds, where +50 ms is noise: the
/// jump must also be large against the site's own normal. Both floors must
/// hold, so a big relative jump of a few ms (30 ms over 12 ms) and a big
/// absolute jump of a few percent (260 ms over 200 ms) both stay quiet.
///
/// The replay above gave no reason for a different number: every one of
/// its small surprises is already under `MIN_JUMP_MS`, and its real spikes
/// (79 ms over 8 ms, 152 ms over 3 ms, 302, 149 and 544 ms on targets that
/// answer in a few ms) are many times their expected value.
pub const MIN_JUMP_PCT: f64 = 50.0;

/// How many observations in a row must qualify before one is shown.
///
/// In the same replay one target (media-server) had 75 `baseline` episodes, each
/// saying one response took about 152 ms against a 90th percentile of 3 ms.
/// That clears both floors above. Of the 72 the report lists, 43 hold one
/// signal and the rest hold two to ten, joined by the 15-minute episode
/// gap. Where it shows two signals' times (the 16 two-signal episodes) they
/// are 60 to 780 s apart, never one 30 s probe apart, and within one daemon
/// run every listed time falls on the same second of the minute, while 30 s
/// probes land on two: the slow responses came on alternate probes. The
/// report does not print the times inside the longer episodes.
///
/// A lone slow response is not a slowdown, so one qualifying observation
/// shows nothing and the second in a row is the first shown: a run of 2
/// shows 1 signal, a run of 3 shows 2, a run of 10 shows 9. At the default
/// 30 s interval a real slowdown is first reported 30 s later than it was
/// without this.
pub const PERSIST_SAMPLES: u32 = 2;

/// Whether `observed_ms` is slower than `expected_ms` by at least
/// `MIN_JUMP_MS` and at least `MIN_JUMP_PCT` percent of it.
///
/// - Either value not finite: false.
/// - `expected_ms` at or below zero is taken as zero, where the percentage
///   has no scale and the absolute floor decides alone. An expected value
///   clamped at zero can be exactly zero on a target answering in under a
///   millisecond; a 200 ms response there is a real jump.
/// - Otherwise: `observed - expected >= MIN_JUMP_MS
///   && observed >= expected * (1.0 + MIN_JUMP_PCT / 100.0)`.
pub fn is_real_jump(observed_ms: f64, expected_ms: f64) -> bool {
    if !(observed_ms.is_finite() && expected_ms.is_finite()) {
        return false;
    }
    let expected = expected_ms.max(0.0);
    observed_ms - expected >= MIN_JUMP_MS && observed_ms >= expected * (1.0 + MIN_JUMP_PCT / 100.0)
}

/// Each target's run of consecutive qualifying observations.
///
/// One analyst instance may serve every target, so the runs are keyed by
/// target: one target's quiet sample must not end another's run, and one
/// target's spike must not complete another's.
#[derive(Default)]
pub struct Persistence {
    runs: HashMap<TargetId, u32>,
}

impl Persistence {
    /// Record whether `target`'s latest observation qualifies. True when it
    /// does and the `PERSIST_SAMPLES - 1` before it did too. An observation
    /// that does not qualify starts the run over.
    pub fn admit(&mut self, target: &TargetId, qualifies: bool) -> bool {
        if !qualifies {
            self.runs.remove(target);
            return false;
        }
        let run = self.runs.entry(target.clone()).or_insert(0);
        *run = run.saturating_add(1);
        *run >= PERSIST_SAMPLES
    }

    /// Start `target`'s run over.
    pub fn forget(&mut self, target: &TargetId) {
        self.runs.remove(target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(name: &str) -> TargetId {
        TargetId(name.into())
    }

    /// What each of `observations` returned from `admit`, in order.
    fn admitted(p: &mut Persistence, target: &TargetId, observations: &[bool]) -> Vec<bool> {
        observations.iter().map(|q| p.admit(target, *q)).collect()
    }

    #[test]
    fn the_replays_small_surprises_are_under_the_floor() {
        for (observed, expected) in [
            (6.0, 3.0),
            (15.0, 3.0),
            (46.0, 1.0),
            (44.0, 10.0),
            (23.0, 10.0),
        ] {
            assert!(
                !is_real_jump(observed, expected),
                "{observed} ms against an expected {expected} ms is under 50 ms: not a jump"
            );
        }
    }

    #[test]
    fn the_replays_real_spikes_clear_it() {
        for (observed, expected) in [(79.0, 8.0), (152.0, 3.0), (302.0, 6.0), (544.0, 1.0)] {
            assert!(
                is_real_jump(observed, expected),
                "{observed} ms against an expected {expected} ms is a real jump"
            );
        }
    }

    #[test]
    fn both_floors_must_hold() {
        assert!(
            !is_real_jump(260.0, 200.0),
            "260 over 200 is +60 ms but only 30%"
        );
        assert!(
            !is_real_jump(30.0, 12.0),
            "30 over 12 is 150% but only +18 ms"
        );
        assert!(
            is_real_jump(400.0, 120.0),
            "400 over 120 is +280 ms and 233%"
        );
        assert!(
            is_real_jump(150.0, 100.0),
            "150 over 100 is exactly 50 ms and 50%: both floors are inclusive"
        );
        assert!(
            !is_real_jump(149.9, 100.0),
            "149.9 over 100 is just under both floors"
        );
    }

    #[test]
    fn faster_than_expected_is_not_a_jump() {
        assert!(!is_real_jump(3.0, 152.0));
        assert!(!is_real_jump(0.0, 500.0));
    }

    #[test]
    fn an_expected_of_zero_leaves_the_absolute_floor() {
        assert!(
            is_real_jump(60.0, 0.0),
            "60 ms against an expected 0 ms clears the 50 ms floor"
        );
        assert!(
            is_real_jump(60.0, -5.0),
            "an expected value below zero is taken as zero"
        );
        assert!(
            !is_real_jump(49.0, 0.0),
            "49 ms against 0 is under the floor"
        );
    }

    #[test]
    fn a_non_finite_value_is_never_a_jump() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!is_real_jump(bad, 3.0), "observed {bad}");
            assert!(!is_real_jump(500.0, bad), "expected {bad}");
        }
    }

    #[test]
    fn one_qualifying_sample_is_not_shown() {
        let mut p = Persistence::default();
        assert!(
            !p.admit(&t("a"), true),
            "one qualifying observation alone must not be shown"
        );
    }

    #[test]
    fn runs_of_two_three_and_ten_show_one_two_and_nine() {
        for (run, shown) in [(2usize, 1usize), (3, 2), (10, 9)] {
            let mut p = Persistence::default();
            let got = admitted(&mut p, &t("a"), &vec![true; run])
                .into_iter()
                .filter(|shown| *shown)
                .count();
            assert_eq!(got, shown, "a run of {run} must show {shown}");
        }
    }

    #[test]
    fn a_sample_that_does_not_qualify_starts_the_run_over() {
        let mut p = Persistence::default();
        assert_eq!(
            admitted(&mut p, &t("a"), &[true, false, true, true]),
            [false, false, false, true],
            "the quiet sample must start the run over"
        );
    }

    #[test]
    fn each_target_has_its_own_run() {
        let mut p = Persistence::default();
        let got = [
            p.admit(&t("a"), true),
            p.admit(&t("b"), true),
            p.admit(&t("a"), false),
            p.admit(&t("b"), true),
        ];
        assert_eq!(
            got,
            [false, false, false, true],
            "a's samples must neither complete nor end b's run"
        );
    }

    #[test]
    fn a_forgotten_target_starts_over() {
        let mut p = Persistence::default();
        let first = p.admit(&t("a"), true);
        p.forget(&t("a"));
        let got = [first, p.admit(&t("a"), true), p.admit(&t("a"), true)];
        assert_eq!(
            got,
            [false, false, true],
            "after forget the run must start from nothing"
        );
    }
}
