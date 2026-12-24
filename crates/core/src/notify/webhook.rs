//! Generic webhook notifier.
//!
//! Rationale: one implementation that lets any customer wire BEACON into
//! whatever they already run — maximum versatility for minimum code. Slack and
//! PagerDuty become additional `Notifier` impls later.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use url::Url;

use crate::diagnosis::IncidentRef;
use crate::notify::{headline, AlertEvent, AlertKind, Notifier, NotifyError, ANSWER_PATH};
use crate::state::FaultChange;

/// Where alerts are POSTed.
#[derive(Debug, Clone)]
pub struct WebhookConfig {
    /// Endpoint every alert for this notifier is POSTed to.
    pub url: Url,
    /// Whether this webhook takes follow-ups (`follow_ups` in its config
    /// section). Off by default: a receiver that does not know the
    /// `follow_up` kind may treat it as a new alert.
    pub follow_ups: bool,
}

/// JSON body delivered to the customer's endpoint.
///
/// `kind` separates the site's own state changes from BEACON faults, so a
/// customer's alerting rules can route "BEACON cannot measure" to whoever runs
/// BEACON, never to whoever runs the site. Fields that do not apply to a kind
/// are omitted, except `reason`, which state changes have always sent as
/// `null` when absent. `plugin`, `metric` and `address` are present for every
/// kind except `"test"`, which is about no target. A `"follow_up"` carries
/// neither `reason` nor `at`: it is about an incident, not one probe. A
/// `"reminder"` carries no `from` and no `to`: it is not a change.
#[derive(Debug, Serialize)]
struct Payload<'a> {
    /// `"state_change"`, `"beacon_fault"`, `"test"`, `"follow_up"` or
    /// `"reminder"`.
    kind: &'static str,
    /// Target name as configured; `"BEACON"` for a test alert.
    target: &'a str,
    /// The target's address (a redacted URL, `host` / `host:port`, or the
    /// literal `heartbeat`, never the token), so the alert is actionable
    /// without a lookup.
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<&'a str>,
    /// Which plugin produced this alert, e.g. `"web-vitals"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    plugin: Option<&'a str>,
    /// Which metric produced this alert, e.g. `"tls"` or `"uptime"`.
    ///
    /// C6: without `plugin`/`metric`, a certificate expiring in three days
    /// and a site that is genuinely unreachable both POST `"to": "down"`
    /// with nothing but `reason`'s free-text English distinguishing them —
    /// a customer's alerting rules keyed on structured fields could not
    /// tell a TLS expiry warning from a real outage.
    #[serde(skip_serializing_if = "Option::is_none")]
    metric: Option<&'a str>,
    /// State moved from, e.g. `"up"`; state changes only.
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<&'static str>,
    /// State moved to, e.g. `"down"`; state changes only.
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<&'static str>,
    /// `"open"` or `"resolved"`; faults only.
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
    /// Why the site is down, or why BEACON could not measure. `null` when
    /// absent, as on a reminder with no stored reason; left out of a
    /// follow-up only.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Option<String>>,
    /// When the fault opened; faults only.
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<String>,
    /// RFC 3339 timestamp of this event; every kind but a follow-up. On a
    /// reminder, the probe that raised it.
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
    /// The site's confirmed state when BEACON lost the ability to measure
    /// it, e.g. `"down"`; fault openings only. A fault says nothing new about
    /// the site, so this is the last thing BEACON knows, never a verdict.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_confirmed: Option<&'static str>,
    /// One line a person can read; faults only.
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    /// One line a person can act on; every kind.
    headline: &'a str,
    /// The triggering probe's samples by name; omitted when it had none.
    #[serde(skip_serializing_if = "Option::is_none")]
    samples: Option<BTreeMap<&'a str, f64>>,
    /// RFC 3339 time of the outage's first failed probe; recoveries from
    /// Down and reminders only.
    #[serde(skip_serializing_if = "Option::is_none")]
    down_since: Option<String>,
    /// Whole seconds from the first failed probe to the first good one;
    /// recoveries from Down and reminders only. On a reminder the outage is
    /// still running, so this is the time so far, to the reminding probe.
    #[serde(skip_serializing_if = "Option::is_none")]
    down_for_secs: Option<u64>,
    /// The incident a Down alert opens, the same one on each of its
    /// reminders, or a follow-up's first incident.
    #[serde(skip_serializing_if = "Option::is_none")]
    incident: Option<IncidentJson<'a>>,
    /// Every incident a follow-up is about; follow-ups only.
    #[serde(skip_serializing_if = "Option::is_none")]
    incidents: Option<Vec<IncidentJson<'a>>>,
    /// `"crash"`, `"clean_stop"`, `"planned"` or `"unknown"`; follow-ups
    /// only.
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<&'static str>,
    /// The diagnosis's evidence lines; follow-ups only.
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<&'a [String]>,
    /// Other targets down at the same time, by name; follow-ups only.
    #[serde(skip_serializing_if = "Option::is_none")]
    also_down: Option<&'a [String]>,
    /// The target recovered before the follow-up went; follow-ups only.
    #[serde(skip_serializing_if = "Option::is_none")]
    recovered: Option<bool>,
    /// How to answer a clean stop's question; only when it asks one. It
    /// never carries a credential: the receiver calls the path with the API
    /// token it already holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    answers: Option<Answers>,
}

