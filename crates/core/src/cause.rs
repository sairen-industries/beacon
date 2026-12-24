//! The cause verifier's rules: from one incident's evidence bundle to a
//! cause category.
//!
//! Rationale: an availability Down says that a target stopped answering, not
//! why. `classify` is a pure function of the bundle, so every rule is tested
//! here with plain values, and the host that gathers evidence (Task 10) only
//! has to fill a bundle. The rules lean one way on purpose: the one outcome
//! that must never happen is a real crash worded as "Planned?". Evidence that
//! cannot be tied to this outage (an older stop, facts written before the
//! incident began, a start BEACON cannot see) is ignored rather than counted,
//! and crash evidence beside a stop request makes the cause `unknown`, never
//! `clean_stop`.

use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::diagnosis::{
    Cause, ChangeAction, ChangeEvent, CoFailure, EvidenceBundle, Fact, StoredChangeEvent, Verdict,
};
use crate::domain::before;
use crate::evidence::Diagnoser;

/// The diagnoser id the cause verifier's diagnoses are stored under.
pub const CAUSE_VERIFIER_ID: &str = "cause-verifier";

/// How long before an incident's start a stop request still counts as its
/// cause, and the span the incidents API lists change events over. 10 min
/// (the spec's default): a stop takes effect within seconds to a minute, and
/// the first failing probe follows within one probe interval (60 s by
/// default) plus a timeout. Ten minutes covers a slow guest shutdown and a
/// long interval, and is still short enough that a stop from an earlier piece
/// of work cannot explain this outage.
pub const EVIDENCE_WINDOW: Duration = Duration::from_secs(600);

/// The windows the rules apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CauseRules {
    /// How long before an incident's `started_at` a stop request still
    /// counts as this outage's. The incidents API lists the change events in
    /// `EVIDENCE_WINDOW`, so the daemon runs the rules with that value
    /// (`wiring`'s tests hold it).
    pub evidence_window: Duration,
    /// How close two targets' incidents must open to be shared.
    pub co_failure_window: Duration,
}

impl Default for CauseRules {
    fn default() -> Self {
        Self {
            evidence_window: EVIDENCE_WINDOW,
            // 90 s (the spec's default): targets behind one failure are seen
            // failing within about one probe interval (60 s) of each other,
            // plus confirmation jitter.
            co_failure_window: Duration::from_secs(90),
        }
    }
}

/// The cause verifier, core's own diagnoser.
#[derive(Debug, Clone, Copy, Default)]
pub struct CauseVerifier {
    pub rules: CauseRules,
}

#[async_trait::async_trait]
impl Diagnoser for CauseVerifier {
    fn id(&self) -> &str {
        CAUSE_VERIFIER_ID
    }

    /// The rules, applied by `classify`.
    async fn diagnose(&self, bundle: &EvidenceBundle) -> Verdict {
        classify(bundle, &self.rules)
    }
}

