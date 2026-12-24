//! The alerting seam.
//!
//! Rationale: customers integrate BEACON into tooling they already run, so the
//! generic webhook and email both ship, built from config by [`build`], and
//! the trait is the integration point for Slack, PagerDuty or any further
//! channel as another `Notifier` impl.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use thiserror::Error;

use crate::config::NotifierSection;
use crate::diagnosis::{Cause, IncidentRef};
use crate::domain::{DownReason, HealthState};
use crate::state::{FaultChange, StateChange};

pub mod email;
pub mod followup;
pub mod headline;
pub mod set;
pub mod text;
pub mod webhook;

pub use set::NotifierSet;

/// The path of the endpoint that records an answer to a clean stop's
/// follow-up. A follow-up names it; it never carries a credential.
pub const ANSWER_PATH: &str = "/api/incidents/answer";

/// Failures of delivery, never of a monitored service.
#[derive(Debug, Error)]
pub enum NotifyError {
    #[error("notifier {0} could not reach its endpoint: {1}")]
    Transport(String, String),

    #[error("notifier {0} was rejected with status {1}")]
    Rejected(String, u16),

    /// A server that was reached answered "try again later" (an SMTP 4xx).
    /// Retried like any failed delivery.
    #[error("notifier {0}'s server deferred delivery: {1}")]
    Deferred(String, String),

    /// The message could not be built, so nothing was sent.
    #[error("notifier {0} could not build the message: {1}")]
    Message(String, String),
}

/// A confirmed state change, a BEACON fault change, or a reminder of an
/// outage still going on, addressed for delivery.
#[derive(Debug, Clone)]
pub struct AlertEvent {
    /// Human-readable target name.
    pub target_name: String,
    /// The target's address (`Address::display`, so a URL is redacted),
    /// included so an alert is actionable without a lookup.
    pub target_address: String,
    /// Which plugin produced this alert, e.g. `"web-vitals"`.
    ///
    /// C6: without this (and `metric` below), a webhook payload carries no
    /// way to tell which of a target's several metrics fired. Under the
    /// fan-out (Task 6), one target can run several independently-alerting
    /// metrics — `web-vitals`'s own `uptime` and `tls` both — and both map
    /// `Outcome::Down` to the identical `"to": "down"` tag with nothing but
    /// English prose in `reason` distinguishing "the site did not respond"
    /// from "the certificate expires in three days." A certificate nearing
    /// expiry on an otherwise healthy, fully reachable site paged the
    /// customer with the same shape as a genuine outage. Sourced from
    /// `result.key.plugin` — which was already in scope, unused, at the
    /// alert construction site in `scheduler::probe_once`.
    pub plugin: String,
    /// Which metric produced this alert, e.g. `"tls"`. See `plugin`'s doc.
    pub metric: String,
    /// What this alert announces.
    pub kind: AlertKind,
    /// One line a person can act on. Always set.
    pub headline: String,
    /// The triggering probe's samples; empty when it had none, or on a
    /// retry or a reminder from a probe that is not itself Down.
    pub samples: Vec<(String, f64)>,
    /// Set on a recovery from Down only.
    pub outage: Option<Outage>,
    /// The incident a Down alert opens, identified the way the answer
    /// endpoint identifies it; a reminder names the same one. `None` on
    /// every other alert.
    pub incident: Option<IncidentRef>,
}

/// What an alert announces about the site, for headlines and subjects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertChange {
    Down,
    Recovered,
    Degraded,
    Improved,
}

impl AlertChange {
    /// `to == Down` is Down; `from == Down` is Recovered; `to == Degraded` is
    /// Degraded; otherwise (Degraded to Up) Improved.
    pub fn of(change: &StateChange) -> Self {
        if change.to == HealthState::Down {
            Self::Down
        } else if change.from == HealthState::Down {
            Self::Recovered
        } else if change.to == HealthState::Degraded {
            Self::Degraded
        } else {
            Self::Improved
        }
    }

