//! An outage is timed from its first failed probe to its first good one.
//!
//! Rationale (row 5.2): incident reports quote the downtime, and timing it
//! from the confirmation undercounts by threshold x interval.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{DownReason, HealthState, Outcome, ProbeResult, TargetKey, TargetState};
use beacon_core::state::evaluate;
use beacon_core::testing::sample_target;
use chrono::{DateTime, TimeZone, Utc};

fn at(s: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + s, 0).unwrap()
}

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
    }
}

fn up() -> Outcome {
    Outcome::Up { status: 200 }
}

/// Fold `(second, outcome)` pairs into a fresh state; returns the final state.
fn run(steps: &[(i64, Outcome)]) -> TargetState {
    let target = sample_target(); // failure_threshold 3, recovery_threshold 2
    let key = TargetKey::new(target.id.clone(), "p", "m");
    let mut state = TargetState::unknown(at(0));
    for (s, outcome) in steps {
        let result = ProbeResult {
            key: key.clone(),
            at: at(*s),
            outcome: outcome.clone(),
            latency: None,
            samples: vec![],
        };
        state = evaluate(&target, &state, &result).next;
    }
    state
}

#[test]
fn a_confirmed_outage_starts_at_its_first_failed_probe() {
    let s = run(&[
        (0, up()),
        (30, up()),
        (60, down()),
        (90, down()),
        (120, down()),
    ]);
    assert_eq!(s.state, HealthState::Down);
    assert_eq!(s.outage_since, Some(at(60)));
}

#[test]
fn a_blip_before_the_outage_does_not_move_its_start() {
    let s = run(&[
        (0, up()),
        (30, up()),
        (60, down()),
        (90, up()),
        (120, down()),
        (150, down()),
        (180, down()),
    ]);
    assert_eq!(s.outage_since, Some(at(120)));
}

#[test]
fn unmeasured_and_skipped_probes_do_not_restart_a_streak() {
    let s = run(&[
        (0, up()),
        (30, up()),
        (60, down()),
        (
            90,
            Outcome::Unmeasured {
                reason: "trust store".into(),
            },
        ),
        (
            120,
            Outcome::Skipped {
                reason: "no response".into(),
            },
        ),
        (150, down()),
        (180, down()),
    ]);
    assert_eq!(s.state, HealthState::Down);
    assert_eq!(s.outage_since, Some(at(60)));
}

#[test]
fn the_recovering_streak_starts_at_its_first_good_probe_and_the_outage_start_survives() {
    let s = run(&[
        (0, up()),
        (30, up()),
        (60, down()),
        (90, down()),
        (120, down()),
        (150, up()),
        (180, up()),
    ]);
    assert_eq!(s.state, HealthState::Up);
    assert_eq!(s.streak_since, Some(at(150)));
    assert_eq!(s.outage_since, Some(at(60)));
}
