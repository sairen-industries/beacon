//! Core domain types shared by every seam.
//!
//! Rationale: these types are the vocabulary the `Metric`, `Store` and
//! `Notifier` traits speak. They live in one dependency-free module so that
//! no seam needs to know about any other seam's implementation.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::diagnosis::Scope;

/// Stable identifier for a target, derived from its configured name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TargetId(pub String);

impl fmt::Display for TargetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Which HTTP statuses count as a successful probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusMatcher {
    /// Any 2xx response.
    Success,
    /// One exact status code.
    Exact(u16),
}

impl StatusMatcher {
    /// True when `status` satisfies this matcher.
    pub fn matches(&self, status: u16) -> bool {
        match self {
            StatusMatcher::Success => (200..300).contains(&status),
            StatusMatcher::Exact(expected) => status == *expected,
        }
    }
}

/// A thing BEACON watches. Plugin-agnostic.
///
/// Rationale: v0's Target was HTTP-shaped, which a DNS or financial metric
/// wants none of. Common scheduling and threshold fields stay here; everything
/// metric-specific lives in `settings`, deserialised by the metric that owns it.
#[derive(Debug, Clone)]
pub struct Target {
    /// Stable id derived from `name`.
    pub id: TargetId,
    /// Human-readable name, used in alerts and logs.
    pub name: String,
    /// What this target points at. Common, so redaction and display are
    /// enforced centrally; a plugin reads a URL through [`Target::url`].
    pub address: Address,
    /// How often to probe.
    pub interval: Duration,
    /// Total deadline for the whole request.
    pub timeout: Duration,
    /// Consecutive downs required to move Up -> Down.
    pub failure_threshold: u32,
    /// Consecutive successes required to move Down -> Up.
    pub recovery_threshold: u32,
    /// Consecutive slow/fast samples required to cross the Up/Degraded line.
    pub degraded_threshold: u32,
    /// Minimum gap between alerts for this target.
    pub alert_cooldown: Duration,
    /// How long after the last notification about an outage BEACON reminds
    /// that this target is still down. `None`: never, the default.
    pub remind_every: Option<Duration>,
    /// Opaque to the core: plugin id -> metric id -> that metric's config.
    pub settings: BTreeMap<String, BTreeMap<String, toml::Value>>,
    /// What the operator says stands behind this target (`[target.scope]`),
    /// read by the cause verifier. Empty when none is configured.
    pub scope: Scope,
}

/// What a target points at: a URL BEACON fetches, a host BEACON reaches,
/// or a heartbeat, a job that reaches BEACON.
///
/// Rationale: a mail server, a database or a router has no web page, and a
/// backup or cron job is not even reachable, so a target is not always a
/// URL. A typed enum (not URLs with invented schemes) makes each kind's
/// shape explicit, and a new kind is a compile error at every site that
/// must decide what to do with it. `Debug` stays derived: a heartbeat's
/// token hides itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    /// A website or HTTP endpoint.
    Url(Url),
    /// A machine by DNS name or IP address, with an optional TCP port.
    Host { host: url::Host, port: Option<u16> },
    /// A job that calls BEACON; `token` is the secret in its ping URL.
    Heartbeat { token: HeartbeatToken },
}

/// A heartbeat target's secret: 22-64 characters of `[A-Za-z0-9_-]`.
/// Never printed: `Debug` shows `HeartbeatToken(…)`.
///
/// Anyone holding the token can report the job as run, so it is kept out
/// of every log, alert and API listing. Only [`HeartbeatToken::as_secret`]
/// yields it, and its few callers are the places that must.
#[derive(Clone, PartialEq, Eq)]
pub struct HeartbeatToken(String);

/// The per-target message for a token that is not the allowed shape.
const HEARTBEAT_TOKEN_SHAPE: &str =
    "heartbeat token must be 22-64 characters of A-Z, a-z, 0-9, - and _";

