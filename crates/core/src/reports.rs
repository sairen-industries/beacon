//! Recorded state changes folded into report numbers: uptime, downtime,
//! incidents, mean time to recover and the longest incident, per key and
//! per target, for any window.
//!
//! Rationale: the numbers a client asks for ("how was the shop in March?")
//! must agree with the incidents and timelines BEACON already shows, so this
//! fold derives nothing about what an incident is. It reads the segments and
//! fault intervals of `incidents::timeline` and the entries of
//! `incidents::incidents` (ruling B1), and only measures them. Nothing is
//! stored: a report is recomputed from the recorded changes each time, so
//! every month still in retention can be reported and none can drift from
//! its incidents.
//!
//! The rules:
//! - **Down** time is the key's Down segments. Degraded counts as up.
//! - **Unmeasured** time is its Unknown segments, plus BEACON fault time
//!   outside Down segments: time BEACON could not measure never counts as up,
//!   and a fault during an outage leaves the outage counted (as it leaves the
//!   incident open).
//! - **Pruned** time, before the prune horizon (the later of now minus the
//!   store's retention and the oldest kept probe, computed by
//!   `/api/reports` and applied by `unmeasured_before`), is unmeasured: a change
//!   there may have been deleted, so the first kept row's `from` state says
//!   nothing about it. After the horizon the figures are exact, because the
//!   first kept row's `from` state is the state before it.
//! - **Measured** time is the window minus unmeasured time; uptime is
//!   `(measured − down) / measured`, and `None` ("no data") when nothing was
//!   measured, never 0 % or 100 %.
//! - **Incidents** are entries of kind Incident (never BEACON faults) that
//!   started in `[from, to)`; recovery time is over those that ended in
//!   `[from, to]`, whenever they started; the longest is over every incident
//!   overlapping the window, an ongoing one measured to `to`. An incident
//!   that starts at `to` belongs to the next window, so an incident across a
//!   month end counts in the month it started, recovers in the month it ended,
//!   and splits its downtime between them.
//! - A **target**'s down and measured time are the unions of its keys', so
//!   two metrics down at once count once, and its time counts as measured
//!   while any of its metrics was measured (spec §5); its incident numbers
//!   are over all its keys' incidents together.
//!
//! Accuracy limits: months before a store's v8 upgrade take the first
//! recorded change's `from` state as the state since the month began, so
//! they can be approximate.
//!
//! The fold is pure, with no IO and no clock. Durations are whole seconds,
//! because the store keeps whole-second times.

use chrono::{DateTime, Utc};

use crate::domain::{HealthState, TargetKey};
use crate::incidents::{self, Incident, IncidentKind, KeyNow};
use crate::store::ChangeRow;

/// A half-open interval of time.
pub type Span = (DateTime<Utc>, DateTime<Utc>);

/// One report line's numbers. Durations in whole seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub measured_secs: i64,
    pub down_secs: i64,
    /// (measured − down) / measured × 100; None when nothing was measured.
    pub uptime_pct: Option<f64>,
    /// Incidents that started in [from, to).
    pub incidents: u32,
    /// Of those, the ones whose worst state was Down.
    pub down_incidents: u32,
    /// Mean duration of incidents that ended in [from, to]; None if none did.
    pub mttr_secs: Option<i64>,
    /// Longest incident overlapping the window, an ongoing one measured to
    /// `to`; None if none overlapped.
    pub longest_secs: Option<i64>,
}

/// One key's report, with the spans a target report unions.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyReport {
    pub key: TargetKey,
    pub stats: Stats,
    pub down: Vec<Span>,
    pub measured: Vec<Span>,
    /// Incident entries (kind Incident only) overlapping the window.
    pub incidents: Vec<Incident>,
}