    /// `"DOWN"`, `"RECOVERED"`, `"DEGRADED"` or `"IMPROVED"`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Down => "DOWN",
            Self::Recovered => "RECOVERED",
            Self::Degraded => "DEGRADED",
            Self::Improved => "IMPROVED",
        }
    }
}

/// A finished outage, first failed probe to first good probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outage {
    pub started_at: DateTime<Utc>,
    /// No shipped channel reads it yet (they send `started_at` and
    /// `duration`); carried so a future channel can say when it came back.
    pub ended_at: DateTime<Utc>,
    pub duration: std::time::Duration,
}

/// What a metric's `describe` is told.
#[derive(Debug, Clone, Copy)]
pub struct AlertFacts<'a> {
    pub change: AlertChange,
    pub reason: Option<&'a DownReason>,
    pub samples: &'a [(String, f64)],
    pub outage: Option<Outage>,
}

/// What an alert announces.
#[derive(Debug, Clone)]
pub enum AlertKind {
    /// A confirmed change of the site's health state.
    StateChange(StateChange),
    /// BEACON itself could not measure, or can again. Says nothing about the site.
    BeaconFault(FaultChange),
    /// A test alert sent on request; says nothing about any site.
    Test { at: DateTime<Utc> },
    /// What BEACON found caused an incident, sent once after its Down alert
    /// was delivered.
    FollowUp(FollowUp),
    /// An outage already announced is still going on. Not a change: the
    /// site's state is what the Down alert said it was.
    Reminder(Reminder),
}

/// A reminder that an outage already announced is still going on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reminder {
    /// Why the check is down: the reminding probe's own reason when it is
    /// Down, otherwise the latest stored Down probe's, or none.
    pub reason: Option<DownReason>,
    /// The outage's first failed probe.
    pub down_since: DateTime<Utc>,
    /// From `down_since` to `at`.
    pub down_for: std::time::Duration,
    /// The probe that raised the reminder.
    pub at: DateTime<Utc>,
}

/// A diagnosed incident group's follow-up.
#[derive(Debug, Clone, PartialEq)]
pub struct FollowUp {
    /// Every incident of the group, the first one first.
    pub incidents: Vec<IncidentRef>,
    pub cause: Cause,
    /// The verdict's evidence lines, in order.
    pub evidence: Vec<String>,
    /// The names of other targets down at the same time.
    pub also_down: Vec<String>,
    /// The target recovered before the follow-up went.
    pub recovered: bool,
    /// Who asked for the stop, when the source records it.
    pub actor: Option<String>,
    /// When the stop that explains a clean stop or a plan was requested.
    pub stopped_at: Option<DateTime<Utc>>,
    /// When the silence that declared a plan ended.
    pub planned_until: Option<DateTime<Utc>>,
    /// Ask the operator whether a clean stop was planned.
    pub ask: bool,
}

impl AlertEvent {
    /// The event `POST /api/notifiers/test` sends: addressed from BEACON
    /// itself, with no target, plugin or metric, and a headline that says
    /// only that the channel works.
    pub fn test(at: DateTime<Utc>) -> Self {
        Self {
            target_name: "BEACON".into(),
            target_address: String::new(),
            plugin: String::new(),
            metric: String::new(),
            kind: AlertKind::Test { at },
            headline: "BEACON test alert: this channel works".into(),
            samples: Vec::new(),
            outage: None,
            incident: None,
        }
    }
}

/// The test interface for `AlertEvent.kind`: tests and fakes read an alert
/// through these. Production code matches on `kind` directly (see
/// `webhook::payload`), so nothing outside tests calls them.
impl AlertEvent {
    /// The state change this alert announces, if it is one. Test interface.
    pub fn state_change(&self) -> Option<&StateChange> {
        match &self.kind {
            AlertKind::StateChange(c) => Some(c),
            AlertKind::BeaconFault(_)
            | AlertKind::Test { .. }
            | AlertKind::FollowUp(_)
            | AlertKind::Reminder(_) => None,
        }
    }

