//! Recorded state changes folded into incidents and timelines.
//!
//! Rationale: the scheduler records raw facts (`Store::record_change`); what
//! an operator reads is incidents and a timeline. This one fold derives both,
//! so the API and every screen agree on what an incident is, and the browser
//! only draws.
//!
//! The incident rule (per target, plugin and metric): an incident is an
//! outage. It opens at a confirmed change to down, stays open while the key
//! is down or degraded (a partial recovery is not the end of the outage), and
//! closes at the next change to up or unknown. Its reason is the opening
//! down's reason, and its `worst` is always down (the field stays for the
//! API's shape). A run that is only ever degraded is a warning, not an
//! incident: it opens nothing, though the timeline still draws it.
//!
//! BEACON faults are never incidents (monitoring semantics): a fault means
//! BEACON could not measure the key, not that the customer's site failed. A
//! fault is its own entry, from `FaultOpened` to the next `FaultResolved`, and
//! never opens, closes or extends an incident: a fault during an outage
//! leaves the outage open, and a fault alone opens nothing.
//!
//! The fold is pure, with no IO and no clock: the rows, the key's stored
//! state and the window are arguments. That keeps every rule a unit test away
//! and lets the same function serve any window without reading time itself.
//! Rows are processed in slice order, which the store gives as (`at`, `id`),
//! so two changes in one second fold in the order they were recorded.
//!
//! A key with no state rows (a store from before v8, or a key never changed)
//! falls back to its stored state: an ongoing down state is one incident
//! from `since`, and the timeline is unknown before `since`. A key
//! with no fault rows and an open fault shows it from `fault_since`.

use chrono::{DateTime, Utc};

use crate::domain::{HealthState, RecordedChange, TargetKey};
use crate::store::ChangeRow;

/// A key's stored state now, from `Store::status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyNow {
    /// The stored health state.
    pub state: HealthState,
    /// When the key entered `state`.
    pub since: DateTime<Utc>,
    /// When the open BEACON fault opened; `None` while none is open.
    pub fault_since: Option<DateTime<Utc>>,
}

/// Whether an entry is a customer-facing incident or BEACON's own fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncidentKind {
    /// The key was confirmed Down (an outage).
    Incident,
    /// BEACON could not measure the key.
    BeaconFault,
}

/// One incident or BEACON fault for one key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incident {
    pub key: TargetKey,
    pub kind: IncidentKind,
    pub started_at: DateTime<Utc>,
    /// `None` while ongoing.
    pub ended_at: Option<DateTime<Utc>>,
    /// Always Down for an incident; `None` for a fault.
    pub worst: Option<HealthState>,
    /// The opening Down's reason (incident), or the fault's reason, as text:
    /// a `DownReason` through its `Display`.
    pub reason: Option<String>,
}

/// One stretch of a key's timeline in a single state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub state: HealthState,
}

/// A key's timeline over a window: its state segments and fault intervals.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyTimeline {
    pub segments: Vec<Segment>,
    pub faults: Vec<(DateTime<Utc>, DateTime<Utc>)>,
}