/// An incident as the answer endpoint identifies it.
#[derive(Debug, Serialize)]
struct IncidentJson<'a> {
    target_id: &'a str,
    plugin: &'a str,
    metric: &'a str,
    /// RFC 3339 time of the incident's first failed probe.
    started_at: String,
}

impl<'a> From<&'a IncidentRef> for IncidentJson<'a> {
    fn from(incident: &'a IncidentRef) -> Self {
        Self {
            target_id: &incident.key.target.0,
            plugin: &incident.key.plugin,
            metric: &incident.key.metric,
            started_at: incident.started_at.to_rfc3339(),
        }
    }
}

/// The answer endpoint's path and the two answers it takes.
#[derive(Debug, Serialize)]
struct Answers {
    path: &'static str,
    choices: [Choice; 2],
}

#[derive(Debug, Serialize)]
struct Choice {
    value: &'static str,
    label: &'static str,
}

fn answers() -> Answers {
    Answers {
        path: ANSWER_PATH,
        choices: [
            Choice {
                value: "planned",
                label: "Planned",
            },
            Choice {
                value: "not_planned",
                label: "Not planned",
            },
        ],
    }
}

/// Build the JSON body for `event`.
fn payload(event: &AlertEvent) -> Payload<'_> {
    let base = |kind| Payload {
        kind,
        target: &event.target_name,
        address: Some(event.target_address.as_str()),
        plugin: Some(event.plugin.as_str()),
        metric: Some(event.metric.as_str()),
        from: None,
        to: None,
        status: None,
        reason: Some(None),
        since: None,
        at: None,
        last_confirmed: None,
        summary: None,
        headline: &event.headline,
        samples: (!event.samples.is_empty()).then(|| {
            event
                .samples
                .iter()
                .map(|(name, value)| (name.as_str(), *value))
                .collect()
        }),
        down_since: event.outage.map(|o| o.started_at.to_rfc3339()),
        down_for_secs: event.outage.map(|o| o.duration.as_secs()),
        incident: event.incident.as_ref().map(IncidentJson::from),
        incidents: None,
        cause: None,
        evidence: None,
        also_down: None,
        recovered: None,
        answers: None,
    };
    match &event.kind {
        AlertKind::StateChange(c) => Payload {
            from: Some(c.from.tag()),
            to: Some(c.to.tag()),
            reason: Some(c.reason.as_ref().map(ToString::to_string)),
            at: Some(c.at.to_rfc3339()),
            ..base("state_change")
        },
        AlertKind::BeaconFault(FaultChange::Opened {
            reason,
            since,
            at,
            last_confirmed,
        }) => Payload {
            status: Some("open"),
            reason: Some(Some(reason.clone())),
            since: Some(since.to_rfc3339()),
            at: Some(at.to_rfc3339()),
            last_confirmed: Some(last_confirmed.tag()),
            summary: headline::fault_summary(event),
            ..base("beacon_fault")
        },
        AlertKind::BeaconFault(FaultChange::Resolved { since, at }) => Payload {
            status: Some("resolved"),
            since: Some(since.to_rfc3339()),
            at: Some(at.to_rfc3339()),
            summary: headline::fault_summary(event),
            ..base("beacon_fault")
        },
        AlertKind::Test { at } => Payload {
            address: None,
            plugin: None,
            metric: None,
            at: Some(at.to_rfc3339()),
            ..base("test")
        },
        AlertKind::FollowUp(f) => Payload {
            reason: None,
            incident: f
                .incidents
                .first()
                .or(event.incident.as_ref())
                .map(IncidentJson::from),
            incidents: Some(f.incidents.iter().map(IncidentJson::from).collect()),
            cause: Some(f.cause.tag()),
            evidence: Some(&f.evidence),
            also_down: Some(&f.also_down),
            recovered: Some(f.recovered),
            answers: f.ask.then(answers),
            ..base("follow_up")
        },
        AlertKind::Reminder(r) => Payload {
            reason: Some(r.reason.as_ref().map(ToString::to_string)),
            at: Some(r.at.to_rfc3339()),
            down_since: Some(r.down_since.to_rfc3339()),
            down_for_secs: Some(r.down_for.as_secs()),
            ..base("reminder")
        },
    }
}

