//! Core's own alert headlines, and the downtime a recovery reports.
//!
//! Rationale: one place writes core's words, so every channel says the same
//! thing.

use chrono::{DateTime, Utc};

use crate::domain::{HealthState, TargetState};
use crate::notify::{AlertChange, AlertEvent, AlertFacts, AlertKind, Outage};
use crate::state::FaultChange;

/// Core's headline for a state alert whose metric's `describe` returned
/// `None`.
pub fn fallback_state(target_name: &str, metric: &str, facts: &AlertFacts) -> String {
    match facts.change {
        AlertChange::Down => match facts.reason {
            Some(reason) => format!("{target_name}: {metric} is down: {reason}"),
            None => format!("{target_name}: {metric} is down"),
        },
        AlertChange::Recovered => match facts.outage {
            Some(outage) => format!(
                "{target_name}: {metric} is back up after {}",
                format_duration(outage.duration)
            ),
            None => format!("{target_name}: {metric} is back up"),
        },
        AlertChange::Degraded => format!("{target_name}: {metric} is degraded"),
        AlertChange::Improved => format!("{target_name}: {metric} is no longer degraded"),
    }
}

/// The headline of a BEACON fault opening or resolving.
pub fn fault(target_name: &str, metric: &str, change: &FaultChange) -> String {
    match change {
        FaultChange::Opened { .. } => format!(
            "BEACON cannot measure {metric} for {target_name} (a BEACON problem, not the site)"
        ),
        FaultChange::Resolved { .. } => {
            format!("BEACON can measure {metric} for {target_name} again")
        }
    }
}

/// The sentence a fault alert's `summary` carries; `None` unless `event` is a
/// BEACON fault (a reminder has none). The webhook and the plain-text body
/// both send it.
pub fn fault_summary(event: &AlertEvent) -> Option<String> {
    match &event.kind {
        AlertKind::BeaconFault(FaultChange::Opened {
            reason,
            last_confirmed,
            ..
        }) => Some(format!(
            "BEACON could not measure {} for {}: {reason}. This is a BEACON problem, \
             not a site problem: {}.",
            event.metric,
            event.target_name,
            last_confirmed_text(*last_confirmed)
        )),
        AlertKind::BeaconFault(FaultChange::Resolved { .. }) => Some(format!(
            "BEACON can measure {} for {} again.",
            event.metric, event.target_name
        )),
        AlertKind::StateChange(_)
        | AlertKind::Test { .. }
        | AlertKind::FollowUp(_)
        | AlertKind::Reminder(_) => None,
    }
}

/// What BEACON last knew about the site, for a fault opening's summary.
///
/// Never "not down": during a confirmed outage that would read as an
/// all-clear, and a fault is no evidence either way.
fn last_confirmed_text(state: HealthState) -> String {
    match state {
        HealthState::Unknown => "the site's state had not been confirmed yet".to_string(),
        confirmed => format!(
            "the site was last confirmed {}, and BEACON cannot tell whether that has changed",
            confirmed.tag()
        ),
    }
}

/// The outage a transition from `prev` to `next` ends, if it ends one.
///
/// It starts at the outage's first failed probe and ends at the first good
/// probe of the run that recovered it. A key migrated from v4 mid-outage has
/// neither stored, so the start falls back to when the key went Down and the
/// end to `at`: a recovery always carries a duration, never none.
pub fn outage(prev: &TargetState, next: &TargetState, at: DateTime<Utc>) -> Option<Outage> {
    if prev.state != HealthState::Down || next.state == HealthState::Down {
        return None;
    }
    let started_at = prev.outage_since.unwrap_or(prev.since);
    let ended_at = next.streak_since.unwrap_or(at);
    let duration = (ended_at - started_at).to_std().unwrap_or_default();
    Some(Outage {
        started_at,
        ended_at,
        duration,
    })
}

/// "Reminder: {down_headline} (down for {duration})", the duration to the
/// whole second by `format_duration`.
pub fn reminder(down_headline: &str, down_for: std::time::Duration) -> String {
    format!(
        "Reminder: {down_headline} (down for {})",
        format_duration(down_for)
    )
}

/// A duration as a person reads it, to the whole second (`12m 30s`, `0s`).
pub fn format_duration(d: std::time::Duration) -> String {
    humantime::format_duration(std::time::Duration::from_secs(d.as_secs())).to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use chrono::{DateTime, TimeZone, Utc};

    use super::{format_duration, outage, reminder};
    use crate::domain::{HealthState, TargetState};

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000 + secs, 0).unwrap()
    }

    #[test]
    fn a_recovery_without_stored_streaks_times_from_since() {
        let mut prev = TargetState::unknown(at(0));
        prev.state = HealthState::Down;
        prev.since = at(100); // migrated mid-outage: no outage_since, no streak_since
        let mut next = prev.clone();
        next.state = HealthState::Up;
        let o = outage(&prev, &next, at(400)).expect("an outage");
        assert_eq!(o.started_at, at(100));
        assert_eq!(o.ended_at, at(400));
        assert_eq!(o.duration, std::time::Duration::from_secs(300));
    }

    #[test]
    fn durations_read_as_hours_minutes_seconds() {
        assert_eq!(
            format_duration(std::time::Duration::from_millis(750_400)),
            "12m 30s"
        );
        assert_eq!(format_duration(std::time::Duration::ZERO), "0s");
    }

    #[test]
    fn a_reminder_says_it_is_one_and_how_long() {
        assert_eq!(
            reminder(
                "shop.example.com is not responding: connection refused",
                std::time::Duration::from_secs(14_400)
            ),
            "Reminder: shop.example.com is not responding: connection refused (down for 4h)"
        );
    }
}