/// Puts one incident in a cause category from its evidence.
///
/// The rules, in order (every evidence line names its source and time):
///
/// 1. A change event in the target's scope is a qualifying stop request
///    only if (a) it is later than that scope's most recent known start (a
///    guest's `last_start`, a container's `started_at`, or a `Start` event),
///    (b) it falls within `evidence_window` before the incident began or
///    before the Down was confirmed, waived for an incident opened from
///    `Unknown` (plan deviation 2), and (c) it stopped the thing: a stop or
///    shutdown of a guest that is not running, a reboot or migrate only
///    under (b) unwaived, or a Docker stop or stopping kill followed by the
///    container's exit.
/// 2. Crash evidence: an OOM kill since the container's last start; a
///    container that exited close to the incident with no qualifying
///    request; a `failed` unit; a stopped guest with a known last start and
///    no qualifying request. Container facts written before the incident
///    began are not evidence of it. A crash line beside a stop request
///    that did not qualify names that request and why, rather than saying
///    no stop was requested.
/// 3. OOM is `Crash` whatever else holds; crash evidence beside a request
///    is `Unknown`; crash evidence alone is `Crash`; a request alone is
///    `CleanStop`; anything else is `Unknown`.
/// 4. A clean stop inside one of the target's own silences is `Planned`
///    until the silence ends.
/// 5. `shared_with` lists other targets whose incidents opened within
///    `co_failure_window`, whatever the cause.
/// 6. Each source that could not answer adds its line.
pub fn classify(bundle: &EvidenceBundle, rules: &CauseRules) -> Verdict {
    let window = rules.evidence_window;
    let started = bundle.incident.started_at;
    let mut notes = Vec::new();
    if bundle.scope.is_empty() {
        notes.push(format!(
            "scope: the target names nothing behind it, so nothing could be checked for the incident that began at {}",
            when(started)
        ));
    }

    // Only evidence about what the target names counts, and container facts
    // written before the incident began say nothing about it.
    let in_scope = |key: &str| bundle.scope.iter().any(|s| s == key);
    let mut facts: Vec<&Fact> = Vec::new();
    for fact in bundle.facts.iter().filter(|f| in_scope(fact_scope(f))) {
        if let Fact::Container {
            scope, written_at, ..
        } = fact
        {
            if *written_at < started {
                let (source, item) = split_key(scope);
                notes.push(format!(
                    "{source}: the facts for {item} were written at {}, before the incident began at {}, so they are not evidence of it",
                    when(*written_at),
                    when(started)
                ));
                continue;
            }
        }
        facts.push(fact);
    }
    let events: Vec<&StoredChangeEvent> = bundle
        .changes
        .iter()
        .filter(|e| in_scope(&e.event.scope))
        .collect();

    // Rule 1.
    let qualifying: Vec<&StoredChangeEvent> = events
        .iter()
        .copied()
        .filter(|e| qualifies(e, &events, &facts, bundle, window))
        .collect();
    let requested = |scope: &str| qualifying.iter().any(|e| e.event.scope == scope);

    // Rule 2.
    let mut oom = Vec::new();
    let mut crash = Vec::new();
    // What was seen that explains nothing, for an unknown that would
    // otherwise say nothing at all.
    let mut seen = Vec::new();
    for fact in &facts {
        match fact {
            Fact::Container {
                scope,
                running,
                started_at,
                finished_at,
                exit_code,
                oom_killed,
                written_at,
            } => {
                let (source, item) = split_key(scope);
                let ended_since_start = match (started_at, finished_at) {
                    (Some(start), Some(end)) => end > start,
                    _ => false,
                };
                if *oom_killed && ended_since_start {
                    if let Some(end) = finished_at {
                        oom.push(format!(
                            "{source}: container {item} was killed for running out of memory at {}",
                            when(*end)
                        ));
                    }
                    continue;
                }
                if *running {
                    seen.push(format!(
                        "{source}: container {item} was running as of {}, so its facts do not explain this outage",
                        when(*written_at)
                    ));
                    continue;
                }
                let Some(end) = finished_at else { continue };
                if requested(scope) {
                    continue;
                }
                // An exit long before the incident is not this outage's: a
                // container found already exited, whose exit has no event
                // history, is unknown (spec, Docker classification).
                if *end < before(started, window) || *end > bundle.detected_at {
                    notes.push(format!(
                        "{source}: container {item} exited at {}, outside this incident's evidence window ({} to {}), so its exit is not tied to this outage",
                        when(*end),
                        when(before(started, window)),
                        when(bundle.detected_at)
                    ));
                    continue;
                }
                let exit =
                    exit_code.map_or_else(|| "exited".to_string(), |c| format!("exited {c}"));
                let denied = unexplained(scope, &events, &facts, bundle, window)
                    .unwrap_or_else(|| "no stop requested".to_string());
                crash.push(format!(
                    "{source}: container {item} {exit} at {}, {denied}",
                    when(*end)
                ));
            }
            Fact::Unit { scope, state } => {
                let (source, item) = split_key(scope);
                if state == "failed" {
                    crash.push(format!(
                        "{source}: unit {item} is failed as of {}",
                        when(bundle.detected_at)
                    ));
                } else {
                    seen.push(format!(
                        "{source}: unit {item} is {state} as of {}, which does not say who stopped it",
                        when(bundle.detected_at)
                    ));
                }
            }
            Fact::Guest {
                scope,
                running: false,
                last_start,
            } => {
                let (source, item) = split_key(scope);
                match last_start {
                    Some(start) if !requested(scope) => {
                        crash.push(match unexplained(scope, &events, &facts, bundle, window) {
                            Some(denied) => format!(
                                "{source}: guest {item} is not running as of {} (last started at {}), and {denied}",
                                when(bundle.detected_at),
                                when(*start)
                            ),
                            None => format!(
                                "{source}: guest {item} is not running as of {}, and no stop requested since it last started at {}",
                                when(bundle.detected_at),
                                when(*start)
                            ),
                        });
                    }
                    Some(_) => {}
                    None => notes.push(format!(
                        "{source}: guest {item} is not running as of {}, but its last start is not in the task history, so no stop can be tied to this outage",
                        when(bundle.detected_at)
                    )),
                }
            }
            Fact::Guest {
                scope,
                running: true,
                ..
            } => {
                let (source, item) = split_key(scope);
                seen.push(format!(
                    "{source}: guest {item} is running as of {}, so no stop or crash of the guest explains it",
                    when(bundle.detected_at)
                ));
            }
        }
    }

    // Rule 3. The request that explains a clean stop is the latest one.
    let explaining = qualifying
        .iter()
        .copied()
        .max_by_key(|e| (e.event.at, e.id));
    let request_lines: Vec<String> = qualifying.iter().map(|e| request_line(e)).collect();
    let mut evidence = Vec::new();
    let mut explained_by = None;
    let mut planned_until = None;
    let cause = if !oom.is_empty() {
        evidence.extend(oom);
        evidence.extend(crash);
        evidence.extend(request_lines);
        Cause::Crash
    } else if !crash.is_empty() && !request_lines.is_empty() {
        evidence.extend(request_lines);
        evidence.extend(crash);
        Cause::Unknown
    } else if !crash.is_empty() {
        evidence.extend(crash);
        Cause::Crash
    } else if let Some(stop) = explaining {
        evidence.extend(request_lines);
        explained_by = Some(stop.id);
        // Rule 4: only a silence on this target, already holding when the
        // stop happened, declares a plan.
        let at = stop.event.at;
        let plan = bundle
            .target_silences
            .iter()
            .filter(|s| s.target.is_some() && s.starts_at <= at && at < s.ends_at)
            .max_by_key(|s| s.ends_at);
        match plan {
            Some(silence) => {
                evidence.push(format!(
                    "silence: the target was silenced from {} until {} when it was stopped",
                    when(silence.starts_at),
                    when(silence.ends_at)
                ));
                planned_until = Some(silence.ends_at);
                Cause::Planned
            }
            None => Cause::CleanStop,
        }
    } else {
        Cause::Unknown
    };
    // An unknown with nothing else to say names what it saw.
    if cause == Cause::Unknown
        && evidence.is_empty()
        && notes.is_empty()
        && bundle.missing.is_empty()
    {
        evidence.extend(seen);
    }
    evidence.extend(notes);
    // Rule 6.
    evidence.extend(bundle.missing.iter().cloned());

    Verdict {
        cause,
        evidence,
        explained_by,
        shared_with: shared_with(bundle, rules),
        planned_until,
    }
}

