//! Threshold and flap-suppression logic.
//!
//! Rationale: alerting on every failed probe produces noise; alerting only on
//! *sustained* change is the product. This is a pure function so the whole
//! policy is testable without a network or a database.

use chrono::{DateTime, Utc};

use crate::domain::{DownReason, HealthState, Outcome, ProbeResult, Target, TargetState};

/// A confirmed change of state worth alerting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateChange {
    /// Previous health state.
    pub from: HealthState,
    /// New health state.
    pub to: HealthState,
    /// Present when `to` is `Down`, carrying why. A retried Down alarm takes
    /// the latest stored Down probe's reason, and carries none only when no
    /// Down probe is stored for the key.
    pub reason: Option<DownReason>,
    /// Time of the transition.
    pub at: DateTime<Utc>,
}

/// A BEACON fault opening or resolving: BEACON's own inability to measure,
/// never a statement about the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaultChange {
    /// The fault opened at `since`; `at` is when this event is sent, which a
    /// retry makes later. `last_confirmed` is the site's confirmed state when
    /// BEACON lost the ability to measure it, so an opening during a real
    /// outage never reads as an all-clear.
    Opened {
        reason: String,
        since: DateTime<Utc>,
        at: DateTime<Utc>,
        last_confirmed: HealthState,
    },
    /// The fault that opened at `since` resolved at `at`.
    Resolved {
        since: DateTime<Utc>,
        at: DateTime<Utc>,
    },
}

/// The result of folding one probe into a target's state.
#[derive(Debug, Clone)]
pub struct Transition {
    /// State to persist.
    pub next: TargetState,
    /// Set only when a confirmed transition should be announced.
    pub alert: Option<StateChange>,
    /// Set only when a BEACON fault opens or resolves.
    pub fault: Option<FaultChange>,
}

/// Fold one probe result into a target's state, and report any BEACON fault
/// that opens or resolves with it.
///
/// An unmeasured probe touches no health counter and counts only toward a
/// BEACON fault. A skipped probe (no response to measure) touches no health
/// counter either and confirms no state, but, like any measured outcome, it
/// resets the unmeasured streak and resolves an open fault.
///
/// Pure: no IO, no clock access — `result.at` is the only notion of "now", so
/// tests can drive arbitrary sequences deterministically.
pub fn evaluate(target: &Target, state: &TargetState, result: &ProbeResult) -> Transition {
    let mut next = state.clone();

    // An unmeasured probe is BEACON's own failure. It says nothing about the
    // target, so it touches no health counter and never changes the confirmed
    // state; it only counts toward a BEACON fault. Letting it count as a
    // success would reset a real outage's failure streak (a missed alarm);
    // letting it count as a failure would page someone about a healthy site.
    if let Outcome::Unmeasured { reason } = &result.outcome {
        next.consecutive_unmeasured = next.consecutive_unmeasured.saturating_add(1);
        let opens =
            next.fault_since.is_none() && next.consecutive_unmeasured >= target.failure_threshold;
        let fault = opens.then(|| {
            next.fault_since = Some(result.at);
            FaultChange::Opened {
                reason: reason.clone(),
                since: result.at,
                at: result.at,
                last_confirmed: next.state,
            }
        });
        return Transition {
            next,
            alert: None,
            fault,
        };
    }

    // Any measured outcome, Down included, means BEACON can measure again.
    next.consecutive_unmeasured = 0;
    let fault = next.fault_since.take().map(|since| FaultChange::Resolved {
        since,
        at: result.at,
    });

    // A skipped probe had no response to measure. BEACON's own machinery
    // worked, so it resolves a BEACON fault (above), but it says nothing new
    // about the site: the outage, if any, is reported by the metric that
    // measures reachability. It touches no health counter and confirms
    // nothing, by returning here rather than relying on `confirm`'s guard
    // against non-successes.
    if matches!(result.outcome, Outcome::Skipped { .. }) {
        return Transition {
            next,
            alert: None,
            fault,
        };
    }

    // Counters are mutually exclusive: any Down clears successes, any success
    // clears failures. Success is `is_success()`, not "anything but Down", so
    // an Unmeasured probe that ever got past the guard above would count
    // toward neither, rather than toward a recovery (a missed alarm).
    //
    // `streak_since` marks where the current run began, so a confirmed outage
    // is timed from its first failed probe rather than its confirmation.
    if result.outcome.is_down() {
        if next.consecutive_failures == 0 {
            next.streak_since = Some(result.at);
        }
        next.consecutive_failures = next.consecutive_failures.saturating_add(1);
        next.consecutive_successes = 0;
        // Any Down clears latency samples as we re-enter the Down state.
        next.consecutive_latency_samples = 0;
    } else if result.outcome.is_success() {
        if next.consecutive_successes == 0 {
            next.streak_since = Some(result.at);
        }
        next.consecutive_successes = next.consecutive_successes.saturating_add(1);
        next.consecutive_failures = 0;

        // Update latency samples for Up/Degraded crossing logic, but only if we're
        // already in a confirmed healthy state (Up or Degraded). We don't track latency
        // samples while in Unknown or Down states.
        if state.state == HealthState::Up || state.state == HealthState::Degraded {
            let is_slow = matches!(result.outcome, Outcome::Degraded { .. });
            let current_is_degraded = state.state == HealthState::Degraded;

            if is_slow != current_is_degraded {
                // Sample disagrees with current verdict; increment counter.
                next.consecutive_latency_samples =
                    next.consecutive_latency_samples.saturating_add(1);
            } else {
                // Sample agrees with current verdict; reset counter.
                next.consecutive_latency_samples = 0;
            }
        }
    }

    let confirmed = confirm(target, state, &next, &result.outcome);

    let Some(to) = confirmed else {
        return Transition {
            next,
            alert: None,
            fault,
        };
    };

    if to == state.state {
        return Transition {
            next,
            alert: None,
            fault,
        };
    }

    next.state = to;
    next.since = result.at;
    next.consecutive_latency_samples = 0;
    // Left as is on every other transition, so the recovery can read it.
    if to == HealthState::Down {
        next.outage_since = Some(next.streak_since.unwrap_or(result.at));
    }

    // Entering a healthy state from Unknown is not news; entering Down is.
    let announce = !(state.state == HealthState::Unknown && to != HealthState::Down);

    let alert = announce.then(|| StateChange {
        from: state.state,
        to,
        reason: match &result.outcome {
            Outcome::Down { reason } => Some(reason.clone()),
            _ => None,
        },
        at: result.at,
    });

    Transition { next, alert, fault }
}