impl HeartbeatToken {
    /// Validate an operator-written token. The message names the rule,
    /// never the token.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let allowed = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if (22..=64).contains(&raw.len()) && raw.chars().all(allowed) {
            Ok(Self(raw.to_string()))
        } else {
            Err(HEARTBEAT_TOKEN_SHAPE.to_string())
        }
    }

    /// 16 bytes from the OS RNG as unpadded base64url (22 characters).
    /// Err only when the OS RNG fails, with its message.
    pub fn mint() -> Result<Self, String> {
        use base64::Engine;

        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
        Ok(Self(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
        ))
    }

    /// The raw token, for the config writer, the ping lookup and `ping_path`.
    pub fn as_secret(&self) -> &str {
        &self.0
    }

    /// SHA-256 of the token, lowercase hex (64 characters): the store key.
    pub fn hash(&self) -> String {
        use sha2::{Digest, Sha256};

        Sha256::digest(self.0.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// By hand, so a derived `Debug` on a target or address never prints it.
impl fmt::Debug for HeartbeatToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HeartbeatToken(…)")
    }
}

impl Address {
    /// The redacted URL (`redacted_url`), or `host` / `host:port`, IPv6
    /// bracketed when a port follows (`[2001:db8::1]:22`), bare otherwise,
    /// or the literal `heartbeat` (never the token).
    pub fn display(&self) -> String {
        match self {
            Address::Url(url) => redacted_url(url),
            // `url::Host`'s own Display brackets an IPv6 address, which is
            // what a port after it needs.
            Address::Host {
                host,
                port: Some(port),
            } => format!("{host}:{port}"),
            Address::Host {
                host: url::Host::Ipv6(ip),
                port: None,
            } => ip.to_string(),
            Address::Host { host, port: None } => host.to_string(),
            // The token is a secret; the kind is all there is to show.
            Address::Heartbeat { .. } => "heartbeat".to_string(),
        }
    }

    /// "url", "host" or "heartbeat".
    pub fn kind(&self) -> &'static str {
        match self {
            Address::Url(_) => "url",
            Address::Host { .. } => "host",
            Address::Heartbeat { .. } => "heartbeat",
        }
    }
}

impl Target {
    /// The URL, for a URL target.
    pub fn url(&self) -> Option<&Url> {
        match &self.address {
            Address::Url(url) => Some(url),
            Address::Host { .. } => None,
            Address::Heartbeat { .. } => None,
        }
    }

    /// This target's config for one metric, if the operator set any.
    ///
    /// `None` means "use the metric's defaults", never an error — requiring a
    /// settings block per metric would make adding a metric a breaking change
    /// for every existing config.
    pub fn metric_settings(&self, plugin: &str, metric: &str) -> Option<&toml::Value> {
        self.settings.get(plugin)?.get(metric)
    }

    /// This target's per-task probe interval for one metric: the metric's
    /// own `interval` key under `[target.settings.<plugin>.<metric>]` if the
    /// operator set one, else `default` (which callers pass as
    /// `Metric::interval()` — the metric's own documented default cadence).
    ///
    /// C2/C3: this is the one place a metric's cadence is resolved, called
    /// once per target by `MetricFactory` (see
    /// `crates/beacon/src/wiring.rs::metric_factory_for`) and plumbed through
    /// to `scheduler::run_target`'s ticker. Before this existed, nothing
    /// read either `Metric::interval()` or the `interval` key under a
    /// metric's settings table at all — `run_target` ticked every metric at
    /// `target.interval`, the target-wide uptime cadence, regardless of what
    /// a metric declared or an operator configured (see `TlsConfig`'s and
    /// `UptimeConfig`'s own `interval` fields, and their `Metric::interval()`
    /// impls, both previously dead).
    ///
    /// Reads only the `interval` key generically, via `toml::Value`, rather
    /// than requiring each metric's full typed `Config` struct: this
    /// function lives in `beacon-core`, which must not depend on any
    /// concrete plugin's config type, and every metric's `interval` field is
    /// already a `humantime_serde`-encoded string by convention (see
    /// `UptimeConfig::interval`, `TlsConfig::interval`,
    /// `docs/plugin-template`'s `ExampleConfig::interval`), so parsing just
    /// that key is sufficient without knowing the rest of the metric's
    /// schema.
    ///
    /// A malformed or missing `interval` key falls back to `default` rather
    /// than failing the target: this mirrors every metric's own
    /// `config_for`'s malformed-settings-falls-back-to-defaults policy (a
    /// typo in one field must not stop the whole target being probed), and
    /// specifically avoids re-validating the settings table's other fields,
    /// which is each metric's own `config_for`'s job, not this function's.
    pub fn resolve_metric_interval(
        &self,
        plugin: &str,
        metric: &str,
        default: Duration,
    ) -> Duration {
        let Some(value) = self.metric_settings(plugin, metric) else {
            return default;
        };
        let Some(table) = value.as_table() else {
            return default;
        };
        let Some(raw) = table.get("interval").and_then(|v| v.as_str()) else {
            return default;
        };
        match humantime::parse_duration(raw) {
            // A zero interval parses successfully -- it is not a format
            // error `humantime` can reject -- but it is fatal downstream:
            // `tokio::time::interval` panics on a zero period
            // ("period must be non-zero"), and that panic is only caught at
            // the task-spawn boundary, so `Supervisor::apply` would still
            // report the target as `added` while its task silently died.
            // That is exactly the "customer believes they are monitored and
            // are not" failure this module's own doc exists to prevent, and
            // it is reachable from a config file or the GUI with
            // syntactically valid input (`interval = "0s"`), so it is
            // rejected here the same way an unparseable value is: loudly,
            // falling back to the metric's own default.
            Ok(d) if d.is_zero() => {
                tracing::warn!(
                    plugin = %plugin,
                    metric = %metric,
                    value = %raw,
                    "zero interval override in [target.settings] would panic the scheduler; using the metric's default"
                );
                default
            }
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(
                    plugin = %plugin,
                    metric = %metric,
                    value = %raw,
                    error = %e,
                    "invalid interval override in [target.settings]; using the metric's default"
                );
                default
            }
        }
    }
}

