//! The words of a follow-up's headline.
//!
//! Rationale: a follow-up says why a target went down, after its Down alert.
//! Every channel (the webhook's `headline`, the email's subject) carries the
//! same one line, so it is written once, here, and its exact wording is
//! pinned by the tests below.

use chrono::{DateTime, Utc};

use crate::diagnosis::Cause;
use crate::notify::FollowUp;

/// The one-line headline of `f` for the target called `target_name`.
///
/// Times are `HH:MM` in UTC, the timezone every other alert's times are
/// given in. A time the follow-up does not carry is left out rather than
/// guessed. The also-down and recovered sentences follow a full stop, and
/// a planned stop that has recovered is not called still down. `Unknown`
/// is followed up only when other targets went down with it, so its
/// headline says the cause is unknown and the also-down sentence follows.
pub fn headline(target_name: &str, f: &FollowUp) -> String {
    let at = |when: Option<DateTime<Utc>>| {
        when.map(|t| format!(" at {}", hh_mm(t)))
            .unwrap_or_default()
    };
    let mut line = match f.cause {
        Cause::Crash => match f.evidence.first() {
            Some(first) => format!("{target_name} crashed: {first}"),
            None => format!("{target_name} crashed"),
        },
        Cause::CleanStop => {
            let by = f
                .actor
                .as_ref()
                .map(|actor| format!(" by {actor}"))
                .unwrap_or_default();
            format!(
                "{target_name} was stopped cleanly{}{by}. Planned?",
                at(f.stopped_at)
            )
        }
        Cause::Planned => {
            let ended = match f.planned_until {
                Some(end) => format!("the silence ended at {}", hh_mm(end)),
                None => "the silence has ended".to_string(),
            };
            // Back up already: "still down" would contradict the
            // recovered sentence that follows.
            let still = if f.recovered {
                ""
            } else {
                " and it is still down"
            };
            format!(
                "{target_name} was stopped as planned{}; {ended}{still}",
                at(f.stopped_at)
            )
        }
        Cause::Unknown => format!("{target_name}: the cause is unknown"),
    };
    let mut sentence = |text: &str| {
        if !line.ends_with(['.', '?']) {
            line.push('.');
        }
        line.push(' ');
        line.push_str(text);
    };
    if !f.also_down.is_empty() {
        sentence(&format!("Also down: {}.", f.also_down.join(", ")));
    }
    if f.recovered {
        sentence("It has since recovered.");
    }
    line
}

fn hh_mm(at: DateTime<Utc>) -> String {
    at.format("%H:%M").to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use chrono::{DateTime, Utc};

    use super::headline;
    use crate::diagnosis::{Cause, IncidentRef};
    use crate::domain::{TargetId, TargetKey};
    use crate::notify::FollowUp;

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn follow_up(cause: Cause, evidence: &[&str]) -> FollowUp {
        FollowUp {
            incidents: vec![IncidentRef {
                key: TargetKey::new(TargetId("app02".into()), "web-vitals", "uptime"),
                started_at: t("2026-11-03T09:00:00Z"),
            }],
            cause,
            evidence: evidence.iter().map(|s| s.to_string()).collect(),
            also_down: Vec::new(),
            recovered: false,
            actor: None,
            stopped_at: None,
            planned_until: None,
            ask: false,
        }
    }

    /// Task 8's App02 line: CT 105 shut down by root@pam.
    const APP02_STOP: &str =
        "proxmox: shutdown of pve1/ct/101 requested at 2026-11-01 23:16:25 UTC by root@pam";

    /// Task 8's Media line: the segfault with no stop request.
    const FRIGATE_CRASH: &str =
        "docker: container app01/media exited 139 at 2026-11-03 07:12:51 UTC, no stop requested";

    #[test]
    fn a_crash_names_its_first_evidence_line() {
        let f = follow_up(Cause::Crash, &[FRIGATE_CRASH, "a second line"]);
        assert_eq!(
            headline("Media", &f),
            "Media crashed: docker: container app01/media exited 139 at \
             2026-11-03 07:12:51 UTC, no stop requested"
        );
    }

    #[test]
    fn a_clean_stop_with_an_actor_names_them_and_asks() {
        let mut f = follow_up(Cause::CleanStop, &[APP02_STOP]);
        f.actor = Some("root@pam".into());
        f.stopped_at = Some(t("2026-11-01T23:16:25Z"));
        f.ask = true;
        assert_eq!(
            headline("App02", &f),
            "App02 was stopped cleanly at 23:16 by root@pam. Planned?"
        );
    }

    #[test]
    fn a_clean_stop_without_an_actor_asks() {
        let mut f = follow_up(
            Cause::CleanStop,
            &["docker: stop of app01/media requested at 2026-11-03 07:12:40 UTC"],
        );
        f.stopped_at = Some(t("2026-11-03T07:12:40Z"));
        f.ask = true;
        assert_eq!(
            headline("Media", &f),
            "Media was stopped cleanly at 07:12. Planned?"
        );
    }

    #[test]
    fn a_planned_stop_says_the_silence_ended_and_it_is_still_down() {
        let mut f = follow_up(Cause::Planned, &[APP02_STOP]);
        f.actor = Some("root@pam".into());
        f.stopped_at = Some(t("2026-11-01T23:16:25Z"));
        f.planned_until = Some(t("2026-11-02T01:00:00Z"));
        assert_eq!(
            headline("App02", &f),
            "App02 was stopped as planned at 23:16; the silence ended at 01:00 and it is \
             still down"
        );
    }

    /// A planned stop that came back before the follow-up went is not
    /// "still down": the headline would contradict its own last sentence.
    #[test]
    fn a_planned_stop_that_recovered_is_not_said_to_be_still_down() {
        let mut f = follow_up(Cause::Planned, &[APP02_STOP]);
        f.stopped_at = Some(t("2026-11-01T23:16:25Z"));
        f.planned_until = Some(t("2026-11-02T01:00:00Z"));
        f.recovered = true;
        assert_eq!(
            headline("App02", &f),
            "App02 was stopped as planned at 23:16; the silence ended at 01:00. It has since \
             recovered."
        );
    }

    /// The suffixes are sentences of their own, so a headline that does
    /// not end in a full stop or question mark gets one before them.
    #[test]
    fn others_down_are_listed_after_the_headline() {
        let mut f = follow_up(Cause::Crash, &[FRIGATE_CRASH]);
        f.also_down = vec!["home-automation".into(), "voice-assistant".into()];
        assert_eq!(
            headline("Media", &f),
            "Media crashed: docker: container app01/media exited 139 at \
             2026-11-03 07:12:51 UTC, no stop requested. Also down: home-automation, voice-assistant."
        );
    }

    #[test]
    fn a_recovered_target_says_so_last() {
        let mut f = follow_up(Cause::CleanStop, &[APP02_STOP]);
        f.actor = Some("root@pam".into());
        f.stopped_at = Some(t("2026-11-01T23:16:25Z"));
        f.ask = true;
        f.also_down = vec!["HA".into()];
        f.recovered = true;
        assert_eq!(
            headline("App02", &f),
            "App02 was stopped cleanly at 23:16 by root@pam. Planned? Also down: HA. \
             It has since recovered."
        );
    }
}