/// Incidents and faults for `key` overlapping `[from, to]` (ongoing ones
/// always), oldest first. `rows` are that key's rows, oldest first.
pub fn incidents(
    key: &TargetKey,
    rows: &[ChangeRow],
    now: Option<&KeyNow>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<Incident> {
    // Each entry keeps the index of the row that opened it, so entries
    // opened in one second list in the order they were recorded.
    let mut entries: Vec<(usize, Incident)> = Vec::new();
    let mut incident: Option<(usize, Incident)> = None;
    let mut fault: Option<(usize, Incident)> = None;
    let mut saw_state = false;
    let mut saw_fault = false;

    for (i, row) in rows.iter().filter(|row| row.key == *key).enumerate() {
        match &row.change {
            RecordedChange::State {
                to: next,
                reason,
                at,
                ..
            } => {
                saw_state = true;
                match next {
                    HealthState::Down => {
                        // A change to down with no incident open opens one;
                        // a change back to down while one is open (down,
                        // degraded, down) continues it.
                        let (_, open) = incident.get_or_insert_with(|| {
                            let mut open = new_entry(key, IncidentKind::Incident, *at);
                            open.worst = Some(HealthState::Down);
                            (i, open)
                        });
                        if open.reason.is_none() {
                            open.reason = reason.as_ref().map(ToString::to_string);
                        }
                    }
                    // Degraded keeps an open incident open and opens none.
                    HealthState::Degraded => {}
                    HealthState::Up | HealthState::Unknown => {
                        if let Some((opened, mut closed)) = incident.take() {
                            closed.ended_at = Some(*at);
                            entries.push((opened, closed));
                        }
                    }
                }
            }
            RecordedChange::FaultOpened { reason, at } => {
                saw_fault = true;
                if fault.is_none() {
                    let mut open = new_entry(key, IncidentKind::BeaconFault, *at);
                    open.reason = Some(reason.clone());
                    fault = Some((i, open));
                }
            }
            RecordedChange::FaultResolved { at } => {
                saw_fault = true;
                if let Some((opened, mut closed)) = fault.take() {
                    closed.ended_at = Some(*at);
                    entries.push((opened, closed));
                }
            }
        }
    }
    entries.extend(incident);
    entries.extend(fault);

    if let Some(now) = now {
        if !saw_state && now.state == HealthState::Down {
            let mut open = new_entry(key, IncidentKind::Incident, now.since);
            open.worst = Some(HealthState::Down);
            entries.push((usize::MAX, open));
        }
        if let Some(since) = now.fault_since.filter(|_| !saw_fault) {
            entries.push((usize::MAX, new_entry(key, IncidentKind::BeaconFault, since)));
        }
    }

    entries.sort_by_key(|(opened, entry)| (entry.started_at, *opened));
    entries
        .into_iter()
        .map(|(_, entry)| entry)
        .filter(|entry| match entry.ended_at {
            None => true,
            Some(ended) => entry.started_at <= to && ended >= from,
        })
        .collect()
}

/// The `started_at` of the incident still open at the end of `rows`, by the
/// rules `incidents` folds with; `None` when none is open. `rows` are one
/// key's rows, oldest first; fault rows never open or close an incident.
pub fn open_incident_start(rows: &[ChangeRow]) -> Option<DateTime<Utc>> {
    let mut open: Option<DateTime<Utc>> = None;
    for row in rows {
        if let RecordedChange::State { to, at, .. } = &row.change {
            match to {
                // Opens one when none is open; continues an open one.
                HealthState::Down => {
                    open.get_or_insert(*at);
                }
                // Keeps an open incident open and opens none.
                HealthState::Degraded => {}
                HealthState::Up | HealthState::Unknown => open = None,
            }
        }
    }
    open
}

fn new_entry(key: &TargetKey, kind: IncidentKind, at: DateTime<Utc>) -> Incident {
    Incident {
        key: key.clone(),
        kind,
        started_at: at,
        ended_at: None,
        worst: None,
        reason: None,
    }
}

/// `key`'s segments covering exactly `[from, to]`, adjacent segments of one
/// state merged, and its fault intervals clipped to the window.
pub fn timeline(
    rows: &[ChangeRow],
    now: Option<&KeyNow>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> KeyTimeline {
    if from > to {
        return KeyTimeline::default();
    }
    KeyTimeline {
        segments: segments(rows, now, from, to),
        faults: fault_intervals(rows, now, from, to),
    }
}

fn segments(
    rows: &[ChangeRow],
    now: Option<&KeyNow>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<Segment> {
    let changes: Vec<(DateTime<Utc>, HealthState, HealthState)> = rows
        .iter()
        .filter_map(|row| match row.change {
            RecordedChange::State {
                from: before,
                to: after,
                at,
                ..
            } => Some((at, before, after)),
            _ => None,
        })
        .collect();

    // The state at `from`, and the changes after it inside the window.
    let (initial, steps): (HealthState, Vec<(DateTime<Utc>, HealthState)>) = if changes.is_empty() {
        match now {
            Some(now) if now.since > from => (HealthState::Unknown, vec![(now.since, now.state)]),
            Some(now) => (now.state, Vec::new()),
            None => (HealthState::Unknown, Vec::new()),
        }
    } else {
        let initial = match changes.iter().find(|(at, _, _)| *at >= from) {
            Some((_, before, _)) => *before,
            None => changes
                .last()
                .map_or(HealthState::Unknown, |(_, _, after)| *after),
        };
        let steps = changes.iter().map(|(at, _, after)| (*at, *after)).collect();
        (initial, steps)
    };

    let mut out: Vec<Segment> = Vec::new();
    let mut cursor = from;
    let mut state = initial;
    for (at, next) in steps {
        if at < from || at > to {
            continue;
        }
        if at > cursor {
            push_merged(&mut out, cursor, at, state);
            cursor = at;
        }
        state = next;
    }
    if cursor < to || out.is_empty() {
        push_merged(&mut out, cursor, to, state);
    }
    out
}

/// Appends `[from, to)` in `state`, extending the last segment when it is
/// in the same state.
fn push_merged(out: &mut Vec<Segment>, from: DateTime<Utc>, to: DateTime<Utc>, state: HealthState) {
    match out.last_mut() {
        Some(last) if last.state == state => last.to = to,
        _ => out.push(Segment { from, to, state }),
    }
}

fn fault_intervals(
    rows: &[ChangeRow],
    now: Option<&KeyNow>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let mut intervals = Vec::new();
    let mut open: Option<DateTime<Utc>> = None;
    let mut saw_fault = false;
    for row in rows {
        match row.change {
            RecordedChange::FaultOpened { at, .. } => {
                saw_fault = true;
                open.get_or_insert(at);
            }
            RecordedChange::FaultResolved { at } => {
                saw_fault = true;
                if let Some(start) = open.take() {
                    intervals.push((start, at));
                }
            }
            RecordedChange::State { .. } => {}
        }
    }
    if !saw_fault {
        open = now.and_then(|now| now.fault_since);
    }
    // An open fault runs to the window's end.
    if let Some(start) = open {
        intervals.push((start, to.max(start)));
    }
    intervals
        .into_iter()
        .filter(|(start, end)| *start <= to && *end >= from)
        .map(|(start, end)| (start.max(from), end.min(to)))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::domain::{DownReason, RecordedChange, TargetId};
    use HealthState::{Degraded, Down, Unknown, Up};

    fn t(n: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000 + n, 0).single().unwrap()
    }

    fn key() -> TargetKey {
        TargetKey::new(TargetId("shop".into()), "p", "m")
    }

    /// Builds one key's rows with ascending ids, in push order.
    #[derive(Default)]
    struct Rows(Vec<ChangeRow>);

    impl Rows {
        fn push(mut self, change: RecordedChange) -> Self {
            let id = self.0.len() as i64 + 1;
            self.0.push(ChangeRow {
                id,
                key: key(),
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

    fn incident(
        started: i64,
        ended: Option<i64>,
        worst: HealthState,
        reason: Option<DownReason>,
    ) -> Incident {
        Incident {
            key: key(),
            kind: IncidentKind::Incident,
            started_at: t(started),
            ended_at: ended.map(t),
            worst: Some(worst),
            reason: reason.map(|r| r.to_string()),
        }
    }

    fn fault(started: i64, ended: Option<i64>, reason: Option<&str>) -> Incident {
        Incident {
            key: key(),
            kind: IncidentKind::BeaconFault,
            started_at: t(started),
            ended_at: ended.map(t),
            worst: None,
            reason: reason.map(str::to_string),
        }
    }

    fn seg(from: i64, to: i64, state: HealthState) -> Segment {
        Segment {
            from: t(from),
            to: t(to),
            state,
        }
    }

    fn now(state: HealthState, since: i64, fault_since: Option<i64>) -> KeyNow {
        KeyNow {
            state,
            since: t(since),
            fault_since: fault_since.map(t),
        }
    }

    #[test]
    fn open_incident_start_spans_degraded() {
        let rows = Rows::default()
            .state(1, Up, Down)
            .fault(2, "probe runner unavailable")
            .state(5, Down, Degraded)
            .resolved(6)
            .state(9, Degraded, Down)
            .0;
        assert_eq!(open_incident_start(&rows), Some(t(1)));

        let rows = Rows(rows).state(12, Down, Up).0;
        assert_eq!(open_incident_start(&rows), None);

        let rows = Rows(rows).state(20, Up, Down).0;
        assert_eq!(
            open_incident_start(&rows),
            Some(t(20)),
            "a later outage opens a new incident"
        );
        let degraded_only = Rows::default().state(1, Up, Degraded).0;
        assert_eq!(open_incident_start(&degraded_only), None);
    }

    #[test]
    fn an_outage_is_one_closed_incident() {
        let rows = Rows::default()
            .state(1, Unknown, Up)
            .state(10, Up, Down)
            .state(20, Down, Up)
            .0;
        let now = now(Up, 20, None);
        assert_eq!(
            incidents(&key(), &rows, Some(&now), t(0), t(100)),
            vec![incident(
                10,
                Some(20),
                Down,
                Some(DownReason::ResponseTimeout)
            )]
        );
    }

    #[test]
    fn down_then_degraded_then_up_is_one_incident_with_worst_down() {
        let rows = Rows::default()
            .state(10, Up, Down)
            .state(20, Down, Degraded)
            .state(30, Degraded, Up)
            .0;
        assert_eq!(
            incidents(&key(), &rows, None, t(0), t(100)),
            vec![incident(
                10,
                Some(30),
                Down,
                Some(DownReason::ResponseTimeout)
            )]
        );
    }

    #[test]
    fn degraded_alone_is_no_incident() {
        let rows = Rows::default()
            .state(10, Up, Degraded)
            .state(20, Degraded, Up)
            .0;
        assert_eq!(incidents(&key(), &rows, None, t(0), t(100)), vec![]);

        // An ongoing degraded run opens none either.
        let rows = Rows::default().state(10, Up, Degraded).0;
        let now = now(Degraded, 10, None);
        assert_eq!(incidents(&key(), &rows, Some(&now), t(0), t(100)), vec![]);

        // The timeline still draws it.
        assert_eq!(
            timeline(&rows, Some(&now), t(0), t(100)).segments,
            vec![seg(0, 10, Up), seg(10, 100, Degraded)]
        );
    }

    #[test]
    fn degraded_then_down_opens_at_the_down() {
        let rows = Rows::default()
            .state(10, Up, Degraded)
            .state(20, Degraded, Down)
            .state(30, Down, Degraded)
            .state(40, Degraded, Up)
            .0;
        assert_eq!(
            incidents(&key(), &rows, None, t(0), t(100)),
            vec![incident(
                20,
                Some(40),
                Down,
                Some(DownReason::ResponseTimeout)
            )]
        );
    }

    #[test]
    fn down_degraded_down_is_one_incident() {
        let rows = Rows::default()
            .state(10, Up, Down)
            .state(20, Down, Degraded)
            .push(RecordedChange::State {
                from: Degraded,
                to: Down,
                reason: Some(DownReason::BadStatus(503)),
                at: t(30),
            })
            .state(40, Down, Up)
            .0;
        assert_eq!(
            incidents(&key(), &rows, None, t(0), t(100)),
            vec![incident(
                10,
                Some(40),
                Down,
                Some(DownReason::ResponseTimeout)
            )],
            "a partial recovery is not the end of the outage, and the \
             reason is the opening Down's"
        );
    }

    #[test]
    fn down_then_up_closes() {
        let rows = Rows::default()
            .state(10, Up, Down)
            .state(20, Down, Up)
            .state(30, Up, Down)
            .0;
        let now = now(Down, 30, None);
        assert_eq!(
            incidents(&key(), &rows, Some(&now), t(0), t(100)),
            vec![
                incident(10, Some(20), Down, Some(DownReason::ResponseTimeout)),
                incident(30, None, Down, Some(DownReason::ResponseTimeout)),
            ]
        );
    }

    #[test]
    fn faults_are_unchanged() {
        // A fault alone, a fault during an outage, and an open fault known
        // only from the stored state are each their own entry.
        let rows = Rows::default()
            .state(1, Unknown, Up)
            .fault(10, "probe crashed")
            .resolved(20)
            .state(30, Up, Down)
            .fault(40, "probe crashed again")
            .resolved(50)
            .state(60, Down, Up)
            .0;
        let now = now(Up, 60, None);
        assert_eq!(
            incidents(&key(), &rows, Some(&now), t(0), t(100)),
            vec![
                fault(10, Some(20), Some("probe crashed")),
                incident(30, Some(60), Down, Some(DownReason::ResponseTimeout)),
                fault(40, Some(50), Some("probe crashed again")),
            ]
        );

        let stored = self::now(Up, 5, Some(70));
        assert_eq!(
            incidents(&key(), &[], Some(&stored), t(0), t(100)),
            vec![fault(70, None, None)]
        );
    }

    #[test]
    fn a_fault_inside_an_outage_is_separate_and_leaves_it_open() {
        let rows = Rows::default()
            .state(10, Up, Down)
            .fault(20, "probe crashed")
            .resolved(30)
            .0;
        let now = now(Down, 10, None);
        assert_eq!(
            incidents(&key(), &rows, Some(&now), t(0), t(100)),
            vec![
                incident(10, None, Down, Some(DownReason::ResponseTimeout)),
                fault(20, Some(30), Some("probe crashed")),
            ]
        );
    }

    #[test]
    fn a_fault_alone_opens_no_incident() {
        let rows = Rows::default()
            .state(1, Unknown, Up)
            .fault(10, "probe crashed")
            .resolved(20)
            .0;
        let now = now(Up, 1, None);
        assert_eq!(
            incidents(&key(), &rows, Some(&now), t(0), t(100)),
            vec![fault(10, Some(20), Some("probe crashed"))]
        );
    }

    #[test]
    fn an_ongoing_incident_has_no_end() {
        let rows = Rows::default()
            .state(1, Unknown, Up)
            .state(10, Up, Degraded)
            .state(20, Degraded, Down)
            .0;
        let now = now(Down, 20, None);
        assert_eq!(
            incidents(&key(), &rows, Some(&now), t(50), t(100)),
            vec![incident(20, None, Down, Some(DownReason::ResponseTimeout))]
        );
    }

    #[test]
    fn an_incident_running_into_the_window_keeps_its_real_start() {
        let rows = Rows::default()
            .state(10, Up, Down)
            .state(20, Down, Degraded)
            .state(60, Degraded, Up)
            .0;
        assert_eq!(
            incidents(&key(), &rows, None, t(50), t(100)),
            vec![incident(
                10,
                Some(60),
                Down,
                Some(DownReason::ResponseTimeout)
            )]
        );
    }

    #[test]
    fn an_incident_that_ended_before_the_window_is_not_listed() {
        let rows = Rows::default()
            .state(10, Up, Down)
            .state(20, Down, Up)
            .fault(25, "probe crashed")
            .resolved(30)
            .state(60, Up, Down)
            .0;
        let now = now(Down, 60, None);
        assert_eq!(
            incidents(&key(), &rows, Some(&now), t(50), t(100)),
            vec![incident(60, None, Down, Some(DownReason::ResponseTimeout))]
        );
    }

    #[test]
    fn a_key_with_no_rows_falls_back_to_its_stored_state() {
        let stored = now(Down, 10, Some(30));
        assert_eq!(
            incidents(&key(), &[], Some(&stored), t(50), t(100)),
            vec![incident(10, None, Down, None), fault(30, None, None)]
        );
        assert_eq!(
            timeline(&[], Some(&stored), t(50), t(100)),
            KeyTimeline {
                segments: vec![seg(50, 100, Down)],
                faults: vec![(t(50), t(100))],
            }
        );

        let degraded = now(Degraded, 60, None);
        assert_eq!(
            incidents(&key(), &[], Some(&degraded), t(50), t(100)),
            vec![],
            "a stored degraded state is no incident"
        );
        assert_eq!(
            timeline(&[], Some(&degraded), t(50), t(100)).segments,
            vec![seg(50, 60, Unknown), seg(60, 100, Degraded)]
        );

        let up = now(Up, 10, None);
        assert_eq!(incidents(&key(), &[], Some(&up), t(50), t(100)), vec![]);
        assert_eq!(incidents(&key(), &[], None, t(50), t(100)), vec![]);
        assert_eq!(
            timeline(&[], None, t(50), t(100)).segments,
            vec![seg(50, 100, Unknown)]
        );
    }

    #[test]
    fn same_second_rows_fold_in_id_order() {
        let rows = Rows::default()
            .state(1, Unknown, Up)
            .state(10, Up, Down)
            .state(10, Down, Up)
            .0;
        let now = now(Up, 10, None);
        assert_eq!(
            incidents(&key(), &rows, Some(&now), t(0), t(100)),
            vec![incident(
                10,
                Some(10),
                Down,
                Some(DownReason::ResponseTimeout)
            )]
        );
        assert_eq!(
            timeline(&rows, Some(&now), t(0), t(100)).segments,
            vec![seg(0, 1, Unknown), seg(1, 100, Up)]
        );
    }

    #[test]
    fn segments_cover_the_window_exactly() {
        let rows = Rows::default()
            .state(5, Unknown, Up)
            .state(20, Up, Down)
            .state(40, Down, Degraded)
            .state(60, Degraded, Up)
            .0;
        let now = now(Up, 60, None);
        let segments = timeline(&rows, Some(&now), t(10), t(80)).segments;
        assert_eq!(
            segments,
            vec![
                seg(10, 20, Up),
                seg(20, 40, Down),
                seg(40, 60, Degraded),
                seg(60, 80, Up),
            ]
        );
        assert_eq!(segments.first().unwrap().from, t(10));
        assert_eq!(segments.last().unwrap().to, t(80));
        for pair in segments.windows(2) {
            assert_eq!(pair[0].to, pair[1].from, "gap or overlap in {segments:?}");
            assert_ne!(pair[0].state, pair[1].state, "unmerged in {segments:?}");
        }
    }

    #[test]
    fn segments_before_the_first_change_use_its_from_state() {
        // The row's `from` wins over the stored state's `since`, which
        // would otherwise make the start of the window Unknown.
        let rows = Rows::default().state(30, Degraded, Up).0;
        let now = now(Up, 30, None);
        assert_eq!(
            timeline(&rows, Some(&now), t(0), t(50)).segments,
            vec![seg(0, 30, Degraded), seg(30, 50, Up)]
        );

        // With no change inside the window, the latest earlier change's
        // `to` holds across it.
        let rows = Rows::default().state(5, Up, Down).0;
        let now = self::now(Down, 5, None);
        assert_eq!(
            timeline(&rows, Some(&now), t(10), t(50)).segments,
            vec![seg(10, 50, Down)]
        );
    }

    #[test]
    fn a_target_added_mid_window_is_unknown_before_its_first_change() {
        let rows = Rows::default().state(40, Unknown, Up).0;
        let stored = now(Up, 40, None);
        assert_eq!(
            timeline(&rows, Some(&stored), t(0), t(100)).segments,
            vec![seg(0, 40, Unknown), seg(40, 100, Up)]
        );
        assert_eq!(
            timeline(&[], Some(&stored), t(0), t(100)).segments,
            vec![seg(0, 40, Unknown), seg(40, 100, Up)]
        );
    }

    #[test]
    fn fault_intervals_are_clipped_to_the_window() {
        let rows = Rows::default()
            .state(0, Unknown, Up)
            .fault(1, "a")
            .resolved(3)
            .fault(5, "b")
            .resolved(20)
            .fault(40, "c")
            .resolved(50)
            .fault(90, "d")
            .resolved(99)
            .0;
        let now = now(Up, 0, None);
        assert_eq!(
            timeline(&rows, Some(&now), t(10), t(95)).faults,
            vec![(t(10), t(20)), (t(40), t(50)), (t(90), t(95))]
        );

        // An open fault runs to the window's end.
        let rows = Rows::default().state(0, Unknown, Up).fault(90, "d").0;
        let now = self::now(Up, 0, Some(90));
        assert_eq!(
            timeline(&rows, Some(&now), t(10), t(95)).faults,
            vec![(t(90), t(95))]
        );
    }
}
