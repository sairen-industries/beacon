//! Alerts rendered as plain text: a one-line subject and a `Label: value` body.
//!
//! Rationale: email (and any later text channel) needs the same words the
//! webhook sends, laid out for a person. Rendering is pure, so every line is
//! unit-tested without a network, and every value is stripped of control
//! characters here, once, so no target name or headline can break a subject
//! onto a second header line or forge a body line.

use std::fmt::Write as _;

use serde::Serialize;

use crate::diagnosis::IncidentRef;
use crate::notify::{headline, AlertChange, AlertEvent, AlertKind, FollowUp, ANSWER_PATH};
use crate::state::FaultChange;

/// The one-line subject for `event`.
///
/// `[BEACON] {LABEL} {target}: {headline}` for a state change,
/// `[BEACON problem] {target}: {headline}` for a BEACON fault,
/// `[BEACON] Follow-up {target}: {headline}` for a follow-up,
/// `[BEACON] STILL DOWN {target}: {headline}` for a reminder and
/// `[BEACON] Test alert` for a test. Control characters become spaces and
/// runs of spaces collapse to one, so the subject is always one line.
pub fn subject(event: &AlertEvent) -> String {
    let raw = match &event.kind {
        AlertKind::StateChange(change) => format!(
            "[BEACON] {} {}: {}",
            AlertChange::of(change).label(),
            event.target_name,
            event.headline
        ),
        AlertKind::BeaconFault(_) => {
            format!("[BEACON problem] {}: {}", event.target_name, event.headline)
        }
        AlertKind::Test { .. } => "[BEACON] Test alert".to_string(),
        AlertKind::FollowUp(_) => format!(
            "[BEACON] Follow-up {}: {}",
            event.target_name, event.headline
        ),
        AlertKind::Reminder(_) => format!(
            "[BEACON] STILL DOWN {}: {}",
            event.target_name, event.headline
        ),
    };
    let mut subject = String::with_capacity(raw.len());
    for c in one_line(&raw).chars() {
        if !(c == ' ' && subject.ends_with(' ')) {
            subject.push(c);
        }
    }
    subject
}

/// The plain-text body for `event`.
///
/// The headline, a blank line, then one `Label: value` line each for the
/// target, address, metric, state, reason, every sample, the outage's start and
/// length, the incident a Down alert opened, and the time (UTC); a fault adds
/// its summary. Absent values are
/// skipped. A test alert carries its headline and time only; a follow-up
/// has its own lines (see `follow_up_body`). A reminder has no state line:
/// it is not a change, and its outage's start and length so far come from
/// the reminder itself. Every value has
/// its control characters replaced by spaces, so none can start a line.
pub fn body(event: &AlertEvent) -> String {
    let mut out = format!("{}\n\n", one_line(&event.headline));
    let mut line = |label: &str, value: &str| {
        let _ = writeln!(out, "{}: {}", one_line(label), one_line(value));
    };
    let at = match &event.kind {
        AlertKind::Test { at } => {
            line("Time", &at.to_rfc3339());
            return out;
        }
        AlertKind::FollowUp(f) => return follow_up_body(event, f),
        AlertKind::StateChange(change) => change.at,
        AlertKind::BeaconFault(fault) => match fault {
            FaultChange::Opened { at, .. } | FaultChange::Resolved { at, .. } => *at,
        },
        AlertKind::Reminder(reminder) => reminder.at,
    };
    line("Target", &event.target_name);
    if !event.target_address.is_empty() {
        line("Address", &event.target_address);
    }
    if !event.plugin.is_empty() && !event.metric.is_empty() {
        line("Metric", &format!("{}/{}", event.plugin, event.metric));
    }
    match &event.kind {
        AlertKind::StateChange(change) => {
            line(
                "State",
                &format!("{} -> {}", change.from.tag(), change.to.tag()),
            );
            if let Some(reason) = &change.reason {
                line("Reason", &reason.to_string());
            }
        }
        AlertKind::BeaconFault(FaultChange::Opened { reason, .. }) => {
            line("Reason", reason);
        }
        AlertKind::Reminder(reminder) => {
            if let Some(reason) = &reminder.reason {
                line("Reason", &reason.to_string());
            }
        }
        AlertKind::BeaconFault(FaultChange::Resolved { .. })
        | AlertKind::Test { .. }
        | AlertKind::FollowUp(_) => {}
    }
    for (name, value) in &event.samples {
        line(name, &sample_value(*value));
    }
    if let Some(outage) = event.outage {
        line("Down since", &outage.started_at.to_rfc3339());
        line("Down for", &headline::format_duration(outage.duration));
    }
    if let AlertKind::Reminder(reminder) = &event.kind {
        line("Down since", &reminder.down_since.to_rfc3339());
        line("Down for", &headline::format_duration(reminder.down_for));
    }
    // A Down alert names its incident as its follow-up's `Incident:` lines
    // do, so the two emails can be matched. A reminder names the same one.
    if let Some(incident) = &event.incident {
        line("Incident", &incident_line(incident));
    }
    line("Time", &at.to_rfc3339());
    if let Some(summary) = headline::fault_summary(event) {
        line("Summary", &summary);
    }
    out
}