/// What went wrong sending to the endpoint, without its URL.
///
/// reqwest's own text names the request URL, whose path or query may carry
/// a token, and this text reaches logs and the test-alert response. The
/// causes (e.g. "Connection refused") are kept: they are the part a person
/// can act on.
fn transport_problem(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut message = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// POSTs alerts as JSON.
pub struct WebhookNotifier {
    /// Shared client, reused for its connection pool.
    client: reqwest::Client,
    /// Endpoint every alert is POSTed to.
    url: Url,
    /// `WebhookConfig::follow_ups`.
    follow_ups: bool,
}

impl WebhookNotifier {
    /// Build one client, reused for its connection pool.
    pub fn new(cfg: WebhookConfig) -> Result<Self, NotifyError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(concat!("beacon/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| NotifyError::Transport("webhook".into(), e.to_string()))?;
        Ok(Self {
            client,
            url: cfg.url,
            follow_ups: cfg.follow_ups,
        })
    }
}

#[async_trait]
impl Notifier for WebhookNotifier {
    fn name(&self) -> &str {
        "webhook"
    }

    /// The URL's host only: its path or query may carry a token.
    fn host(&self) -> Option<String> {
        self.url.host_str().map(str::to_string)
    }

    fn follow_ups(&self) -> bool {
        self.follow_ups
    }

    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        let response = self
            .client
            .post(self.url.clone())
            .json(&payload(event))
            .send()
            .await
            .map_err(|e| NotifyError::Transport("webhook".into(), transport_problem(e)))?;

        let status = response.status();
        if !status.is_success() {
            return Err(NotifyError::Rejected("webhook".into(), status.as_u16()));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::payload;
    use crate::diagnosis::IncidentRef;
    use crate::domain::{DownReason, HealthState, TargetId, TargetKey};
    use crate::notify::{AlertEvent, AlertKind, Outage, Reminder};
    use crate::state::{FaultChange, StateChange};

    fn event(kind: AlertKind) -> AlertEvent {
        AlertEvent {
            target_name: "shop".into(),
            target_address: "https://shop.example.com/".into(),
            plugin: "web-vitals".into(),
            metric: "tls".into(),
            kind,
            headline: String::new(),
            samples: vec![],
            outage: None,
            incident: None,
        }
    }

    fn at(secs: i64) -> chrono::DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000 + secs, 0).unwrap()
    }

    #[test]
    fn a_state_change_keeps_its_shape_and_says_so() {
        let json = serde_json::to_value(payload(&event(AlertKind::StateChange(StateChange {
            from: HealthState::Up,
            to: HealthState::Down,
            reason: Some(DownReason::Dns),
            at: at(0),
        }))))
        .unwrap();
        assert_eq!(json["kind"], "state_change");
        assert_eq!(json["from"], "up");
        assert_eq!(json["to"], "down");
        assert_eq!(json["reason"], "dns resolution failed");
        assert!(json.get("summary").is_none() && json.get("status").is_none());
    }

    fn opening(last_confirmed: HealthState) -> serde_json::Value {
        serde_json::to_value(payload(&event(AlertKind::BeaconFault(
            FaultChange::Opened {
                reason: "could not load the platform trust store".into(),
                since: at(0),
                at: at(180),
                last_confirmed,
            },
        ))))
        .unwrap()
    }

    #[test]
    fn a_fault_opening_is_labelled_a_beacon_problem() {
        let json = opening(HealthState::Up);
        assert_eq!(json["kind"], "beacon_fault");
        assert_eq!(json["status"], "open");
        assert_eq!(json["since"], at(0).to_rfc3339());
        assert_eq!(json["at"], at(180).to_rfc3339());
        assert!(
            json.get("from").is_none() && json.get("to").is_none(),
            "a fault has no site state: {json}"
        );
        let summary = json["summary"].as_str().unwrap();
        assert!(
            summary.contains("BEACON could not measure tls for shop"),
            "{summary}"
        );
        assert!(summary.contains("not a site problem"), "{summary}");
    }

    #[test]
    fn a_fault_opening_states_the_last_confirmed_state_and_never_says_not_down() {
        for state in [HealthState::Up, HealthState::Degraded, HealthState::Down] {
            let json = opening(state);
            assert_eq!(json["last_confirmed"], state.tag(), "{json}");
            let summary = json["summary"].as_str().unwrap();
            assert!(
                summary.contains(&format!(
                    "the site was last confirmed {}, and BEACON cannot tell whether that has changed",
                    state.tag()
                )),
                "{summary}"
            );
            assert!(!summary.contains("not down"), "{summary}");
        }
    }

    #[test]
    fn a_fault_opening_before_any_confirmed_state_says_so() {
        let json = opening(HealthState::Unknown);
        assert_eq!(json["last_confirmed"], "unknown", "{json}");
        let summary = json["summary"].as_str().unwrap();
        assert!(
            summary.contains("the site's state had not been confirmed yet"),
            "{summary}"
        );
        assert!(!summary.contains("not down"), "{summary}");
        assert!(!summary.contains("last confirmed unknown"), "{summary}");
    }

    #[test]
    fn only_a_fault_opening_carries_last_confirmed() {
        let resolved = serde_json::to_value(payload(&event(AlertKind::BeaconFault(
            FaultChange::Resolved {
                since: at(0),
                at: at(600),
            },
        ))))
        .unwrap();
        assert!(resolved.get("last_confirmed").is_none(), "{resolved}");
    }

    #[test]
    fn a_fault_resolution_says_measuring_works_again() {
        let json = serde_json::to_value(payload(&event(AlertKind::BeaconFault(
            FaultChange::Resolved {
                since: at(0),
                at: at(600),
            },
        ))))
        .unwrap();
        assert_eq!(json["kind"], "beacon_fault");
        assert_eq!(json["status"], "resolved");
        assert_eq!(json["summary"], "BEACON can measure tls for shop again.");
    }

    #[test]
    fn every_kind_carries_its_headline() {
        let mut e = event(AlertKind::StateChange(StateChange {
            from: HealthState::Up,
            to: HealthState::Down,
            reason: Some(DownReason::Dns),
            at: at(0),
        }));
        e.headline = "shop: tls is down: dns resolution failed".into();
        let json = serde_json::to_value(payload(&e)).unwrap();
        assert_eq!(json["headline"], "shop: tls is down: dns resolution failed");
    }

    #[test]
    fn samples_are_an_object_and_omitted_when_empty() {
        let mut e = event(AlertKind::StateChange(StateChange {
            from: HealthState::Up,
            to: HealthState::Down,
            reason: None,
            at: at(0),
        }));
        assert!(serde_json::to_value(payload(&e))
            .unwrap()
            .get("samples")
            .is_none());
        e.samples = vec![("days_remaining".into(), 3.0)];
        assert_eq!(
            serde_json::to_value(payload(&e)).unwrap()["samples"],
            serde_json::json!({"days_remaining": 3.0})
        );
    }

    #[test]
    fn a_recovery_carries_down_since_and_down_for_secs() {
        let mut e = event(AlertKind::StateChange(StateChange {
            from: HealthState::Down,
            to: HealthState::Up,
            reason: None,
            at: at(750),
        }));
        e.outage = Some(Outage {
            started_at: at(0),
            ended_at: at(750),
            duration: std::time::Duration::from_secs(750),
        });
        let json = serde_json::to_value(payload(&e)).unwrap();
        assert_eq!(json["down_since"], at(0).to_rfc3339());
        assert_eq!(json["down_for_secs"], 750);
        assert_eq!(json["from"], "down", "existing fields unchanged");
    }

    #[test]
    fn a_test_alert_says_it_is_a_test() {
        let json = serde_json::to_value(payload(&AlertEvent::test(at(0)))).unwrap();
        assert_eq!(json["kind"], "test");
        assert_eq!(json["headline"], "BEACON test alert: this channel works");
        assert!(json.get("from").is_none() && json.get("status").is_none());
        for key in ["plugin", "metric", "address", "url"] {
            assert!(json.get(key).is_none(), "a test alert has no {key}: {json}");
        }
    }

    #[test]
    fn existing_kinds_keep_plugin_metric_and_address() {
        let state = event(AlertKind::StateChange(StateChange {
            from: HealthState::Up,
            to: HealthState::Down,
            reason: None,
            at: at(0),
        }));
        let fault = event(AlertKind::BeaconFault(FaultChange::Resolved {
            since: at(0),
            at: at(600),
        }));
        for e in [state, fault] {
            let json = serde_json::to_value(payload(&e)).unwrap();
            assert_eq!(json["plugin"], "web-vitals", "{json}");
            assert_eq!(json["metric"], "tls", "{json}");
            assert_eq!(json["address"], "https://shop.example.com/", "{json}");
            assert!(json.get("url").is_none(), "renamed, not repeated: {json}");
        }
    }

    /// The `uptime` incident of `shop` that started at `started_at`.
    fn incident(started_at: chrono::DateTime<Utc>) -> IncidentRef {
        IncidentRef {
            key: TargetKey::new(TargetId("shop".into()), "web-vitals", "uptime"),
            started_at,
        }
    }

    /// A reminder, four hours into an `uptime` outage of `shop`.
    fn reminder(reason: Option<DownReason>) -> AlertEvent {
        let mut e = event(AlertKind::Reminder(Reminder {
            reason,
            down_since: at(-14_400),
            down_for: std::time::Duration::from_secs(14_400),
            at: at(0),
        }));
        e.metric = "uptime".into();
        e.headline =
            "Reminder: shop.example.com is not responding: connection refused (down for 4h)".into();
        e.incident = Some(incident(at(-14_400)));
        e
    }

    #[test]
    fn a_reminder_has_its_own_kind_and_no_state_change_fields() {
        let json =
            serde_json::to_value(payload(&reminder(Some(DownReason::ConnectRefused)))).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "kind": "reminder",
                "target": "shop",
                "address": "https://shop.example.com/",
                "plugin": "web-vitals",
                "metric": "uptime",
                "reason": "connection refused",
                "at": "2023-11-14T22:13:20+00:00",
                "headline": "Reminder: shop.example.com is not responding: connection refused (down for 4h)",
                "down_since": "2023-11-14T18:13:20+00:00",
                "down_for_secs": 14400,
                "incident": {
                    "target_id": "shop",
                    "plugin": "web-vitals",
                    "metric": "uptime",
                    "started_at": "2023-11-14T18:13:20+00:00"
                }
            })
        );
    }

    #[test]
    fn a_reminder_without_a_stored_reason_sends_null() {
        let json = serde_json::to_value(payload(&reminder(None))).unwrap();
        assert_eq!(json["kind"], "reminder");
        assert_eq!(
            json.get("reason"),
            Some(&serde_json::Value::Null),
            "present, and null: {json}"
        );
    }

    /// Positive control: a first Down alert is, field for field, what it was
    /// before reminders existed.
    #[test]
    fn a_first_down_alert_s_body_is_exactly_this() {
        let mut e = event(AlertKind::StateChange(StateChange {
            from: HealthState::Up,
            to: HealthState::Down,
            reason: Some(DownReason::ConnectRefused),
            at: at(0),
        }));
        e.metric = "uptime".into();
        e.headline = "shop.example.com is not responding: connection refused".into();
        e.samples = vec![("latency_ms".into(), 12.5)];
        e.incident = Some(incident(at(-60)));
        assert_eq!(
            serde_json::to_value(payload(&e)).unwrap(),
            serde_json::json!({
                "kind": "state_change",
                "target": "shop",
                "address": "https://shop.example.com/",
                "plugin": "web-vitals",
                "metric": "uptime",
                "from": "up",
                "to": "down",
                "reason": "connection refused",
                "at": "2023-11-14T22:13:20+00:00",
                "headline": "shop.example.com is not responding: connection refused",
                "samples": { "latency_ms": 12.5 },
                "incident": {
                    "target_id": "shop",
                    "plugin": "web-vitals",
                    "metric": "uptime",
                    "started_at": "2023-11-14T22:12:20+00:00"
                }
            })
        );
    }

    /// Positive control: so is a recovery.
    #[test]
    fn a_recovery_s_body_is_exactly_this() {
        let mut e = event(AlertKind::StateChange(StateChange {
            from: HealthState::Down,
            to: HealthState::Up,
            reason: None,
            at: at(0),
        }));
        e.metric = "uptime".into();
        e.headline = "shop.example.com is back up after 12m 30s".into();
        e.outage = Some(Outage {
            started_at: at(-750),
            ended_at: at(0),
            duration: std::time::Duration::from_secs(750),
        });
        assert_eq!(
            serde_json::to_value(payload(&e)).unwrap(),
            serde_json::json!({
                "kind": "state_change",
                "target": "shop",
                "address": "https://shop.example.com/",
                "plugin": "web-vitals",
                "metric": "uptime",
                "from": "down",
                "to": "up",
                "reason": null,
                "at": "2023-11-14T22:13:20+00:00",
                "headline": "shop.example.com is back up after 12m 30s",
                "down_since": "2023-11-14T22:00:50+00:00",
                "down_for_secs": 750
            })
        );
    }
}