/// Why a probe concluded the service is down.
///
/// This is the product surface: *which layer failed* is what makes an alert
/// actionable, so it is a typed enum rather than a string. A metric that
/// reached the site and judged what it found (a certificate near expiry, a
/// security-header score under its floor) reports [`DownReason::Check`], so
/// an alert never describes a transport failure that did not happen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail")]
pub enum DownReason {
    /// Hostname did not resolve.
    Dns,
    /// Connection actively refused.
    ConnectRefused,
    /// TCP connection not established within `connect_timeout`.
    ConnectTimeout,
    /// TLS handshake failed; carries the underlying message.
    Tls(String),
    /// Connected, but the response was too slow: no complete response
    /// within `timeout`, or a first byte later than an operator's
    /// down-level budget (a performance metric's `ttfb_down`).
    ResponseTimeout,
    /// Responded, but the status did not satisfy `expect_status`. A metric
    /// judging the response's content reports [`DownReason::Check`] instead.
    BadStatus(u16),
    /// Responded with an acceptable status but unexpected body.
    BodyMismatch,
    /// Resolved, but to an address outside the operator's expected set;
    /// carries both sets.
    DnsMismatch(String),
    /// A measured check failed; carries the sentence saying which (for
    /// example "certificate expires in 3 days"), displayed unchanged.
    Check(String),
}

impl fmt::Display for DownReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DownReason::Dns => write!(f, "dns resolution failed"),
            DownReason::ConnectRefused => write!(f, "connection refused"),
            DownReason::ConnectTimeout => write!(f, "connection timed out"),
            DownReason::Tls(msg) => write!(f, "tls handshake failed: {msg}"),
            DownReason::ResponseTimeout => write!(f, "response timed out"),
            DownReason::BadStatus(status) => write!(f, "unexpected status {status}"),
            DownReason::BodyMismatch => write!(f, "unexpected response body"),
            DownReason::DnsMismatch(msg) => write!(f, "dns answer mismatch: {msg}"),
            DownReason::Check(msg) => write!(f, "{msg}"),
        }
    }
}

/// What a single probe observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Responded acceptably and quickly.
    Up { status: u16 },
    /// Measured and acceptable, but past a warning line (slower than
    /// `degraded_above`, a certificate close to expiry, a disk nearly full).
    /// `reason` says which line, in words, when the metric can say it;
    /// it is stored and shown like a Down reason's text.
    Degraded { status: u16, reason: Option<String> },
    /// Did not respond acceptably.
    Down { reason: DownReason },
    /// BEACON could not take the measurement. Says nothing about the target.
    Unmeasured { reason: String },
    /// This metric had nothing to measure: the site gave no response. The
    /// outage belongs to the metric that measures reachability, not this one.
    Skipped { reason: String },
}