/// A follow-up's body: the headline, a blank line, then the target,
/// address and metric, the cause, one `Evidence:` line per evidence line,
/// the others also down, and one `Incident:` line per incident. A clean
/// stop that asks adds a paragraph saying how to answer: the endpoint's
/// path and the JSON body to POST, with the first incident filled in.
fn follow_up_body(event: &AlertEvent, f: &FollowUp) -> String {
    let mut out = format!("{}\n\n", one_line(&event.headline));
    let mut line = |label: &str, value: &str| {
        let _ = writeln!(out, "{}: {}", one_line(label), one_line(value));
    };
    line("Target", &event.target_name);
    if !event.target_address.is_empty() {
        line("Address", &event.target_address);
    }
    if !event.plugin.is_empty() && !event.metric.is_empty() {
        line("Metric", &format!("{}/{}", event.plugin, event.metric));
    }
    line("Cause", f.cause.tag());
    for evidence in &f.evidence {
        line("Evidence", evidence);
    }
    if !f.also_down.is_empty() {
        line("Also down", &f.also_down.join(", "));
    }
    for incident in &f.incidents {
        line("Incident", &incident_line(incident));
    }
    if let Some(first) = f.incidents.first().filter(|_| f.ask) {
        let started_at = first.started_at.to_rfc3339();
        let answer = AnswerBody {
            target_id: &first.key.target.0,
            plugin: &first.key.plugin,
            metric: &first.key.metric,
            started_at: &started_at,
            answer: "planned",
            answered_by: "your name",
        };
        // serde_json escapes every control character, so the JSON stays on
        // its one line.
        let json = serde_json::to_string(&answer).unwrap_or_default();
        let _ = write!(
            out,
            "\nWas it planned? To answer, POST this JSON to {ANSWER_PATH} on BEACON, with \
             BEACON's API token as a bearer token, setting \"answer\" to \"planned\" or \
             \"not_planned\" and \"answered_by\" to your name:\n{json}\n"
        );
    }
    out
}

/// One incident as an `Incident:` line names it: "shop web-vitals/uptime,
/// started 2026-11-03T09:00:00+00:00".
fn incident_line(incident: &IncidentRef) -> String {
    format!(
        "{} {}/{}, started {}",
        incident.key.target,
        incident.key.plugin,
        incident.key.metric,
        incident.started_at.to_rfc3339()
    )
}

/// The JSON body the answer endpoint takes, in the order a person reads it.
#[derive(Serialize)]
struct AnswerBody<'a> {
    target_id: &'a str,
    plugin: &'a str,
    metric: &'a str,
    started_at: &'a str,
    answer: &'a str,
    answered_by: &'a str,
}