/// Rule 1: whether one in-scope change event is a stop request about this
/// outage.
fn qualifies(
    event: &StoredChangeEvent,
    events: &[&StoredChangeEvent],
    facts: &[&Fact],
    bundle: &EvidenceBundle,
    window: Duration,
) -> bool {
    let ev = &event.event;
    // (a) After the most recent start. With no start known it cannot be
    // shown, and stale evidence is no evidence.
    let Some(start) = most_recent_start(&ev.scope, events, facts) else {
        return false;
    };
    if ev.at <= start {
        return false;
    }
    // (b) Close to the incident, and never after the Down was confirmed.
    if ev.at > bundle.detected_at {
        return false;
    }
    let close = ev.at >= before(bundle.incident.started_at, window);
    let near = close || bundle.opened_from_unknown;
    // (c) It stopped the thing.
    let fact = facts.iter().copied().find(|f| fact_scope(f) == ev.scope);
    let container_exited_after = || {
        matches!(
            fact,
            Some(Fact::Container {
                running: false,
                finished_at: Some(end),
                ..
            }) if *end >= ev.at
        )
    };
    match &ev.action {
        ChangeAction::Start => false,
        ChangeAction::Stop | ChangeAction::Shutdown => {
            near && (matches!(fact, Some(Fact::Guest { running: false, .. }))
                || container_exited_after())
        }
        // The guest is running again afterwards, so only a reboot or
        // migrate close to the incident can explain it: no waiver.
        ChangeAction::Reboot | ChangeAction::Migrate => close,
        ChangeAction::Kill { signal } => {
            near && stops_a_container(signal) && container_exited_after()
        }
    }
}

/// For a crash line: why the latest stop request in `scope`, if there is
/// one, does not explain this outage. `None` when nothing in `scope` asked
/// for a stop, so the line can say plainly that no stop was requested.
fn unexplained(
    scope: &str,
    events: &[&StoredChangeEvent],
    facts: &[&Fact],
    bundle: &EvidenceBundle,
    window: Duration,
) -> Option<String> {
    let latest = events
        .iter()
        .copied()
        .filter(|e| e.event.scope == scope && is_stop_request(&e.event.action))
        .max_by_key(|e| (e.event.at, e.id))?;
    let ev = &latest.event;
    let request = format!(
        "the {} requested at {}{}",
        action_name(&ev.action),
        when(ev.at),
        by_actor(ev)
    );
    let started = bundle.incident.started_at;
    let exited_before = facts.iter().find_map(|f| match f {
        Fact::Container {
            scope: s,
            finished_at: Some(end),
            ..
        } if s == scope && *end < ev.at => Some(*end),
        _ => None,
    });
    let clause = match most_recent_start(scope, events, facts) {
        None => format!(
            "no stop request that can be shown to follow its last start, which is not known ({request})"
        ),
        Some(start) if ev.at <= start => format!(
            "no stop requested since it last started at {} ({request} came before that start)",
            when(start)
        ),
        Some(_) if ev.at > bundle.detected_at => format!(
            "no stop requested before the Down was confirmed at {} ({request} came after)",
            when(bundle.detected_at)
        ),
        Some(_) if ev.at < before(started, window) => format!(
            "no stop requested close to the incident ({request} was more than {} before it began at {})",
            span(window),
            when(started)
        ),
        Some(_) => match exited_before {
            Some(end) => format!(
                "no stop requested before it exited ({request} came after the exit at {})",
                when(end)
            ),
            None => format!("no stop request that explains it ({request} did not stop it)"),
        },
    };
    Some(clause)
}

/// Whether a change event asks for the thing to stop, whether or not it
/// qualifies as this outage's.
fn is_stop_request(action: &ChangeAction) -> bool {
    match action {
        ChangeAction::Start => false,
        ChangeAction::Stop
        | ChangeAction::Shutdown
        | ChangeAction::Reboot
        | ChangeAction::Migrate => true,
        ChangeAction::Kill { signal } => stops_a_container(signal),
    }
}