impl Outcome {
    /// True for `Up` and `Degraded`: a measured, acceptable response.
    ///
    /// `Degraded` counts as a success so that a slow-but-recovering service can
    /// still leave `Down`; otherwise a permanently slow site stays alarmed.
    /// `Unmeasured` is not a success: it says nothing about the target. Nor
    /// is `Skipped`: there was no response to judge.
    pub fn is_success(&self) -> bool {
        matches!(self, Outcome::Up { .. } | Outcome::Degraded { .. })
    }

    /// True only for `Down`.
    pub fn is_down(&self) -> bool {
        matches!(self, Outcome::Down { .. })
    }

    /// Stable lowercase tag used as the stored `outcome` column value.
    pub fn tag(&self) -> &'static str {
        match self {
            Outcome::Up { .. } => "up",
            Outcome::Degraded { .. } => "degraded",
            Outcome::Down { .. } => "down",
            Outcome::Unmeasured { .. } => "unmeasured",
            Outcome::Skipped { .. } => "skipped",
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.tag())
    }
}

/// One completed measurement.
#[derive(Debug, Clone)]
pub struct ProbeResult {
    /// Which target, plugin and metric this measured.
    pub key: TargetKey,
    /// When the probe completed.
    pub at: DateTime<Utc>,
    /// What was observed.
    pub outcome: Outcome,
    /// Round-trip latency, absent when the request never completed.
    pub latency: Option<Duration>,
    /// Named numeric measurements, e.g. `[("days_remaining", 11.0)]`.
    ///
    /// Feeds both the UI (so a metric view shows "11 days", not just
    /// "degraded") and the intelligence layer, which needs real numbers.
    pub samples: Vec<(String, f64)>,
}

/// The confirmed state of a target, after threshold logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthState {
    /// No confirmed observation yet.
    Unknown,
    Up,
    Degraded,
    Down,
}

impl HealthState {
    /// Stable lowercase tag used as the stored `state` column value.
    pub fn tag(&self) -> &'static str {
        match self {
            HealthState::Unknown => "unknown",
            HealthState::Up => "up",
            HealthState::Degraded => "degraded",
            HealthState::Down => "down",
        }
    }

    /// Parse a stored tag back into a state.
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "unknown" => Some(HealthState::Unknown),
            "up" => Some(HealthState::Up),
            "degraded" => Some(HealthState::Degraded),
            "down" => Some(HealthState::Down),
            _ => None,
        }
    }
}

impl fmt::Display for HealthState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.tag())
    }
}

/// One recorded fact about a key's health or BEACON's ability to measure
/// it. A fact, not an alert: recorded whatever silences or delivery do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedChange {
    /// A confirmed health change. `reason` is set only when `to` is Down.
    State {
        from: HealthState,
        to: HealthState,
        reason: Option<DownReason>,
        at: DateTime<Utc>,
    },
    /// A BEACON fault opened: BEACON could not measure the key.
    FaultOpened { reason: String, at: DateTime<Utc> },
    /// The open BEACON fault resolved.
    FaultResolved { at: DateTime<Utc> },
}

impl RecordedChange {
    /// When the change happened.
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            RecordedChange::State { at, .. }
            | RecordedChange::FaultOpened { at, .. }
            | RecordedChange::FaultResolved { at } => *at,
        }
    }
}