/// `key`'s report over `[from, to]`. `rows` are that key's rows, oldest
/// first, as `Store::changes(from)` returns them; `now` is its stored state.
pub fn key_report(
    key: &TargetKey,
    rows: &[ChangeRow],
    now: Option<&KeyNow>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> KeyReport {
    let timeline = incidents::timeline(rows, now, from, to);
    let in_state = |state: HealthState| -> Vec<Span> {
        timeline
            .segments
            .iter()
            .filter(|segment| segment.state == state)
            .map(|segment| (segment.from, segment.to))
            .collect()
    };

    let down = union(in_state(HealthState::Down));
    let mut unmeasured = in_state(HealthState::Unknown);
    unmeasured.extend(subtract(&union(timeline.faults.clone()), &down));
    let measured = subtract(&union(vec![(from, to)]), &union(unmeasured));

    let incidents: Vec<Incident> = incidents::incidents(key, rows, now, from, to)
        .into_iter()
        .filter(|entry| entry.kind == IncidentKind::Incident && overlaps(entry, from, to))
        .collect();

    KeyReport {
        key: key.clone(),
        stats: stats(&down, &measured, incidents.iter(), from, to),
        down,
        measured,
        incidents,
    }
}

/// A target's headline over its keys' reports: unions of down and measured
/// spans, incident numbers over all their incidents.
pub fn target_stats(keys: &[KeyReport], from: DateTime<Utc>, to: DateTime<Utc>) -> Stats {
    let down = union(
        keys.iter()
            .flat_map(|key| key.down.iter().copied())
            .collect(),
    );
    let measured = union(
        keys.iter()
            .flat_map(|key| key.measured.iter().copied())
            .collect(),
    );
    stats(
        &down,
        &measured,
        keys.iter().flat_map(|key| key.incidents.iter()),
        from,
        to,
    )
}

/// `report` over `[from, to]` with the time before `kept_since` counted as
/// unmeasured: taken out of its down and measured spans, and its numbers
/// recomputed. Its incidents stay, since a kept row is a recorded fact.
///
/// `kept_since` is the prune horizon: the later of now minus the store's
/// retention and the oldest kept probe, as `/api/reports` computes it.
/// Before it, a change may have been deleted, so the first kept row's
/// `from` state says nothing about that time and a pruned outage would read
/// as up. A horizon at or before `from` changes nothing.
pub fn unmeasured_before(
    report: KeyReport,
    kept_since: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> KeyReport {
    if kept_since <= from {
        return report;
    }
    let lost = [(from, kept_since.min(to))];
    let down = subtract(&report.down, &lost);
    let measured = subtract(&report.measured, &lost);
    KeyReport {
        stats: stats(&down, &measured, report.incidents.iter(), from, to),
        down,
        measured,
        ..report
    }
}

/// Whether an entry overlaps `[from, to]`. One that starts at `to` belongs to
/// the next window; an ongoing one runs to `to`.
fn overlaps(entry: &Incident, from: DateTime<Utc>, to: DateTime<Utc>) -> bool {
    entry.started_at < to && entry.ended_at.is_none_or(|ended| ended >= from)
}

/// The numbers for down and measured spans (each already a union) and the
/// incidents kept for the window.
fn stats<'a>(
    down: &[Span],
    measured: &[Span],
    incidents: impl Iterator<Item = &'a Incident>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Stats {
    let down_secs = total_secs(down);
    let measured_secs = total_secs(measured);
    let uptime_pct = (measured_secs > 0)
        .then(|| (measured_secs - down_secs) as f64 * 100.0 / measured_secs as f64);

    let mut started = 0_u32;
    let mut down_incidents = 0_u32;
    let mut recovered: Vec<i64> = Vec::new();
    let mut longest: Option<i64> = None;
    for entry in incidents {
        if entry.started_at >= from && entry.started_at < to {
            started = started.saturating_add(1);
            if entry.worst == Some(HealthState::Down) {
                down_incidents = down_incidents.saturating_add(1);
            }
        }
        if let Some(ended) = entry
            .ended_at
            .filter(|ended| *ended >= from && *ended <= to)
        {
            recovered.push((ended - entry.started_at).num_seconds());
        }
        let length = (entry.ended_at.unwrap_or(to) - entry.started_at).num_seconds();
        longest = Some(longest.map_or(length, |max| max.max(length)));
    }

    Stats {
        measured_secs,
        down_secs,
        uptime_pct,
        incidents: started,
        down_incidents,
        mttr_secs: rounded_mean(&recovered),
        longest_secs: longest,
    }
}

/// The mean of non-negative whole seconds, rounded to the nearest second
/// (halves up); `None` for no values.
fn rounded_mean(values: &[i64]) -> Option<i64> {
    let count = i64::try_from(values.len())
        .ok()
        .filter(|count| *count > 0)?;
    let sum: i64 = values.iter().sum();
    Some((2 * sum + count) / (2 * count))
}

/// Spans sorted, empty ones dropped, and overlapping or touching ones merged.
fn union(mut spans: Vec<Span>) -> Vec<Span> {
    spans.retain(|(start, end)| start < end);
    spans.sort();
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// `spans` minus `cut`, both unions (sorted and disjoint); the result is too.
fn subtract(spans: &[Span], cut: &[Span]) -> Vec<Span> {
    let mut out = Vec::new();
    for &(start, end) in spans {
        let mut cursor = start;
        for &(cut_start, cut_end) in cut {
            if cut_end <= cursor || cut_start >= end {
                continue;
            }
            if cut_start > cursor {
                out.push((cursor, cut_start));
            }
            cursor = cursor.max(cut_end);
        }
        if cursor < end {
            out.push((cursor, end));
        }
    }
    out
}

/// The total length of disjoint spans, in whole seconds.
fn total_secs(spans: &[Span]) -> i64 {
    spans
        .iter()
        .map(|(start, end)| (*end - *start).num_seconds())
        .sum()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::domain::{DownReason, HealthState, RecordedChange, TargetId};
    use HealthState::{Degraded, Down, Unknown, Up};

    fn t(n: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000 + n, 0).single().unwrap()
    }

    fn key_of(metric: &str) -> TargetKey {
        TargetKey::new(TargetId("shop".into()), "p", metric)
    }

    fn key() -> TargetKey {
        key_of("m")
    }

    /// Builds one key's rows with ascending ids, in push order.
    struct Rows {
        key: TargetKey,
        rows: Vec<ChangeRow>,
    }

    impl Default for Rows {
        fn default() -> Self {
            Self::of(key())
        }
    }

    impl Rows {
        fn of(key: TargetKey) -> Self {
            Self {
                key,
                rows: Vec::new(),
            }
        }

        fn push(mut self, change: RecordedChange) -> Self {
            let id = self.rows.len() as i64 + 1;
            self.rows.push(ChangeRow {
                id,
                key: self.key.clone(),
                change,
            });
            self
        }

        fn state(self, n: i64, from: HealthState, to: HealthState) -> Self {
            let reason = (to == Down).then_some(DownReason::ResponseTimeout);
            self.push(RecordedChange::State {
                from,
                to,
                reason,
                at: t(n),
            })
        }

        fn fault(self, n: i64, reason: &str) -> Self {
            self.push(RecordedChange::FaultOpened {
                reason: reason.into(),
                at: t(n),
            })
        }

        fn resolved(self, n: i64) -> Self {
            self.push(RecordedChange::FaultResolved { at: t(n) })
        }
    }

    fn now(state: HealthState, since: i64) -> KeyNow {
        KeyNow {
            state,
            since: t(since),
            fault_since: None,
        }
    }

    fn span(from: i64, to: i64) -> Span {
        (t(from), t(to))
    }

    fn stats(
        measured: i64,
        down: i64,
        uptime: Option<f64>,
        incidents: u32,
        down_incidents: u32,
        mttr: Option<i64>,
        longest: Option<i64>,
    ) -> Stats {
        Stats {
            measured_secs: measured,
            down_secs: down,
            uptime_pct: uptime,
            incidents,
            down_incidents,
            mttr_secs: mttr,
            longest_secs: longest,
        }
    }

    #[test]
    fn an_outage_is_downtime_and_one_incident() {
        let rows = Rows::default()
            .state(0, Unknown, Up)
            .state(100, Up, Down)
            .state(400, Down, Up)
            .rows;
        let report = key_report(&key(), &rows, Some(&now(Up, 400)), t(0), t(1000));
        assert_eq!(
            report.stats,
            stats(1000, 300, Some(70.0), 1, 1, Some(300), Some(300))
        );
        assert_eq!(report.down, vec![span(100, 400)]);
        assert_eq!(report.measured, vec![span(0, 1000)]);
        assert_eq!(report.incidents.len(), 1);
        assert_eq!(report.incidents[0].started_at, t(100));
        assert_eq!(report.incidents[0].ended_at, Some(t(400)));
    }

    #[test]
    fn degraded_counts_as_up_and_is_no_incident() {
        let rows = Rows::default()
            .state(0, Unknown, Up)
            .state(100, Up, Degraded)
            .state(200, Degraded, Up)
            .rows;
        let report = key_report(&key(), &rows, Some(&now(Up, 200)), t(0), t(1000));
        assert_eq!(report.stats, stats(1000, 0, Some(100.0), 0, 0, None, None));
        assert_eq!(report.down, vec![]);
    }

    #[test]
    fn unknown_and_fault_time_is_not_measured() {
        let rows = Rows::default()
            .state(200, Unknown, Up)
            .fault(500, "probe crashed")
            .resolved(600)
            .rows;
        let report = key_report(&key(), &rows, Some(&now(Up, 200)), t(0), t(1000));
        assert_eq!(report.stats, stats(700, 0, Some(100.0), 0, 0, None, None));
        assert_eq!(report.measured, vec![span(200, 500), span(600, 1000)]);
    }

    #[test]
    fn a_fault_during_an_outage_still_counts_as_down() {
        let rows = Rows::default()
            .state(0, Unknown, Up)
            .state(100, Up, Down)
            .fault(200, "probe crashed")
            .resolved(300)
            .state(400, Down, Up)
            .rows;
        let report = key_report(&key(), &rows, Some(&now(Up, 400)), t(0), t(1000));
        assert_eq!(
            report.stats,
            stats(1000, 300, Some(70.0), 1, 1, Some(300), Some(300))
        );
        assert_eq!(report.down, vec![span(100, 400)]);
        assert_eq!(report.measured, vec![span(0, 1000)]);
    }

    #[test]
    fn nothing_measured_is_no_data() {
        // Positive control against the stub: no rows and no stored state is
        // all zeros and no data, never 0 % or 100 %.
        let report = key_report(&key(), &[], None, t(0), t(1000));
        assert_eq!(report.stats, stats(0, 0, None, 0, 0, None, None));
        assert_eq!(report.down, vec![]);
        assert_eq!(report.measured, vec![]);
        assert_eq!(report.incidents, vec![]);
        assert_eq!(
            target_stats(&[report], t(0), t(1000)),
            stats(0, 0, None, 0, 0, None, None)
        );
    }

    #[test]
    fn an_ongoing_incident_is_longest_to_the_window_end_and_not_in_mttr() {
        let rows = Rows::default()
            .state(0, Unknown, Up)
            .state(100, Up, Down)
            .state(200, Down, Up)
            .state(600, Up, Down)
            .rows;
        let report = key_report(&key(), &rows, Some(&now(Down, 600)), t(0), t(1000));
        assert_eq!(
            report.stats,
            stats(1000, 500, Some(50.0), 2, 2, Some(100), Some(400))
        );
        assert_eq!(report.down, vec![span(100, 200), span(600, 1000)]);
        assert_eq!(report.incidents.len(), 2);
        assert_eq!(report.incidents[1].ended_at, None);
    }

    #[test]
    fn an_incident_across_the_month_end_splits_its_downtime() {
        let rows = Rows::default()
            .state(0, Unknown, Up)
            .state(900, Up, Down)
            .state(1300, Down, Up)
            .rows;
        let stored = now(Up, 1300);

        // The month it started: one incident, its downtime up to the month
        // end, no recovery yet, and its full closed duration as the longest.
        let first = key_report(&key(), &rows, Some(&stored), t(0), t(1000));
        assert_eq!(
            first.stats,
            stats(1000, 100, Some(90.0), 1, 1, None, Some(400))
        );
        assert_eq!(first.down, vec![span(900, 1000)]);

        // The month it ended: not a new incident, the rest of its downtime,
        // and its recovery time.
        let second = key_report(&key(), &rows, Some(&stored), t(1000), t(2000));
        assert_eq!(
            second.stats,
            stats(1000, 300, Some(70.0), 0, 0, Some(400), Some(400))
        );
        assert_eq!(second.down, vec![span(1000, 1300)]);
    }

    #[test]
    fn a_past_window_ignores_later_rows() {
        let rows = Rows::default()
            .state(0, Unknown, Up)
            .state(1500, Up, Down)
            .rows;
        let report = key_report(&key(), &rows, Some(&now(Down, 1500)), t(0), t(1000));
        assert_eq!(report.stats, stats(1000, 0, Some(100.0), 0, 0, None, None));
        assert_eq!(report.down, vec![]);
        assert_eq!(report.measured, vec![span(0, 1000)]);
        assert_eq!(report.incidents, vec![]);
    }

    #[test]
    fn a_targets_overlapping_outages_count_once() {
        let a = Rows::of(key_of("a"))
            .state(0, Unknown, Up)
            .state(100, Up, Down)
            .state(400, Down, Up)
            .rows;
        let b = Rows::of(key_of("b"))
            .state(0, Unknown, Up)
            .state(300, Up, Down)
            .state(500, Down, Up)
            .rows;
        let reports = [
            key_report(&key_of("a"), &a, Some(&now(Up, 400)), t(0), t(1000)),
            key_report(&key_of("b"), &b, Some(&now(Up, 500)), t(0), t(1000)),
        ];
        assert_eq!(
            target_stats(&reports, t(0), t(1000)),
            stats(1000, 400, Some(60.0), 2, 2, Some(250), Some(300))
        );
    }

    #[test]
    fn faults_are_never_incidents() {
        let rows = Rows::default()
            .state(0, Unknown, Up)
            .fault(300, "probe crashed")
            .resolved(500)
            .rows;
        let report = key_report(&key(), &rows, Some(&now(Up, 0)), t(0), t(1000));
        assert_eq!(report.stats, stats(800, 0, Some(100.0), 0, 0, None, None));
        assert_eq!(report.incidents, vec![]);
    }

    #[test]
    fn time_before_the_kept_history_is_unmeasured() {
        // After a prune, the first kept row's `from` state (Up at 600) says
        // nothing about the time before the prune horizon (500), whose
        // outages may have been deleted: that time is unmeasured, never up.
        let rows = Rows::default()
            .state(600, Up, Down)
            .state(700, Down, Up)
            .rows;
        let report = unmeasured_before(
            key_report(&key(), &rows, Some(&now(Up, 700)), t(0), t(1000)),
            t(500),
            t(0),
            t(1000),
        );
        assert_eq!(
            report.stats,
            stats(500, 100, Some(80.0), 1, 1, Some(100), Some(100))
        );
        assert_eq!(report.measured, vec![span(500, 1000)]);
        assert_eq!(report.down, vec![span(600, 700)]);
    }

    #[test]
    fn a_window_wholly_before_the_kept_history_is_no_data() {
        // Down and measured time before the horizon both go, so the window
        // reads no data rather than the kept state; an incident whose rows
        // were kept is still a recorded incident.
        let rows = Rows::default()
            .state(0, Unknown, Up)
            .state(100, Up, Down)
            .state(300, Down, Up)
            .rows;
        let report = unmeasured_before(
            key_report(&key(), &rows, Some(&now(Up, 300)), t(0), t(1000)),
            t(2000),
            t(0),
            t(1000),
        );
        assert_eq!(report.stats, stats(0, 0, None, 1, 1, Some(200), Some(200)));
        assert_eq!(report.measured, vec![]);
        assert_eq!(report.down, vec![]);
    }

    #[test]
    fn a_window_inside_the_kept_history_is_unchanged() {
        // Positive control against the stub: a horizon at or before `from`
        // changes nothing.
        let rows = Rows::default()
            .state(0, Unknown, Up)
            .state(100, Up, Down)
            .state(400, Down, Up)
            .rows;
        let report = key_report(&key(), &rows, Some(&now(Up, 400)), t(0), t(1000));
        assert_eq!(
            unmeasured_before(report.clone(), t(0), t(0), t(1000)),
            report
        );
        assert_eq!(
            unmeasured_before(report.clone(), t(-50), t(0), t(1000)),
            report
        );
    }
}