/// The latest start known for `scope`: a guest's current boot, a
/// container's `StartedAt`, or a `Start` change event.
fn most_recent_start(
    scope: &str,
    events: &[&StoredChangeEvent],
    facts: &[&Fact],
) -> Option<DateTime<Utc>> {
    let from_facts = facts.iter().filter_map(|f| match f {
        Fact::Guest {
            scope: s,
            last_start,
            ..
        } if s == scope => *last_start,
        Fact::Container {
            scope: s,
            started_at,
            ..
        } if s == scope => *started_at,
        _ => None,
    });
    let from_events = events
        .iter()
        .filter(|e| e.event.scope == scope && e.event.action == ChangeAction::Start)
        .map(|e| e.event.at);
    from_facts.chain(from_events).max()
}

/// A kill signal that stops a container: KILL, TERM, INT or QUIT, by name
/// with or without "SIG", or by number as `docker events` reports it.
fn stops_a_container(signal: &str) -> bool {
    let upper = signal.trim().to_ascii_uppercase();
    let name = upper.strip_prefix("SIG").unwrap_or(&upper);
    matches!(
        name,
        "KILL" | "TERM" | "INT" | "QUIT" | "9" | "15" | "2" | "3"
    )
}

/// Rule 5: other targets whose incidents opened within the co-failure
/// window, each listed once, in the bundle's order.
fn shared_with(bundle: &EvidenceBundle, rules: &CauseRules) -> Vec<CoFailure> {
    let window = chrono_window(rules.co_failure_window);
    let started = bundle.incident.started_at;
    let mut shared: Vec<CoFailure> = Vec::new();
    for co in &bundle.co_failures {
        let apart = (co.started_at - started).abs();
        if co.target != bundle.incident.key.target
            && apart <= window
            && !shared.iter().any(|s| s.target == co.target)
        {
            shared.push(co.clone());
        }
    }
    shared
}

/// One line for a qualifying stop request.
fn request_line(event: &StoredChangeEvent) -> String {
    let ev = &event.event;
    let (_, item) = split_key(&ev.scope);
    format!(
        "{}: {} of {item} requested at {}{}",
        ev.source,
        action_name(&ev.action),
        when(ev.at),
        by_actor(ev)
    )
}

fn action_name(action: &ChangeAction) -> String {
    match action {
        ChangeAction::Kill { signal } => format!("kill (signal {signal})"),
        other => other.tag(),
    }
}

/// " by root@pam", or nothing when the source records no actor.
fn by_actor(ev: &ChangeEvent) -> String {
    ev.actor
        .as_ref()
        .map(|actor| format!(" by {actor}"))
        .unwrap_or_default()
}

/// A window as a reader would say it: "10 min", or "45 s".
fn span(window: Duration) -> String {
    let secs = window.as_secs();
    if secs.is_multiple_of(60) {
        format!("{} min", secs / 60)
    } else {
        format!("{secs} s")
    }
}

fn fact_scope(fact: &Fact) -> &str {
    match fact {
        Fact::Guest { scope, .. } | Fact::Unit { scope, .. } | Fact::Container { scope, .. } => {
            scope
        }
    }
}

/// A scope key's source and item: "proxmox:pve1/ct/101" is ("proxmox",
/// "pve1/ct/101").
fn split_key(key: &str) -> (&str, &str) {
    key.split_once(':').unwrap_or(("scope", key))
}

fn when(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M:%S UTC").to_string()
}