/// Persisted per-target state machine data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetState {
    pub state: HealthState,
    /// When the target entered `state`.
    pub since: DateTime<Utc>,
    /// Consecutive `Down` outcomes. Reset to 0 by any success.
    pub consecutive_failures: u32,
    /// Consecutive successful outcomes. Reset to 0 by any `Down`.
    pub consecutive_successes: u32,
    /// Consecutive samples on the far side of the Up/Degraded latency line.
    pub consecutive_latency_samples: u32,
    /// When a Down alarm or a recovery from Down was last delivered for this
    /// check. A degraded or improved notice does not move it.
    pub last_alert_at: Option<DateTime<Utc>>,
    /// When an alarm was last *attempted*, whether or not delivery succeeded.
    ///
    /// Distinct from `last_alert_at`, which records only successful delivery:
    /// a Down alarm that reached no notifier is retried on the next probe,
    /// then at a growing gap capped at the cooldown, rather than on every
    /// probe.
    pub last_alarm_attempt_at: Option<DateTime<Utc>>,
    /// Unmeasured probes in a row. Reset by any measured outcome.
    pub consecutive_unmeasured: u32,
    /// When the current BEACON fault opened; `None` while no fault is open.
    pub fault_since: Option<DateTime<Utc>>,
    /// When a fault opening alert was last delivered. Resolutions never set
    /// it.
    pub last_fault_alert_at: Option<DateTime<Utc>>,
    /// When a fault opening alert was last attempted, delivered or not.
    /// Resolutions never set it.
    pub last_fault_attempt_at: Option<DateTime<Utc>>,
    /// When the current run of consecutive `Down` outcomes, or of consecutive
    /// successes, began: set when either counter goes from 0 to 1.
    /// Unmeasured and skipped probes leave it alone.
    pub streak_since: Option<DateTime<Utc>>,
    /// When the last confirmed outage began: its first failed probe, not its
    /// confirmation. Kept through the recovery so the alert can read it.
    pub outage_since: Option<DateTime<Utc>>,
    /// When a reminder about this check was last delivered. A time before
    /// `since` belongs to an earlier outage.
    pub last_reminder_at: Option<DateTime<Utc>>,
    /// When a reminder was last attempted, delivered or not. Paces the
    /// retry of one that failed, as `last_alarm_attempt_at` does for an
    /// alarm.
    pub last_reminder_attempt_at: Option<DateTime<Utc>>,
    /// The recovery this check still owes its notifiers, if any.
    pub owed_recovery: Option<OwedRecovery>,
}

/// A recovery from Down that no notifier accepted and that is still to be
/// delivered. It counts only while the check is not Down and
/// `TargetState::outage_since` is still `down_since`: a new outage voids
/// it without anything being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwedRecovery {
    /// When the recovery was confirmed: the `at` its message carries.
    pub at: DateTime<Utc>,
    /// The first failed probe of the outage it ended.
    pub down_since: DateTime<Utc>,
    /// The first good probe of the run that recovered it.
    pub ended_at: DateTime<Utc>,
    /// When delivery was last attempted. Equal to `at` after the first.
    pub last_attempt_at: DateTime<Utc>,
}

impl TargetState {
    /// Initial state for a target BEACON has never probed.
    pub fn unknown(at: DateTime<Utc>) -> Self {
        Self {
            state: HealthState::Unknown,
            since: at,
            consecutive_failures: 0,
            consecutive_successes: 0,
            consecutive_latency_samples: 0,
            last_alert_at: None,
            last_alarm_attempt_at: None,
            consecutive_unmeasured: 0,
            fault_since: None,
            last_fault_alert_at: None,
            last_fault_attempt_at: None,
            streak_since: None,
            outage_since: None,
            last_reminder_at: None,
            last_reminder_attempt_at: None,
            owed_recovery: None,
        }
    }
}

/// A target's URL reduced to what is safe to display: scheme, host, port and path.
///
/// Userinfo, query and fragment are all removed. Credentials appear in URLs in
/// more than one place — `user:pass@host` is the obvious one, but `?api_key=`
/// and `?token=` are the common shape for health endpoints, and this value is
/// sent to third-party webhooks as well as rendered in the dashboard. The host
/// and path are enough to identify which target an alert is about.
pub fn redacted_url(url: &Url) -> String {
    let mut sanitised = url.clone();
    if sanitised.set_username("").is_err() || sanitised.set_password(None).is_err() {
        return format!("{}://{}", url.scheme(), url.host_str().unwrap_or("unknown"));
    }
    sanitised.set_query(None);
    sanitised.set_fragment(None);
    sanitised.to_string()
}

/// How loud an advisory signal is. Never a health verdict.
///
/// Ordered quietest first, so an episode keeps the worst severity it saw
/// with `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

impl Severity {
    /// Stable lowercase tag used as the stored `severity` column value.
    pub fn tag(&self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
    }
}