/// Decide which state, if any, is now confirmed.
///
/// For Down: uses failure_threshold.
/// For Up/Degraded transitions: uses degraded_threshold with consecutive_latency_samples,
/// which counts consecutive samples disagreeing with the current verdict.
fn confirm(
    target: &Target,
    prev: &TargetState,
    next: &TargetState,
    outcome: &Outcome,
) -> Option<HealthState> {
    if outcome.is_down() {
        return (next.consecutive_failures >= target.failure_threshold)
            .then_some(HealthState::Down);
    }

    // Only a measured success confirms a healthy state. `evaluate` returns
    // before this for an Unmeasured probe; this keeps one that ever got here
    // from being read as Up.
    if !outcome.is_success() {
        return None;
    }

    // From Unknown: the first successful result (whether Up or Degraded) immediately
    // confirms that verdict. Unknown has no latency verdict of its own, so there is
    // nothing for a sample to disagree with — a service that recovers slow is reported Degraded.
    if prev.state == HealthState::Unknown {
        return Some(match outcome {
            Outcome::Degraded { .. } => HealthState::Degraded,
            _ => HealthState::Up,
        });
    }

    // Leaving Down requires the recovery threshold. From Down, a success keeps us healthy immediately.
    if prev.state == HealthState::Down && next.consecutive_successes < target.recovery_threshold {
        return None;
    }

    // First confirmed state leaving Down: adopt the sample's own latency verdict.
    // Down has no latency verdict of its own, so there is nothing for a sample to disagree
    // with — threshold gating applies only to Up<->Degraded crossings. A service that
    // recovers slow must be reported Degraded.
    if prev.state == HealthState::Down {
        return Some(match outcome {
            Outcome::Degraded { .. } => HealthState::Degraded,
            _ => HealthState::Up,
        });
    }

    // Already in a healthy state (Up or Degraded).
    // Check if latency samples have reached the threshold for a crossing.
    let is_slow = matches!(outcome, Outcome::Degraded { .. });
    let current_is_degraded = prev.state == HealthState::Degraded;

    if is_slow != current_is_degraded
        && next.consecutive_latency_samples >= target.degraded_threshold
    {
        // Sample disagrees with current verdict and we've hit the threshold.
        return Some(if is_slow {
            HealthState::Degraded
        } else {
            HealthState::Up
        });
    }

    // Not at threshold or sample agrees; stay in current state.
    Some(prev.state)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::domain::{
        DownReason, HealthState, Outcome, ProbeResult, Target, TargetId, TargetKey, TargetState,
    };
    use chrono::{TimeZone, Utc};
    use std::collections::BTreeMap;
    use std::time::Duration;

    fn target() -> Target {
        Target {
            id: TargetId("api".into()),
            name: "api".into(),
            address: crate::domain::Address::Url("https://example.com/health".parse().unwrap()),
            interval: Duration::from_secs(30),
            timeout: Duration::from_secs(10),
            failure_threshold: 3,
            recovery_threshold: 2,
            degraded_threshold: 2,
            alert_cooldown: Duration::from_secs(900),
            remind_every: None,
            settings: BTreeMap::new(),
            scope: Default::default(),
        }
    }

    fn result(outcome: Outcome, secs: i64) -> ProbeResult {
        ProbeResult {
            key: TargetKey::new(TargetId("api".into()), "web-vitals", "uptime"),
            at: Utc.timestamp_opt(1_700_000_000 + secs, 0).unwrap(),
            outcome,
            latency: Some(Duration::from_millis(100)),
            samples: Vec::new(),
        }
    }

    fn down() -> Outcome {
        Outcome::Down {
            reason: DownReason::ResponseTimeout,
        }
    }

    fn up() -> Outcome {
        Outcome::Up { status: 200 }
    }

    fn slow() -> Outcome {
        Outcome::Degraded {
            status: 200,
            reason: None,
        }
    }

    /// Drive a sequence of outcomes, returning the final state and every alert fired.
    fn drive(seq: &[Outcome]) -> (TargetState, Vec<StateChange>) {
        let t = target();
        let mut state = TargetState::unknown(Utc.timestamp_opt(1_700_000_000, 0).unwrap());
        let mut alerts = Vec::new();
        for (i, outcome) in seq.iter().enumerate() {
            let transition = evaluate(&t, &state, &result(outcome.clone(), i as i64 * 30));
            state = transition.next;
            if let Some(change) = transition.alert {
                alerts.push(change);
            }
        }
        (state, alerts)
    }

    #[test]
    fn single_blip_does_not_alert() {
        let (state, alerts) = drive(&[up(), up(), down(), up(), up()]);
        assert_eq!(state.state, HealthState::Up);
        assert!(alerts.is_empty(), "a single failure must not page anyone");
    }

    #[test]
    fn sustained_failure_alerts_once_at_threshold() {
        let (state, alerts) = drive(&[up(), up(), down(), down(), down(), down()]);
        assert_eq!(state.state, HealthState::Down);
        assert_eq!(alerts.len(), 1, "alert fires on transition, not per probe");
        assert_eq!(alerts[0].from, HealthState::Up);
        assert_eq!(alerts[0].to, HealthState::Down);
    }

    #[test]
    fn recovers_after_two_successes_following_an_outage() {
        let (state, alerts) = drive(&[down(), down(), down(), up(), up()]);
        assert_eq!(state.state, HealthState::Up);
        assert_eq!(alerts.len(), 2, "one down alert, one recovery alert");
        assert_eq!(alerts[1].to, HealthState::Up);
    }

    #[test]
    fn degraded_counts_as_success_for_recovery() {
        let slow = Outcome::Degraded {
            status: 200,
            reason: None,
        };
        let (state, _) = drive(&[down(), down(), down(), slow.clone(), slow]);
        assert_eq!(
            state.state,
            HealthState::Degraded,
            "a service that recovers slow must be reported Degraded, not healthy"
        );
    }

    #[test]
    fn counters_are_mutually_exclusive() {
        let (state, _) = drive(&[down(), down(), up()]);
        assert_eq!(state.consecutive_failures, 0, "success resets failures");
        assert_eq!(state.consecutive_successes, 1);
    }

    #[test]
    fn boot_during_outage_alerts_only_after_threshold() {
        let (state, alerts) = drive(&[down(), down()]);
        assert_eq!(state.state, HealthState::Unknown);
        assert!(
            alerts.is_empty(),
            "restarting mid-outage must not double-page before threshold"
        );
    }

    #[test]
    fn unknown_to_up_does_not_alert() {
        let (state, alerts) = drive(&[up(), up(), up()]);
        assert_eq!(state.state, HealthState::Up);
        assert!(alerts.is_empty(), "coming up healthy is not news");
    }

    #[test]
    fn single_slow_sample_does_not_degrade() {
        let (state, alerts) = drive(&[up(), up(), slow()]);
        assert_eq!(state.state, HealthState::Up);
        assert!(
            alerts.is_empty(),
            "a single slow sample must not degrade without hitting degraded_threshold"
        );
    }

    #[test]
    fn two_consecutive_slow_samples_degrade() {
        let (state, alerts) = drive(&[up(), up(), slow(), slow()]);
        assert_eq!(state.state, HealthState::Degraded);
        assert_eq!(alerts.len(), 1, "alert fires on degradation transition");
        assert_eq!(alerts[0].to, HealthState::Degraded);
    }

    #[test]
    fn alternating_latency_never_crosses() {
        let (state, alerts) = drive(&[up(), slow(), up(), slow(), up()]);
        assert_eq!(state.state, HealthState::Up);
        assert!(
            alerts.is_empty(),
            "alternating latency samples must not trigger a crossing"
        );
    }

    #[test]
    fn two_consecutive_fast_samples_recover_from_degraded() {
        let (state, alerts) = drive(&[up(), up(), slow(), slow(), up(), up()]);
        assert_eq!(state.state, HealthState::Up);
        assert_eq!(alerts.len(), 2, "one degradation alert, one recovery alert");
        assert_eq!(alerts[1].to, HealthState::Up);
    }

    #[test]
    fn recovery_with_fast_samples_lands_up() {
        let (state, alerts) = drive(&[down(), down(), down(), up(), up()]);
        assert_eq!(state.state, HealthState::Up);
        assert_eq!(alerts.len(), 2, "one down alert, one recovery alert");
        assert_eq!(alerts[1].to, HealthState::Up);
    }

    #[test]
    fn first_confirmed_state_can_be_degraded() {
        let (state, alerts) = drive(&[slow(), slow()]);
        assert_eq!(state.state, HealthState::Degraded);
        assert!(
            alerts.is_empty(),
            "Unknown -> Degraded is not news (not a Down alert)"
        );
    }

    fn unmeasured() -> Outcome {
        Outcome::Unmeasured {
            reason: "could not load the platform trust store".into(),
        }
    }

    /// Drive a sequence, returning the final state, every alert and every fault change.
    fn drive_all(seq: &[Outcome]) -> (TargetState, Vec<StateChange>, Vec<FaultChange>) {
        let t = target();
        let mut state = TargetState::unknown(Utc.timestamp_opt(1_700_000_000, 0).unwrap());
        let (mut alerts, mut faults) = (Vec::new(), Vec::new());
        for (i, outcome) in seq.iter().enumerate() {
            let transition = evaluate(&t, &state, &result(outcome.clone(), i as i64 * 30));
            state = transition.next;
            alerts.extend(transition.alert);
            faults.extend(transition.fault);
        }
        (state, alerts, faults)
    }

    #[test]
    fn unmeasured_touches_no_health_counter_and_no_state() {
        let (before, _, _) = drive_all(&[up(), up(), down()]);
        let (after, alerts, _) = drive_all(&[up(), up(), down(), unmeasured(), unmeasured()]);
        assert_eq!(after.state, before.state);
        assert_eq!(after.since, before.since);
        assert_eq!(after.consecutive_failures, before.consecutive_failures);
        assert_eq!(after.consecutive_successes, before.consecutive_successes);
        assert_eq!(
            after.consecutive_latency_samples,
            before.consecutive_latency_samples
        );
        assert_eq!(after.consecutive_unmeasured, 2);
        assert!(
            alerts.is_empty(),
            "an unmeasured probe must never produce a state alert"
        );
    }

    #[test]
    fn unmeasured_inside_an_outage_does_not_restart_the_failure_streak() {
        let (state, alerts, _) = drive_all(&[
            up(),
            up(),
            down(),
            down(),
            unmeasured(),
            unmeasured(),
            unmeasured(),
            unmeasured(),
            down(),
        ]);
        assert_eq!(
            state.state,
            HealthState::Down,
            "the third measured failure confirms Down"
        );
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].to, HealthState::Down);
    }

    #[test]
    fn a_fault_opens_once_at_failure_threshold_unmeasured_probes() {
        let (state, alerts, faults) = drive_all(&[
            up(),
            unmeasured(),
            unmeasured(),
            unmeasured(),
            unmeasured(),
            unmeasured(),
        ]);
        assert_eq!(
            state.state,
            HealthState::Up,
            "a fault never moves the site's state"
        );
        assert!(alerts.is_empty());
        assert_eq!(faults.len(), 1, "opens once, not per probe: {faults:?}");
        let opened_at = Utc.timestamp_opt(1_700_000_000 + 3 * 30, 0).unwrap();
        assert_eq!(
            faults[0],
            FaultChange::Opened {
                reason: "could not load the platform trust store".into(),
                since: opened_at,
                at: opened_at,
                last_confirmed: HealthState::Up,
            }
        );
        assert_eq!(state.fault_since, Some(opened_at));
    }

    #[test]
    fn a_measured_probe_resolves_an_open_fault() {
        let (state, _, faults) = drive_all(&[unmeasured(), unmeasured(), unmeasured(), up()]);
        let opened_at = Utc.timestamp_opt(1_700_000_000 + 2 * 30, 0).unwrap();
        assert_eq!(faults.len(), 2);
        assert_eq!(
            faults[1],
            FaultChange::Resolved {
                since: opened_at,
                at: Utc.timestamp_opt(1_700_000_000 + 3 * 30, 0).unwrap()
            }
        );
        assert_eq!(state.fault_since, None);
        assert_eq!(state.consecutive_unmeasured, 0);
    }

    #[test]
    fn a_measured_down_also_resolves_the_fault() {
        let (_, _, faults) = drive_all(&[unmeasured(), unmeasured(), unmeasured(), down()]);
        assert!(
            matches!(faults.last(), Some(FaultChange::Resolved { .. })),
            "{faults:?}"
        );
    }

    #[test]
    fn fewer_than_threshold_unmeasured_then_measured_opens_nothing() {
        // Two unmeasured probes count toward a fault but stay below the
        // threshold of three, so none opens yet.
        let (counting, _, faults) = drive_all(&[unmeasured(), unmeasured()]);
        assert_eq!(
            counting.consecutive_unmeasured, 2,
            "each unmeasured probe counts toward a fault"
        );
        assert!(faults.is_empty(), "below the threshold: {faults:?}");
        assert_eq!(counting.fault_since, None);

        // A measured probe then resets the count, so no fault ever opened.
        let (state, _, faults) = drive_all(&[unmeasured(), unmeasured(), up()]);
        assert!(
            faults.is_empty(),
            "nothing opened, nothing to resolve: {faults:?}"
        );
        assert_eq!(state.consecutive_unmeasured, 0);
        assert_eq!(state.fault_since, None);
    }

    fn skipped() -> Outcome {
        Outcome::Skipped {
            reason: "no response: connection refused".into(),
        }
    }

    #[test]
    fn skipped_touches_no_health_counter_and_never_confirms_a_state() {
        let (from_unknown, alerts, _) = drive_all(&[skipped(), skipped(), skipped()]);
        assert_eq!(
            from_unknown.state,
            HealthState::Unknown,
            "a skipped probe must never confirm Up"
        );
        assert!(alerts.is_empty());

        let (before, _, _) = drive_all(&[up(), up(), down()]);
        let (after, alerts, _) = drive_all(&[up(), up(), down(), skipped(), skipped()]);
        assert_eq!(after.state, before.state);
        assert_eq!(after.consecutive_failures, before.consecutive_failures);
        assert_eq!(after.consecutive_successes, before.consecutive_successes);
        assert_eq!(
            after.consecutive_latency_samples,
            before.consecutive_latency_samples
        );
        assert!(alerts.is_empty());
    }

    #[test]
    fn skipped_is_not_a_beacon_fault_and_resolves_an_open_one() {
        let (state, _, faults) = drive_all(&[skipped(), skipped(), skipped(), skipped()]);
        assert!(
            faults.is_empty(),
            "no response is the site's problem, never BEACON's: {faults:?}"
        );
        assert_eq!(state.consecutive_unmeasured, 0);

        let (state, _, faults) = drive_all(&[unmeasured(), unmeasured(), unmeasured(), skipped()]);
        assert!(
            matches!(faults.last(), Some(FaultChange::Resolved { .. })),
            "{faults:?}"
        );
        assert_eq!(state.fault_since, None);
    }
}