fn chrono_window(window: Duration) -> chrono::Duration {
    chrono::Duration::from_std(window).unwrap_or(chrono::Duration::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use chrono::{DateTime, Duration as Chrono, Utc};

    use super::*;
    use crate::diagnosis::{
        Cause, ChangeAction, ChangeEvent, CoFailure, Fact, IncidentRef, StoredChangeEvent,
    };
    use crate::domain::{TargetId, TargetKey};
    use crate::store::Silence;

    const GUEST: &str = "proxmox:pve1/ct/101";
    const CTR: &str = "docker:app01/media";
    const UNIT: &str = "systemd:app01/media.service";

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    /// A bundle for target `app02` whose incident began at `started` and was
    /// confirmed a minute later, with nothing in it but its scope.
    fn bundle(scope: &[&str], started: &str) -> EvidenceBundle {
        EvidenceBundle {
            incident: IncidentRef {
                key: TargetKey::new(TargetId("app02".into()), "web-vitals", "uptime"),
                started_at: t(started),
            },
            target_name: "App02".into(),
            reason: None,
            opened_from_unknown: false,
            detected_at: t(started) + Chrono::seconds(60),
            scope: scope.iter().map(|s| s.to_string()).collect(),
            changes: Vec::new(),
            facts: Vec::new(),
            co_failures: Vec::new(),
            target_silences: Vec::new(),
            missing: Vec::new(),
            verdicts: Vec::new(),
        }
    }

    fn event(id: i64, at: &str, action: ChangeAction, scope: &str) -> StoredChangeEvent {
        let source = scope.split(':').next().unwrap().to_string();
        let actor = (source == "proxmox").then(|| "root@pam".to_string());
        StoredChangeEvent {
            id,
            event: ChangeEvent {
                at: t(at),
                source,
                action,
                actor,
                summary: format!("event {id}"),
                link: format!("link-{id}"),
                scope: scope.into(),
            },
        }
    }

    fn kill(signal: &str) -> ChangeAction {
        ChangeAction::Kill {
            signal: signal.into(),
        }
    }

    fn guest(running: bool, last_start: Option<&str>) -> Fact {
        Fact::Guest {
            scope: GUEST.into(),
            running,
            last_start: last_start.map(t),
        }
    }

    fn unit(state: &str) -> Fact {
        Fact::Unit {
            scope: UNIT.into(),
            state: state.into(),
        }
    }

    /// Seen in the proof (S6, `systemctl stop`, 2026-11-10): an inactive
    /// unit and a running guest say nothing about who stopped it, and the
    /// verdict then said nothing at all. An `unknown` names what it saw,
    /// so the GUI's "Cause unknown" has a reason under it.
    #[test]
    fn an_unknown_says_what_it_saw() {
        let mut b = bundle(&[GUEST, UNIT], "2026-11-03T09:00:00Z");
        b.facts = vec![guest(true, Some("2026-11-01T21:40:00Z")), unit("inactive")];
        let v = classify(&b, &CauseRules::default());
        assert_eq!(v.cause, Cause::Unknown);
        assert!(
            v.evidence.iter().any(|l| l
                == "systemd: unit app01/media.service is inactive as of 2026-11-03 09:01:00 UTC, which does not say who stopped it"),
            "{:?}",
            v.evidence
        );
        assert!(
            v.evidence.iter().any(|l| l
                == "proxmox: guest pve1/ct/101 is running as of 2026-11-03 09:01:00 UTC, so no stop or crash of the guest explains it"),
            "{:?}",
            v.evidence
        );
    }

    /// The container `media`, not running, started at 06:00 and exited
    /// `exit` at `finished`, as the script wrote it at `written`.
    fn exited(finished: &str, exit: i64, oom: bool, written: &str) -> Fact {
        Fact::Container {
            scope: CTR.into(),
            running: false,
            started_at: Some(t("2026-11-03T06:00:00Z")),
            finished_at: Some(t(finished)),
            exit_code: Some(exit),
            oom_killed: oom,
            written_at: t(written),
        }
    }

    fn silence(target: &str, starts: &str, ends: &str) -> Silence {
        Silence {
            id: 1,
            target: Some(TargetId(target.into())),
            starts_at: t(starts),
            ends_at: t(ends),
            reason: Some("maintenance".into()),
            created_at: t(starts),
        }
    }

    fn rules() -> CauseRules {
        CauseRules::default()
    }

    fn has_line(verdict: &Verdict, parts: &[&str]) -> bool {
        verdict
            .evidence
            .iter()
            .any(|line| parts.iter().all(|part| line.contains(part)))
    }

    /// The App02 bundle: CT 105 shut down by root@pam on 1 November, found
    /// still off when BEACON first saw it on 3 November.
    fn app02_shutdown() -> EvidenceBundle {
        let mut b = bundle(&[GUEST], "2026-11-03T09:00:00Z");
        b.opened_from_unknown = true;
        b.facts = vec![guest(false, Some("2026-11-01T21:40:00Z"))];
        b.changes = vec![
            event(1, "2026-11-01T21:40:00Z", ChangeAction::Start, GUEST),
            event(2, "2026-11-01T23:16:25Z", ChangeAction::Shutdown, GUEST),
        ];
        b
    }

    #[test]
    fn the_app02_shutdown_is_a_clean_stop_naming_root_and_the_time() {
        let verdict = classify(&app02_shutdown(), &rules());
        assert_eq!(verdict.cause, Cause::CleanStop, "{:?}", verdict.evidence);
        assert_eq!(verdict.explained_by, Some(2));
        assert!(
            has_line(&verdict, &["root@pam", "23:16"]),
            "{:?}",
            verdict.evidence
        );
    }

    #[test]
    fn a_segfault_with_no_stop_request_is_a_crash() {
        let mut b = bundle(&[CTR], "2026-11-03T07:13:00Z");
        b.facts = vec![exited(
            "2026-11-03T07:12:51Z",
            139,
            false,
            "2026-11-03T07:13:10Z",
        )];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Crash, "{:?}", verdict.evidence);
        assert!(
            has_line(&verdict, &["exited 139", "07:12:51", "no stop requested"]),
            "{:?}",
            verdict.evidence
        );
    }

    #[test]
    fn oom_wins_over_a_stop_request() {
        let mut b = bundle(&[CTR], "2026-11-03T07:13:00Z");
        b.facts = vec![exited(
            "2026-11-03T07:12:51Z",
            137,
            true,
            "2026-11-03T07:13:10Z",
        )];
        b.changes = vec![event(1, "2026-11-03T07:12:40Z", ChangeAction::Stop, CTR)];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Crash, "{:?}", verdict.evidence);
    }

    #[test]
    fn kill_minus_nine_from_the_host_is_a_crash() {
        // `kill -9 <pid>` on the host: Docker records a die with no kill
        // request.
        let mut b = bundle(&[CTR], "2026-11-03T07:13:00Z");
        b.facts = vec![exited(
            "2026-11-03T07:12:51Z",
            137,
            false,
            "2026-11-03T07:13:10Z",
        )];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Crash, "{:?}", verdict.evidence);
    }

    #[test]
    fn docker_stop_compose_down_and_docker_kill_are_clean_stops() {
        let at = "2026-11-03T07:12:40Z";
        let cases = [
            // `docker stop`: a stop request and its SIGTERM kill event.
            (
                vec![
                    event(1, at, ChangeAction::Stop, CTR),
                    event(2, at, kill("15"), CTR),
                ],
                0,
            ),
            // `docker compose down`: a stop request.
            (vec![event(3, at, ChangeAction::Stop, CTR)], 0),
            // `docker kill`: SIGKILL.
            (vec![event(4, at, kill("KILL"), CTR)], 137),
        ];
        for (changes, exit) in cases {
            let mut b = bundle(&[CTR], "2026-11-03T07:13:00Z");
            b.facts = vec![exited(
                "2026-11-03T07:12:41Z",
                exit,
                false,
                "2026-11-03T07:13:10Z",
            )];
            b.changes = changes;
            let verdict = classify(&b, &rules());
            assert_eq!(verdict.cause, Cause::CleanStop, "{:?}", verdict.evidence);
            assert!(verdict.explained_by.is_some());
        }
    }

    #[test]
    fn a_hup_then_a_crash_is_not_a_clean_stop() {
        let mut b = bundle(&[CTR], "2026-11-03T07:13:00Z");
        b.facts = vec![exited(
            "2026-11-03T07:12:51Z",
            1,
            false,
            "2026-11-03T07:13:10Z",
        )];
        b.changes = vec![event(1, "2026-11-03T07:10:00Z", kill("HUP"), CTR)];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Crash, "{:?}", verdict.evidence);
    }

    #[test]
    fn a_stale_stop_then_start_then_crash_is_a_crash() {
        // The stop is inside the evidence window and before the exit, so
        // only rule (a), "after the most recent start", rejects it.
        let mut b = bundle(&[CTR], "2026-11-03T07:13:00Z");
        b.facts = vec![Fact::Container {
            scope: CTR.into(),
            running: false,
            started_at: Some(t("2026-11-03T07:06:00Z")),
            finished_at: Some(t("2026-11-03T07:12:51Z")),
            exit_code: Some(1),
            oom_killed: false,
            written_at: t("2026-11-03T07:13:10Z"),
        }];
        b.changes = vec![event(1, "2026-11-03T07:05:00Z", ChangeAction::Stop, CTR)];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Crash, "{:?}", verdict.evidence);
    }

    #[test]
    fn a_reboot_long_before_a_service_crash_is_not_a_clean_stop() {
        // The reboot is after the most recent start the bundle knows, so
        // only rule (b), "close to the incident", rejects it. It is never
        // waived for a reboot, so a Down BEACON never saw begin changes
        // nothing.
        for opened_from_unknown in [false, true] {
            let mut b = bundle(&[GUEST, UNIT], "2026-11-03T07:13:00Z");
            b.opened_from_unknown = opened_from_unknown;
            b.facts = vec![guest(true, Some("2026-10-30T07:00:00Z")), unit("failed")];
            b.changes = vec![event(
                1,
                "2026-10-31T07:00:00Z",
                ChangeAction::Reboot,
                GUEST,
            )];
            let verdict = classify(&b, &rules());
            assert_eq!(
                verdict.cause,
                Cause::Crash,
                "opened_from_unknown {opened_from_unknown}: {:?}",
                verdict.evidence
            );
        }
    }

    #[test]
    fn a_failed_unit_is_a_crash_and_an_inactive_one_is_no_evidence() {
        let mut b = bundle(&[UNIT], "2026-11-03T07:13:00Z");
        b.facts = vec![unit("failed")];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Crash, "{:?}", verdict.evidence);
        assert!(
            has_line(&verdict, &["media.service", "failed"]),
            "{:?}",
            verdict.evidence
        );

        // Positive controls: inactive and active say nothing either way.
        for state in ["inactive", "active"] {
            b.facts = vec![unit(state)];
            let verdict = classify(&b, &rules());
            assert_eq!(verdict.cause, Cause::Unknown, "{state}");
        }
    }

    #[test]
    fn a_guest_stopped_with_no_task_is_a_crash() {
        let mut b = bundle(&[GUEST], "2026-11-03T07:13:00Z");
        b.facts = vec![guest(false, Some("2026-11-02T21:40:00Z"))];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Crash, "{:?}", verdict.evidence);
        assert!(
            has_line(&verdict, &["pve1/ct/101", "no stop requested"]),
            "{:?}",
            verdict.evidence
        );
    }

    #[test]
    fn a_guest_whose_last_start_is_not_in_history_is_unknown() {
        // A shutdown close to the incident cannot be shown to come after
        // the guest's most recent start, so it is not counted either.
        let mut b = bundle(&[GUEST], "2026-11-03T07:13:00Z");
        b.facts = vec![guest(false, None)];
        b.changes = vec![event(
            1,
            "2026-11-03T07:12:00Z",
            ChangeAction::Shutdown,
            GUEST,
        )];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Unknown, "{:?}", verdict.evidence);
        assert!(
            has_line(&verdict, &["pve1/ct/101", "last start"]),
            "{:?}",
            verdict.evidence
        );
    }

    #[test]
    fn a_clean_stop_under_a_target_silence_is_planned_until_it_ends() {
        let mut b = bundle(&[GUEST], "2026-11-03T09:00:00Z");
        b.facts = vec![guest(false, Some("2026-11-01T21:40:00Z"))];
        b.changes = vec![event(
            7,
            "2026-11-03T08:55:00Z",
            ChangeAction::Shutdown,
            GUEST,
        )];
        b.target_silences = vec![silence(
            "app02",
            "2026-11-03T08:50:00Z",
            "2026-11-03T10:00:00Z",
        )];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Planned, "{:?}", verdict.evidence);
        assert_eq!(verdict.planned_until, Some(t("2026-11-03T10:00:00Z")));
        assert_eq!(verdict.explained_by, Some(7));

        // A silence set after the stop declares no plan for it.
        b.target_silences = vec![silence(
            "app02",
            "2026-11-03T08:56:00Z",
            "2026-11-03T10:00:00Z",
        )];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::CleanStop, "{:?}", verdict.evidence);
        assert_eq!(verdict.planned_until, None);
    }

    #[test]
    fn a_global_silence_declares_no_plan() {
        // The host never puts a global silence in `target_silences`
        // (`Store::target_silences` excludes them), so this bundle is what a
        // stop under a global silence looks like.
        let mut b = bundle(&[GUEST], "2026-11-03T09:00:00Z");
        b.facts = vec![guest(false, Some("2026-11-01T21:40:00Z"))];
        b.changes = vec![event(
            7,
            "2026-11-03T08:55:00Z",
            ChangeAction::Shutdown,
            GUEST,
        )];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::CleanStop, "{:?}", verdict.evidence);
    }

    #[test]
    fn conflicting_evidence_is_unknown() {
        let mut b = bundle(&[GUEST, UNIT], "2026-11-03T09:00:00Z");
        b.facts = vec![guest(false, Some("2026-11-01T21:40:00Z")), unit("failed")];
        b.changes = vec![event(
            7,
            "2026-11-03T08:55:00Z",
            ChangeAction::Shutdown,
            GUEST,
        )];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Unknown, "{:?}", verdict.evidence);
        assert!(has_line(&verdict, &["root@pam"]), "{:?}", verdict.evidence);
        assert!(
            has_line(&verdict, &["media.service", "failed"]),
            "{:?}",
            verdict.evidence
        );
    }

    #[test]
    fn missing_evidence_is_unknown_and_says_what_was_missing() {
        let mut b = bundle(&[GUEST], "2026-11-03T09:00:00Z");
        b.missing = vec!["proxmox: no answer within 5 s".into()];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Unknown, "{:?}", verdict.evidence);
        assert!(
            has_line(&verdict, &["proxmox: no answer within 5 s"]),
            "{:?}",
            verdict.evidence
        );
    }

    #[test]
    fn docker_facts_written_before_the_incident_are_not_evidence_of_it() {
        // Fresh, these facts would be a crash (an exit 9 s before the
        // incident with no stop requested). Written 5 s before it began,
        // they say nothing about it.
        let mut b = bundle(&[CTR], "2026-11-03T07:13:00Z");
        b.facts = vec![exited(
            "2026-11-03T07:12:51Z",
            1,
            false,
            "2026-11-03T07:12:55Z",
        )];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Unknown, "{:?}", verdict.evidence);
        assert!(
            has_line(&verdict, &["app01/media", "written", "07:12:55"]),
            "{:?}",
            verdict.evidence
        );
    }

    #[test]
    fn shared_lists_other_targets_only_within_the_window() {
        let started = t("2026-11-03T09:00:00Z");
        let co = |target: &str, offset: i64| CoFailure {
            target: TargetId(target.into()),
            target_name: target.to_uppercase(),
            started_at: started + Chrono::seconds(offset),
        };
        let mut b = bundle(&[GUEST], "2026-11-03T09:00:00Z");
        b.co_failures = vec![
            co("ha", 60),
            co("app02", 10), // the target's own other check
            co("far", 120),
            co("agent", -89),
        ];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.shared_with, vec![co("ha", 60), co("agent", -89)]);
    }

    #[test]
    fn with_no_scope_everything_is_unknown() {
        // Facts and changes about something the target does not name are
        // not its evidence: crash-shaped facts and a stop request alike.
        // Each case alone would give another cause if it were counted, so
        // each one guards the scope filter by itself.

        // The App02 shutdown, which in scope is a clean stop.
        let mut no_scope_stop = app02_shutdown();
        no_scope_stop.scope = Vec::new();
        // A failed unit, which in scope is a crash.
        let mut no_scope_failed = bundle(&[], "2026-11-03T09:00:00Z");
        no_scope_failed.facts = vec![unit("failed")];
        // A scope that names only the container: the guest's shutdown is
        // someone else's.
        let mut other_scope_stop = app02_shutdown();
        other_scope_stop.scope = vec![CTR.to_string()];

        let cases = [
            ("a stop request with no scope", &no_scope_stop),
            ("a failed unit with no scope", &no_scope_failed),
            (
                "a guest shutdown outside a container's scope",
                &other_scope_stop,
            ),
        ];
        let counted: Vec<String> = cases
            .iter()
            .map(|(case, b)| (case, classify(b, &rules())))
            .filter(|(_, verdict)| verdict.cause != Cause::Unknown)
            .map(|(case, verdict)| format!("{case}: {:?} {:?}", verdict.cause, verdict.evidence))
            .collect();
        assert!(
            counted.is_empty(),
            "out-of-scope evidence counted: {counted:#?}"
        );

        let verdict = classify(&no_scope_stop, &rules());
        assert!(has_line(&verdict, &["scope"]), "{:?}", verdict.evidence);
    }

    #[test]
    fn an_unscoped_targets_evidence_opens_with_the_words_the_gui_matches() {
        // ui/src/lib/cause.ts (`NO_SCOPE_EVIDENCE`) matches these opening
        // words to tell "the target declared nothing" from every other
        // unknown, and then points the operator at the target's form.
        // Change them here and there together.
        let verdict = classify(&bundle(&[], "2026-11-03T07:13:00Z"), &rules());
        assert_eq!(verdict.cause, Cause::Unknown);
        assert_eq!(
            verdict.evidence,
            [
                "scope: the target names nothing behind it, so nothing could be checked \
              for the incident that began at 2026-11-03 07:13:00 UTC"
            ]
        );
        assert!(verdict.evidence[0].starts_with("scope: the target names nothing behind it"));
    }

    #[test]
    fn a_stop_too_long_before_the_incident_is_named_not_denied() {
        // A stop request after the last start but outside the evidence
        // window does not explain the outage (rule 1 (b)), so the crash
        // evidence stands. The line must not say no stop was requested:
        // one was, too long before the incident to be this outage's.
        let mut b = bundle(&[GUEST], "2026-11-03T09:00:00Z");
        b.facts = vec![guest(false, Some("2026-11-01T21:40:00Z"))];
        b.changes = vec![event(
            7,
            "2026-11-03T08:48:00Z",
            ChangeAction::Shutdown,
            GUEST,
        )];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Crash, "{:?}", verdict.evidence);
        assert!(
            has_line(
                &verdict,
                &[
                    "pve1/ct/101",
                    "no stop requested close to the incident",
                    "08:48:00"
                ]
            ),
            "{:?}",
            verdict.evidence
        );

        let mut b = bundle(&[CTR], "2026-11-03T07:13:00Z");
        b.facts = vec![exited(
            "2026-11-03T07:12:51Z",
            1,
            false,
            "2026-11-03T07:13:10Z",
        )];
        b.changes = vec![event(1, "2026-11-03T07:01:00Z", ChangeAction::Stop, CTR)];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Crash, "{:?}", verdict.evidence);
        assert!(
            has_line(
                &verdict,
                &[
                    "exited 1",
                    "no stop requested close to the incident",
                    "07:01:00"
                ]
            ),
            "{:?}",
            verdict.evidence
        );
    }

    #[test]
    fn a_window_longer_than_the_calendar_reaches_back_to_its_start() {
        // A window chrono cannot hold, and one it can hold that reaches
        // past the earliest date it can represent: either one, configured
        // by mistake, must not panic. It reaches back to the earliest time
        // there is, so every earlier request is close to the incident.
        for evidence_window in [
            std::time::Duration::MAX,
            std::time::Duration::from_millis(i64::MAX as u64),
        ] {
            let rules = CauseRules {
                evidence_window,
                ..CauseRules::default()
            };
            let mut b = app02_shutdown();
            b.opened_from_unknown = false;
            let verdict = std::panic::catch_unwind(|| classify(&b, &rules));
            let verdict = verdict.unwrap_or_else(|_| {
                panic!("classify panicked with an evidence window of {evidence_window:?}")
            });
            assert_eq!(verdict.cause, Cause::CleanStop, "{:?}", verdict.evidence);

            let mut b = bundle(&[CTR], "2026-11-03T07:13:00Z");
            b.facts = vec![exited(
                "2026-11-03T07:12:51Z",
                139,
                false,
                "2026-11-03T07:13:10Z",
            )];
            let verdict = std::panic::catch_unwind(|| classify(&b, &rules));
            let verdict = verdict.unwrap_or_else(|_| {
                panic!("classify panicked with an evidence window of {evidence_window:?}")
            });
            assert_eq!(verdict.cause, Cause::Crash, "{:?}", verdict.evidence);
        }
    }

    #[test]
    fn a_container_found_long_exited_is_not_this_outages_crash() {
        // The spec's Docker "unknown" case: a container already exited when
        // BEACON first sees it, whose exit has no event history. An exit a
        // day before the incident cannot be tied to it.
        let mut b = bundle(&[CTR], "2026-11-03T07:13:00Z");
        b.opened_from_unknown = true;
        b.facts = vec![exited(
            "2026-11-02T07:12:51Z",
            1,
            false,
            "2026-11-03T07:13:10Z",
        )];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.cause, Cause::Unknown, "{:?}", verdict.evidence);
        assert!(
            has_line(&verdict, &["app01/media", "2026-11-02 07:12:51"]),
            "{:?}",
            verdict.evidence
        );
    }

    #[test]
    fn shared_counts_each_other_target_once() {
        // `shared` counts targets, not incidents: a target whose ping and
        // port both went down is one other target.
        let started = t("2026-11-03T09:00:00Z");
        let co = |offset: i64| CoFailure {
            target: TargetId("ha".into()),
            target_name: "home-automation".into(),
            started_at: started + Chrono::seconds(offset),
        };
        let mut b = bundle(&[GUEST], "2026-11-03T09:00:00Z");
        b.co_failures = vec![co(20), co(25)];
        let verdict = classify(&b, &rules());
        assert_eq!(verdict.shared_with, vec![co(20)]);
    }
}