/// An advisory observation from an analyst.
///
/// Deliberately carries no `HealthState` and no `Outcome`: a signal informs,
/// it never decides. See `plugin::Analyst`.
#[derive(Debug, Clone, PartialEq)]
pub struct Signal {
    pub analyst_id: String,
    pub severity: Severity,
    /// One line, shown in the plugin UI.
    pub summary: String,
    /// Optional longer explanation.
    pub detail: Option<String>,
}

/// What one analyst is doing for one target, as an operator reads it.
///
/// An empty signals list looks the same whether an analyst is learning,
/// broken or simply has nothing to say; this tells them apart. Advisory
/// like everything an analyst produces: never a health verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum AnalystStatus {
    /// Still warming up: it has learned from `seen` of the `needed`
    /// samples before it will speak.
    Learning { seen: u64, needed: u64 },
    /// Warmed up and observing.
    Ready,
    /// The target's metrics do not emit every input it declares.
    NotApplicable { missing: Vec<String> },
    /// A call panicked or hung, so it no longer runs; `reason` says which.
    Disabled { reason: String },
}

/// Identifies one state machine: a target, watched by one metric of one plugin.
///
/// Composite because several metrics watch the same target. Sharing one key
/// would let them overwrite each other's verdicts and flap each other.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TargetKey {
    pub target: TargetId,
    pub plugin: String,
    pub metric: String,
}

impl TargetKey {
    pub fn new(target: TargetId, plugin: impl Into<String>, metric: impl Into<String>) -> Self {
        Self {
            target,
            plugin: plugin.into(),
            metric: metric.into(),
        }
    }
}

impl fmt::Display for TargetKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}/{}", self.target, self.plugin, self.metric)
    }
}