/// `text` with every control character, and the Unicode line and paragraph
/// separators, replaced by a space.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || c == '\u{2028}' || c == '\u{2029}' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// A sample value as a person reads it: integral values without a decimal
/// (`3`), others to at most 3 decimals with trailing zeros trimmed (`12.5`).
fn sample_value(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 {
        return format!("{v:.0}");
    }
    let s = format!("{v:.3}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use chrono::{DateTime, TimeZone, Utc};

    use super::{body, sample_value, subject};
    use crate::domain::{DownReason, HealthState};
    use crate::notify::{AlertEvent, AlertKind, Outage, Reminder};
    use crate::state::{FaultChange, StateChange};

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000 + secs, 0).unwrap()
    }

    fn t0() -> DateTime<Utc> {
        at(0)
    }

    fn event(metric: &str, kind: AlertKind, headline: &str) -> AlertEvent {
        AlertEvent {
            target_name: "shop".into(),
            target_address: "https://shop.example.com/".into(),
            plugin: "web-vitals".into(),
            metric: metric.into(),
            kind,
            headline: headline.into(),
            samples: vec![],
            outage: None,
            incident: None,
        }
    }

    fn change(from: HealthState, to: HealthState, reason: Option<DownReason>) -> AlertKind {
        AlertKind::StateChange(StateChange {
            from,
            to,
            reason,
            at: t0(),
        })
    }

    fn down_event() -> AlertEvent {
        let mut e = event(
            "tls",
            change(
                HealthState::Up,
                HealthState::Down,
                Some(DownReason::Check("certificate expires in 3 days".into())),
            ),
            "TLS certificate for shop.example.com: certificate expires in 3 days",
        );
        e.samples = vec![("days_remaining".into(), 3.0)];
        e
    }

    #[test]
    fn a_down_alert_s_subject_and_body() {
        let e = down_event();
        assert_eq!(
            subject(&e),
            "[BEACON] DOWN shop: TLS certificate for shop.example.com: certificate expires in 3 days"
        );
        assert_eq!(
            body(&e),
            "TLS certificate for shop.example.com: certificate expires in 3 days\n\
             \n\
             Target: shop\n\
             Address: https://shop.example.com/\n\
             Metric: web-vitals/tls\n\
             State: up -> down\n\
             Reason: certificate expires in 3 days\n\
             days_remaining: 3\n\
             Time: 2023-11-14T22:13:20+00:00\n"
        );
    }

    #[test]
    fn a_down_alert_s_body_names_its_incident() {
        // The spec gives the first Down alert an `incident` object; in an
        // email it is a line, written as the follow-up's `Incident:` lines
        // are, so a Down email can be matched to its follow-up.
        let mut e = down_event();
        e.incident = Some(crate::diagnosis::IncidentRef {
            key: crate::domain::TargetKey::new(
                crate::domain::TargetId("shop".into()),
                "web-vitals",
                "tls",
            ),
            started_at: at(-60),
        });
        assert_eq!(
            body(&e),
            "TLS certificate for shop.example.com: certificate expires in 3 days\n\
             \n\
             Target: shop\n\
             Address: https://shop.example.com/\n\
             Metric: web-vitals/tls\n\
             State: up -> down\n\
             Reason: certificate expires in 3 days\n\
             days_remaining: 3\n\
             Incident: shop web-vitals/tls, started 2023-11-14T22:12:20+00:00\n\
             Time: 2023-11-14T22:13:20+00:00\n"
        );
    }

    /// A reminder, four hours into an `uptime` outage of `shop`.
    fn reminder_event() -> AlertEvent {
        let mut e = event(
            "uptime",
            AlertKind::Reminder(Reminder {
                reason: Some(DownReason::ConnectRefused),
                down_since: at(-14_400),
                down_for: std::time::Duration::from_secs(14_400),
                at: t0(),
            }),
            "Reminder: shop.example.com is not responding: connection refused (down for 4h)",
        );
        e.samples = vec![("latency_ms".into(), 12.5)];
        e.incident = Some(crate::diagnosis::IncidentRef {
            key: crate::domain::TargetKey::new(
                crate::domain::TargetId("shop".into()),
                "web-vitals",
                "uptime",
            ),
            started_at: at(-14_400),
        });
        e
    }

    #[test]
    fn a_reminder_s_subject_and_body() {
        let e = reminder_event();
        assert_eq!(
            subject(&e),
            "[BEACON] STILL DOWN shop: Reminder: shop.example.com is not responding: \
             connection refused (down for 4h)"
        );
        assert_eq!(
            body(&e),
            "Reminder: shop.example.com is not responding: connection refused (down for 4h)\n\
             \n\
             Target: shop\n\
             Address: https://shop.example.com/\n\
             Metric: web-vitals/uptime\n\
             Reason: connection refused\n\
             latency_ms: 12.5\n\
             Down since: 2023-11-14T18:13:20+00:00\n\
             Down for: 4h\n\
             Incident: shop web-vitals/uptime, started 2023-11-14T18:13:20+00:00\n\
             Time: 2023-11-14T22:13:20+00:00\n"
        );
    }

    #[test]
    fn a_reminder_s_subject_is_one_line() {
        let mut e = reminder_event();
        e.target_name = "shop\r\nBcc: someone@example.com".into();
        let subject = subject(&e);
        assert_eq!(
            subject,
            "[BEACON] STILL DOWN shop Bcc: someone@example.com: Reminder: shop.example.com is \
             not responding: connection refused (down for 4h)"
        );
        assert!(!subject.contains(['\r', '\n']), "{subject:?}");
    }

    #[test]
    fn a_recovery_s_body_has_down_since_and_down_for() {
        let mut e = event(
            "uptime",
            change(HealthState::Down, HealthState::Up, None),
            "shop.example.com is back up after 12m 30s",
        );
        e.outage = Some(Outage {
            started_at: at(-750),
            ended_at: t0(),
            duration: std::time::Duration::from_secs(750),
        });
        assert_eq!(
            subject(&e),
            "[BEACON] RECOVERED shop: shop.example.com is back up after 12m 30s"
        );
        assert_eq!(
            body(&e),
            "shop.example.com is back up after 12m 30s\n\
             \n\
             Target: shop\n\
             Address: https://shop.example.com/\n\
             Metric: web-vitals/uptime\n\
             State: down -> up\n\
             Down since: 2023-11-14T22:00:50+00:00\n\
             Down for: 12m 30s\n\
             Time: 2023-11-14T22:13:20+00:00\n"
        );
    }

    #[test]
    fn degraded_and_improved_subjects_carry_their_labels() {
        let degraded = event(
            "perf",
            change(HealthState::Up, HealthState::Degraded, None),
            "shop.example.com is slow",
        );
        assert_eq!(
            subject(&degraded),
            "[BEACON] DEGRADED shop: shop.example.com is slow"
        );
        let improved = event(
            "perf",
            change(HealthState::Degraded, HealthState::Up, None),
            "shop.example.com is fast again",
        );
        assert_eq!(
            subject(&improved),
            "[BEACON] IMPROVED shop: shop.example.com is fast again"
        );
        assert_eq!(
            body(&improved),
            "shop.example.com is fast again\n\
             \n\
             Target: shop\n\
             Address: https://shop.example.com/\n\
             Metric: web-vitals/perf\n\
             State: degraded -> up\n\
             Time: 2023-11-14T22:13:20+00:00\n"
        );
    }

    #[test]
    fn a_fault_subject_says_beacon_problem_and_body_has_the_summary() {
        let e = event(
            "tls",
            AlertKind::BeaconFault(FaultChange::Opened {
                reason: "probe panicked".into(),
                since: at(-60),
                at: t0(),
                last_confirmed: HealthState::Up,
            }),
            "BEACON cannot measure tls for shop (a BEACON problem, not the site)",
        );
        assert_eq!(
            subject(&e),
            "[BEACON problem] shop: BEACON cannot measure tls for shop (a BEACON problem, not the site)"
        );
        assert_eq!(
            body(&e),
            "BEACON cannot measure tls for shop (a BEACON problem, not the site)\n\
             \n\
             Target: shop\n\
             Address: https://shop.example.com/\n\
             Metric: web-vitals/tls\n\
             Reason: probe panicked\n\
             Time: 2023-11-14T22:13:20+00:00\n\
             Summary: BEACON could not measure tls for shop: probe panicked. This is a BEACON \
             problem, not a site problem: the site was last confirmed up, and BEACON cannot \
             tell whether that has changed.\n"
        );
    }

    #[test]
    fn a_fault_resolution_s_subject_and_body() {
        let e = event(
            "tls",
            AlertKind::BeaconFault(FaultChange::Resolved {
                since: at(-60),
                at: t0(),
            }),
            "BEACON can measure tls for shop again",
        );
        assert_eq!(
            subject(&e),
            "[BEACON problem] shop: BEACON can measure tls for shop again"
        );
        assert_eq!(
            body(&e),
            "BEACON can measure tls for shop again\n\
             \n\
             Target: shop\n\
             Address: https://shop.example.com/\n\
             Metric: web-vitals/tls\n\
             Time: 2023-11-14T22:13:20+00:00\n\
             Summary: BEACON can measure tls for shop again.\n"
        );
    }

    #[test]
    fn a_test_alert_s_subject() {
        assert_eq!(subject(&AlertEvent::test(t0())), "[BEACON] Test alert");
    }

    #[test]
    fn a_test_alert_s_body_is_its_headline_and_time() {
        assert_eq!(
            body(&AlertEvent::test(t0())),
            "BEACON test alert: this channel works\n\
             \n\
             Time: 2023-11-14T22:13:20+00:00\n"
        );
    }

    #[test]
    fn subject_is_one_line_whatever_the_headline() {
        let mut e = down_event();
        e.target_name = "shop\r\nBcc: attacker@example.com".into();
        e.headline = "line one\nline two".into();
        let s = subject(&e);
        assert!(!s.contains('\n') && !s.contains('\r'), "{s:?}");
        assert_eq!(
            s,
            "[BEACON] DOWN shop Bcc: attacker@example.com: line one line two"
        );
    }

    #[test]
    fn a_value_cannot_forge_a_body_line() {
        let mut e = down_event();
        e.target_name = "shop\nReason: all fine".into();
        let b = body(&e);
        assert!(!b.contains("\nReason: all fine"), "{b:?}");
        assert!(b.contains("\nTarget: shop Reason: all fine\n"), "{b:?}");
    }

    fn follow_up_event(ask: bool) -> AlertEvent {
        use crate::diagnosis::{Cause, IncidentRef};
        use crate::domain::{TargetId, TargetKey};
        use crate::notify::FollowUp;

        let started = DateTime::parse_from_rfc3339("2026-11-03T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let incident = IncidentRef {
            key: TargetKey::new(TargetId("app02".into()), "web-vitals", "uptime"),
            started_at: started,
        };
        AlertEvent {
            target_name: "App02".into(),
            target_address: "https://app02.example.com/".into(),
            plugin: "web-vitals".into(),
            metric: "uptime".into(),
            kind: AlertKind::FollowUp(FollowUp {
                incidents: vec![incident.clone()],
                cause: if ask { Cause::CleanStop } else { Cause::Crash },
                evidence: vec![
                    "proxmox: shutdown of pve1/ct/101 requested at 2026-11-01 23:16:25 UTC by root@pam"
                        .into(),
                ],
                also_down: vec!["HA".into()],
                recovered: false,
                actor: Some("root@pam".into()),
                stopped_at: Some(at(0)),
                planned_until: None,
                ask,
            }),
            headline: "App02 was stopped cleanly at 23:16 by root@pam. Planned? Also down: HA."
                .into(),
            samples: vec![],
            outage: None,
            incident: Some(incident),
        }
    }

    #[test]
    fn a_follow_up_email_explains_how_to_answer() {
        let e = follow_up_event(true);
        assert_eq!(
            subject(&e),
            "[BEACON] Follow-up App02: App02 was stopped cleanly at 23:16 by root@pam. Planned? \
             Also down: HA."
        );
        assert_eq!(
            body(&e),
            "App02 was stopped cleanly at 23:16 by root@pam. Planned? Also down: HA.\n\
             \n\
             Target: App02\n\
             Address: https://app02.example.com/\n\
             Metric: web-vitals/uptime\n\
             Cause: clean_stop\n\
             Evidence: proxmox: shutdown of pve1/ct/101 requested at 2026-11-01 23:16:25 UTC by root@pam\n\
             Also down: HA\n\
             Incident: app02 web-vitals/uptime, started 2026-11-03T09:00:00+00:00\n\
             \n\
             Was it planned? To answer, POST this JSON to /api/incidents/answer on BEACON, \
             with BEACON's API token as a bearer token, setting \"answer\" to \"planned\" or \
             \"not_planned\" and \"answered_by\" to your name:\n\
             {\"target_id\":\"app02\",\"plugin\":\"web-vitals\",\"metric\":\"uptime\",\
             \"started_at\":\"2026-11-03T09:00:00+00:00\",\"answer\":\"planned\",\
             \"answered_by\":\"your name\"}\n"
        );

        let crash = body(&follow_up_event(false));
        assert!(crash.contains("Cause: crash\n"), "{crash}");
        assert!(
            !crash.contains("/api/incidents/answer"),
            "nothing to answer: {crash}"
        );
    }

    #[test]
    fn sample_values_print_plainly() {
        assert_eq!(sample_value(3.0), "3");
        assert_eq!(sample_value(12.5), "12.5");
        assert_eq!(sample_value(0.123456), "0.123");
    }
}