    /// The BEACON fault change this alert announces, if it is one. Test
    /// interface.
    pub fn fault(&self) -> Option<&FaultChange> {
        match &self.kind {
            AlertKind::BeaconFault(f) => Some(f),
            AlertKind::StateChange(_)
            | AlertKind::Test { .. }
            | AlertKind::FollowUp(_)
            | AlertKind::Reminder(_) => None,
        }
    }

    /// The reminder this alert is, if it is one. Test interface.
    pub fn reminder(&self) -> Option<&Reminder> {
        match &self.kind {
            AlertKind::Reminder(r) => Some(r),
            AlertKind::StateChange(_)
            | AlertKind::BeaconFault(_)
            | AlertKind::Test { .. }
            | AlertKind::FollowUp(_) => None,
        }
    }
}

/// Somewhere alerts are delivered.
#[async_trait]
pub trait Notifier: Send + Sync {
    /// Short name used in logs, e.g. `"webhook"`.
    fn name(&self) -> &str;

    /// The host this notifier delivers to, so a person can tell two of the
    /// same kind apart. Never a full URL: a webhook's path may carry a token.
    fn host(&self) -> Option<String> {
        None
    }

    /// Whether this notifier takes follow-ups. Off unless its config
    /// section switches them on.
    fn follow_ups(&self) -> bool {
        false
    }

    /// Deliver one alert. An error is logged by the caller. The scheduler
    /// retries a Down alarm, a recovery from Down, a fault opening and a
    /// reminder; a degraded or improved notice, a fault resolution, a
    /// follow-up and a test alert are sent once.
    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError>;
}

/// Build every configured notifier. Skipped sections come back as warnings
/// naming the section and the reason; the caller logs them.
///
/// Webhooks come first, in file order, then email. One section that cannot be
/// built never keeps the others from being built. No warning repeats a
/// webhook URL (it may carry a token) or the SMTP password.
pub fn build(section: &NotifierSection) -> (Vec<Arc<dyn Notifier>>, Vec<String>) {
    let mut built: Vec<Arc<dyn Notifier>> = Vec::new();
    let mut warnings = Vec::new();

    for (index, hook) in section.webhook.iter().enumerate() {
        let which = format!("[[notifier.webhook]] #{}", index + 1);
        match hook.url.parse::<url::Url>() {
            Ok(url) => match webhook::WebhookNotifier::new(webhook::WebhookConfig {
                url,
                follow_ups: hook.follow_ups,
            }) {
                Ok(n) => built.push(Arc::new(n)),
                Err(e) => warnings.push(format!("skipping {which}: {}", reason(&e))),
            },
            // `url::ParseError`'s message never echoes the input.
            Err(e) => warnings.push(format!(
                "skipping {which}: its url is not valid ({e}); check the url in your config"
            )),
        }
    }

    if let Some(email) = &section.email {
        // Validated here rather than left to `EmailNotifier::new`, which
        // reports a refusal as a transport error: the warning should give
        // the configuration's own problem, not "could not reach".
        match email.validate() {
            Err(e) => warnings.push(format!("skipping [notifier.email]: {e}")),
            Ok(()) => match email::EmailNotifier::new(email) {
                Ok(n) => built.push(Arc::new(n)),
                Err(e) => warnings.push(format!("skipping [notifier.email]: {}", reason(&e))),
            },
        }
    }

    (built, warnings)
}

/// Why a notifier could not be built, without the delivery wording
/// `NotifyError`'s `Display` uses for a failed send.
fn reason(e: &NotifyError) -> String {
    match e {
        NotifyError::Transport(_, msg)
        | NotifyError::Deferred(_, msg)
        | NotifyError::Message(_, msg) => msg.clone(),
        NotifyError::Rejected(..) => e.to_string(),
    }
}