/// `d` before `at`, saturating at the earliest time chrono holds: a
/// window longer than the calendar reaches back to its first representable
/// time rather than overflowing. The one helper for "how far back to read"
/// across the diagnosis host, the cause rules, the incidents API and the
/// scheduler.
pub fn before(at: DateTime<Utc>, d: Duration) -> DateTime<Utc> {
    chrono::Duration::from_std(d)
        .ok()
        .and_then(|d| at.checked_sub_signed(d))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn outcome_display_is_stable_for_storage() {
        assert_eq!(Outcome::Up { status: 200 }.to_string(), "up");
        assert_eq!(
            Outcome::Degraded {
                status: 200,
                reason: None
            }
            .to_string(),
            "degraded"
        );
        assert_eq!(
            Outcome::Down {
                reason: DownReason::Dns
            }
            .to_string(),
            "down"
        );
    }

    #[test]
    fn a_dns_mismatch_reads_as_prose() {
        assert_eq!(
            DownReason::DnsMismatch("resolved a, expected b".into()).to_string(),
            "dns answer mismatch: resolved a, expected b"
        );
    }

    #[test]
    fn down_reason_round_trips_through_json() {
        let reason = DownReason::BadStatus(503);
        let encoded = serde_json::to_string(&reason).unwrap();
        let decoded: DownReason = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, DownReason::BadStatus(503));
    }

    #[test]
    fn degraded_counts_as_success_not_failure() {
        assert!(Outcome::Degraded {
            status: 200,
            reason: None
        }
        .is_success());
        assert!(!Outcome::Degraded {
            status: 200,
            reason: None
        }
        .is_down());
        assert!(Outcome::Up { status: 200 }.is_success());
        assert!(Outcome::Down {
            reason: DownReason::Dns
        }
        .is_down());
    }

    #[test]
    fn unmeasured_is_neither_a_success_nor_a_failure() {
        let outcome = Outcome::Unmeasured { reason: "x".into() };
        assert!(
            !outcome.is_success(),
            "an unmeasured probe must not count toward recovery"
        );
        assert!(
            !outcome.is_down(),
            "an unmeasured probe must not count toward an outage"
        );
        assert_eq!(outcome.tag(), "unmeasured");
    }

    #[test]
    fn skipped_is_neither_a_success_nor_a_failure() {
        let outcome = Outcome::Skipped { reason: "x".into() };
        assert!(!outcome.is_success());
        assert!(!outcome.is_down());
        assert_eq!(outcome.tag(), "skipped");
    }

    /// A minimal capturing `tracing::Subscriber`, global-once with a
    /// thread-local buffer -- see `crates/core/tests/config_rejects_malformed_input.rs`'s
    /// identical helper for why this shape (not per-test
    /// `tracing::subscriber::with_default`) is required to be reliable
    /// under cargo's parallel-by-default test threads: `tracing`'s callsite
    /// interest cache is process-global, and other tests in this module
    /// call `resolve_metric_interval` without installing any subscriber.
    struct MessageVisitor(String);

    impl tracing::field::Visit for MessageVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0 = format!("{value:?}");
            }
        }
    }

    thread_local! {
        static CAPTURED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    struct CapturingSubscriber;

    impl tracing::Subscriber for CapturingSubscriber {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = MessageVisitor(String::new());
            event.record(&mut visitor);
            CAPTURED.with(|c| c.borrow_mut().push(visitor.0));
        }
        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    fn capture_warnings<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            tracing::subscriber::set_global_default(CapturingSubscriber)
                .expect("no other global default subscriber must be set in this test binary");
        });
        CAPTURED.with(|c| c.borrow_mut().clear());
        let result = f();
        let messages = CAPTURED.with(|c| c.borrow().clone());
        (result, messages)
    }

    fn target_with_interval_override(raw: &str) -> Target {
        let mut target = crate::testing::sample_target();
        let mut metric_settings = BTreeMap::new();
        metric_settings.insert(
            "uptime".to_string(),
            toml::Value::try_from(BTreeMap::from([("interval".to_string(), raw.to_string())]))
                .unwrap(),
        );
        target
            .settings
            .insert("web-vitals".to_string(), metric_settings);
        target
    }

    /// C2/C3 follow-up (coordinator re-review): `"0s"` parses successfully
    /// via `humantime::parse_duration` -- it is not a format error -- but a
    /// zero `Duration` reaching `tokio::time::interval` downstream in
    /// `scheduler::run_target` panics ("period must be non-zero"). That
    /// panic is caught at the task-spawn boundary, so the daemon survives,
    /// but `Supervisor::apply` had already reported the target `added` by
    /// then, so the operator is told a target is monitored while that
    /// metric's task is actually dead -- precisely the failure
    /// `crate::supervisor`'s own module doc exists to prevent, and it is
    /// reachable with syntactically valid config or GUI input. This proves
    /// `resolve_metric_interval` rejects it the same way an unparseable
    /// value is already rejected: falls back to `default`, and warns.
    #[test]
    fn a_zero_interval_override_falls_back_to_the_default_and_warns() {
        let target = target_with_interval_override("0s");
        let default = Duration::from_secs(30);

        let (resolved, messages) =
            capture_warnings(|| target.resolve_metric_interval("web-vitals", "uptime", default));

        assert_eq!(
            resolved, default,
            "a zero interval override must fall back to the metric's default, not resolve to zero \
             (which would panic tokio::time::interval downstream)"
        );
        assert!(
            messages.iter().any(|m| m.contains("zero")),
            "a zero interval override must warn, naming the problem; captured messages: {messages:?}"
        );
    }

    /// A non-zero override must still resolve to itself, not the default --
    /// the regression guard against an overly broad zero-check that
    /// accidentally rejects everything.
    #[test]
    fn a_non_zero_interval_override_still_resolves_to_itself() {
        let target = target_with_interval_override("5m");
        let default = Duration::from_secs(30);

        let resolved = target.resolve_metric_interval("web-vitals", "uptime", default);

        assert_eq!(resolved, Duration::from_secs(300));
    }

    fn host(host: url::Host, port: Option<u16>) -> Address {
        Address::Host { host, port }
    }

    #[test]
    fn address_display_for_each_form() {
        let url = Address::Url(
            "https://svc:hunter2@shop.example.com/health?key=abc"
                .parse()
                .unwrap(),
        );
        assert_eq!(url.display(), "https://shop.example.com/health");
        let name = || url::Host::Domain("db.internal".to_string());
        assert_eq!(host(name(), None).display(), "db.internal");
        assert_eq!(host(name(), Some(5432)).display(), "db.internal:5432");
        let v4 = url::Host::Ipv4("10.0.0.5".parse().unwrap());
        assert_eq!(host(v4.clone(), Some(22)).display(), "10.0.0.5:22");
        assert_eq!(host(v4, None).display(), "10.0.0.5");
    }

    #[test]
    fn ipv6_hosts_display_bracketed_with_a_port() {
        let v6 = || url::Host::Ipv6("2001:db8::1".parse().unwrap());
        assert_eq!(host(v6(), Some(22)).display(), "[2001:db8::1]:22");
        assert_eq!(host(v6(), None).display(), "2001:db8::1");
    }

    #[test]
    fn address_kind_names_each_form() {
        let url = Address::Url("https://shop.example.com/".parse().unwrap());
        assert_eq!(url.kind(), "url");
        let name = url::Host::Domain("db.internal".to_string());
        assert_eq!(host(name, Some(5432)).kind(), "host");
    }

    #[test]
    fn url_is_some_only_for_url_targets() {
        let mut target = crate::testing::sample_target();
        let url: Url = "https://example.com/health".parse().unwrap();
        target.address = Address::Url(url.clone());
        assert_eq!(target.url(), Some(&url));
        target.address = host(url::Host::Domain("db.internal".to_string()), Some(5432));
        assert_eq!(target.url(), None);
    }

    fn heartbeat_target(token: &HeartbeatToken) -> Target {
        let mut target = crate::testing::sample_target();
        target.address = Address::Heartbeat {
            token: token.clone(),
        };
        target
    }

    const TOKEN_MESSAGE: &str =
        "heartbeat token must be 22-64 characters of A-Z, a-z, 0-9, - and _";

    #[test]
    fn heartbeat_tokens_parse_only_the_allowed_shape() {
        let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        assert_eq!(alphabet.len(), 64);
        for ok in [
            "a".repeat(22),
            alphabet[..22].to_string(),
            alphabet.to_string(),
        ] {
            let token = HeartbeatToken::parse(&ok);
            assert_eq!(token.map(|t| t.as_secret().to_string()), Ok(ok));
        }
        let bad = [
            "a".repeat(21),
            "a".repeat(65),
            String::new(),
            format!("{}+", "a".repeat(21)),
            format!("{}/", "a".repeat(21)),
            format!("{}=", "a".repeat(21)),
            format!("{} ", "a".repeat(21)),
            format!("{}é", "a".repeat(21)),
        ];
        for raw in bad {
            assert_eq!(
                HeartbeatToken::parse(&raw).map(|t| t.as_secret().to_string()),
                Err(TOKEN_MESSAGE.to_string()),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn minted_tokens_are_22_url_safe_characters_and_differ() {
        let a = HeartbeatToken::mint().unwrap();
        let b = HeartbeatToken::mint().unwrap();
        assert_ne!(a, b);
        for token in [a, b] {
            assert_eq!(token.as_secret().len(), 22);
            assert_eq!(HeartbeatToken::parse(token.as_secret()), Ok(token.clone()));
        }
    }

    #[test]
    fn a_token_never_prints() {
        let token = HeartbeatToken::parse(&"s3cretTokenValue_-abcd".repeat(2)).unwrap();
        let target = heartbeat_target(&token);
        let printed = format!("{target:?}");
        assert!(!printed.contains(token.as_secret()), "{printed}");
        assert!(printed.contains("HeartbeatToken(…)"), "{printed}");
        assert_eq!(format!("{token:?}"), "HeartbeatToken(…)");
    }

    #[test]
    fn the_token_hash_is_sha256_hex() {
        let token = HeartbeatToken::parse(&"a".repeat(22)).unwrap();
        // printf %s aaaaaaaaaaaaaaaaaaaaaa | shasum -a 256
        assert_eq!(
            token.hash(),
            "ec7c494df6d2a7ea36668d656e6b8979e33641bfea378c15038af3964db057a3"
        );
    }

    #[test]
    fn heartbeat_display_and_kind() {
        let token = HeartbeatToken::parse(&"a".repeat(22)).unwrap();
        let target = heartbeat_target(&token);
        assert_eq!(target.address.display(), "heartbeat");
        assert_eq!(target.address.kind(), "heartbeat");
        assert_eq!(target.url(), None);
    }
}
