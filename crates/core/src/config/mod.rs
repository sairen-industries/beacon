//! Configuration loading.
//!
//! Rationale: every field is optional in TOML via `#[serde(default)]`, so a
//! partial file always parses — but a *malformed* file is fatal. One bad target
//! is skipped and reported; only zero surviving targets is fatal.
//!
//! A key no struct reads is not refused (a typo must not stop BEACON starting
//! or a dashboard save), but `load` lists it on `Config::unknown_keys` for the
//! daemon to warn about at start and on every reload. The keys each table
//! reads are a `KEYS` constant beside its struct, pinned to the fields by a
//! unit test; the tables whose keys a plugin, `[target.scope]` or an
//! evidence source checks are not walked.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use lettre::message::Mailbox;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;
use url::Url;

use crate::diagnosis::{Scope, ScopeItem};
use crate::domain::{Address, HeartbeatToken, Target, TargetId};

/// Config loading and validation failures.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// The config file could not be read from disk.
    #[error("could not read config at {0}: {1}")]
    Read(PathBuf, String),

    /// The config file was read but did not parse as valid TOML.
    #[error("could not parse config at {0}: {1}")]
    Parse(PathBuf, String),

    /// A single `[[target]]` entry failed validation.
    #[error("target '{0}' is invalid: {1}")]
    Target(String, String),

    /// The file parsed, but no target survived validation.
    #[error("no valid targets configured")]
    NoTargets,

    /// The config file changed on disk since it was read.
    #[error("config at {0} changed on disk since it was read; reload and retry")]
    StaleFile(PathBuf),

    /// The config file could not be written to disk.
    #[error("could not write config at {0}: {1}")]
    Write(PathBuf, String),

    /// No target with this name was found.
    #[error("no target named '{0}'")]
    UnknownTarget(String),
}

/// Default probe interval when neither the target nor `[defaults]` sets one.
fn default_interval() -> Duration {
    Duration::from_secs(30)
}
/// Default total request timeout.
fn default_timeout() -> Duration {
    Duration::from_secs(10)
}
/// Default TCP connect timeout.
fn default_connect_timeout() -> Duration {
    Duration::from_secs(5)
}
/// Default consecutive failures required to mark a target down.
fn default_failure_threshold() -> u32 {
    3
}
/// Default consecutive successes required to mark a target recovered.
fn default_recovery_threshold() -> u32 {
    2
}
/// Default consecutive slow/fast samples required to cross the degraded line.
fn default_degraded_threshold() -> u32 {
    2
}
/// Default minimum gap between alerts for a target.
fn default_alert_cooldown() -> Duration {
    Duration::from_secs(900)
}
/// Default path to the SQLite store.
fn default_db_path() -> PathBuf {
    PathBuf::from("/var/lib/beacon/beacon.db")
}
/// Default how long probe history and signals are retained before `prune`
/// removes them. 90 days: long enough to eyeball a quarter's worth of trend,
/// short enough that five metrics per target does not grow the database
/// without bound on a self-hosted box nobody is watching disk usage on. Well
/// above `MIN_RETENTION`, the shortest value `Config::load` accepts.
fn default_retention() -> Duration {
    Duration::from_secs(90 * 86_400)
}

/// The shortest `[store] retention` the loader accepts.
///
/// Rationale: a unit typo (`"90m"` for `"90d"`) or a `"0s"` meant as "keep
/// forever" would have the hourly prune delete the history the 24-hour
/// views read, within the hour and beyond undoing. Refusing it costs one
/// clear line at start.
pub const MIN_RETENTION: Duration = Duration::from_secs(86_400);

/// Where probe history is stored.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct StoreSection {
    /// Filesystem path to the SQLite database file.
    pub path: PathBuf,
    /// How long to keep `probe_results` and `signals` rows before pruning.
    ///
    /// Read by the hourly prune timer in `crates/beacon/src/main.rs`, which
    /// also hands it to the API as `AppState::retention` so reports count
    /// pruned time as unmeasured. `Store::prune` takes a `Duration` and has
    /// no opinion about where it came from. `Config::load` refuses a value
    /// under `MIN_RETENTION`, zero included (`StoreSection::check`).
    #[serde(with = "humantime_serde")]
    pub retention: Duration,
}

impl StoreSection {
    /// The keys `[store]` reads.
    pub const KEYS: &'static [&'static str] = &["path", "retention"];

    /// Err with the message to show when `retention` is under
    /// `MIN_RETENTION`: zero would delete all history at every prune, and
    /// anything under a day the history the 24-hour views read.
    pub fn check(&self) -> Result<(), String> {
        if self.retention.is_zero() {
            return Err(
                "[store] retention = \"0s\" would delete all history at every hourly \
                        prune; BEACON has no \"keep forever\" setting, so write how long to \
                        keep, such as \"90d\""
                    .into(),
            );
        }
        if self.retention < MIN_RETENTION {
            return Err(format!(
                "[store] retention = \"{}\" is under one day: the hourly prune would delete \
                 history the 24-hour views read; write at least \"1d\"",
                humantime::format_duration(self.retention)
            ));
        }
        Ok(())
    }
}

impl Default for StoreSection {
    fn default() -> Self {
        Self {
            path: default_db_path(),
            retention: default_retention(),
        }
    }
}

/// Fallbacks for any value a target omits.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct DefaultsSection {
    /// Fallback probe interval.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Fallback total request timeout.
    #[serde(with = "humantime_serde")]
    pub timeout: Duration,
    /// Fallback TCP connect timeout.
    #[serde(with = "humantime_serde")]
    pub connect_timeout: Duration,
    /// Fallback consecutive-failure threshold.
    pub failure_threshold: u32,
    /// Fallback consecutive-recovery threshold.
    pub recovery_threshold: u32,
    /// Fallback consecutive-degraded-sample threshold.
    pub degraded_threshold: u32,
    /// Fallback minimum gap between alerts.
    #[serde(with = "humantime_serde")]
    pub alert_cooldown: Duration,
    /// Fallback reminder interval: how long after the last notification
    /// about an outage BEACON reminds that the target is still down.
    /// Absent or zero: no reminders.
    #[serde(with = "humantime_serde::option")]
    pub remind_every: Option<Duration>,
}

impl DefaultsSection {
    /// The keys `[defaults]` reads. `connect_timeout` is read (and warned
    /// about as having no effect) and a settings save writes it, so it is
    /// known.
    pub const KEYS: &'static [&'static str] = &[
        "interval",
        "timeout",
        "connect_timeout",
        "failure_threshold",
        "recovery_threshold",
        "degraded_threshold",
        "alert_cooldown",
        "remind_every",
    ];
}

impl Default for DefaultsSection {
    fn default() -> Self {
        Self {
            interval: default_interval(),
            timeout: default_timeout(),
            connect_timeout: default_connect_timeout(),
            failure_threshold: default_failure_threshold(),
            recovery_threshold: default_recovery_threshold(),
            degraded_threshold: default_degraded_threshold(),
            alert_cooldown: default_alert_cooldown(),
            remind_every: None,
        }
    }
}

/// One `[[target]]` entry.
#[derive(Debug, Clone, Deserialize)]
pub struct TargetSection {
    /// Human-readable name, used in alerts and logs.
    pub name: String,
    /// Kept as a string so one malformed URL is a skippable target error
    /// rather than a whole-file parse failure. Exactly one of `url`,
    /// `host` and `heartbeat` is set.
    #[serde(default)]
    pub url: Option<String>,
    /// A machine by DNS name, IPv4, or IPv6 bare or bracketed. A string for
    /// the same reason as `url`.
    #[serde(default)]
    pub host: Option<String>,
    /// The TCP port a `host` target is checked on. Only beside `host`.
    #[serde(default)]
    pub port: Option<u16>,
    /// A heartbeat target's secret token: the job calls
    /// `/ping/<token>`. A string for the same reason as `url`.
    #[serde(default)]
    pub heartbeat: Option<String>,
    /// Per-target probe interval override.
    #[serde(default, with = "humantime_serde::option")]
    pub interval: Option<Duration>,
    /// Per-target total request timeout override.
    #[serde(default, with = "humantime_serde::option")]
    pub timeout: Option<Duration>,
    /// Per-target TCP connect timeout override.
    #[serde(default, with = "humantime_serde::option")]
    pub connect_timeout: Option<Duration>,
    /// Latency above which a successful response counts as degraded.
    #[serde(default, with = "humantime_serde::option")]
    pub degraded_above: Option<Duration>,
    /// Exact status code expected; any 2xx counts as success when omitted.
    #[serde(default)]
    pub expect_status: Option<u16>,
    /// Per-target consecutive-failure threshold override.
    #[serde(default)]
    pub failure_threshold: Option<u32>,
    /// Per-target consecutive-recovery threshold override.
    #[serde(default)]
    pub recovery_threshold: Option<u32>,
    /// Per-target consecutive-degraded-sample threshold override.
    #[serde(default)]
    pub degraded_threshold: Option<u32>,
    /// Per-target minimum gap between alerts override.
    #[serde(default, with = "humantime_serde::option")]
    pub alert_cooldown: Option<Duration>,
    /// Per-target reminder interval override. Zero switches reminders off
    /// for this target.
    #[serde(default, with = "humantime_serde::option")]
    pub remind_every: Option<Duration>,
    /// plugin id -> metric id -> that metric's raw config.
    #[serde(default)]
    pub settings: BTreeMap<String, BTreeMap<String, toml::Value>>,
    /// `[target.scope]`: what stands behind the target, for the cause
    /// verifier. `None` when the target names nothing.
    #[serde(default)]
    pub scope: Option<ScopeSection>,
}

impl TargetSection {
    /// The keys a `[[target]]` reads. `settings` and `scope` are tables
    /// whose own keys are checked elsewhere: by each plugin, and by
    /// `ScopeSection`'s refusal of unknown keys.
    pub const KEYS: &'static [&'static str] = &[
        "name",
        "url",
        "host",
        "port",
        "heartbeat",
        "interval",
        "timeout",
        "connect_timeout",
        "degraded_above",
        "expect_status",
        "failure_threshold",
        "recovery_threshold",
        "degraded_threshold",
        "alert_cooldown",
        "remind_every",
        "settings",
        "scope",
    ];
}

/// One target's `[target.scope]` table, as written.
///
/// Rationale: the operator says what stands behind a target; BEACON never
/// infers it. Unknown keys are refused so a misspelt `unit = [...]` cannot
/// silently leave a target unscoped (and every incident `unknown`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScopeSection {
    /// A Proxmox guest, `<node>/<ct|vm>/<vmid>`: "pve1/ct/101".
    pub guest: Option<String>,
    /// A Proxmox hypervisor node name, such as "pve1".
    pub node: Option<String>,
    /// The name of the host target whose exporter carries `units` and
    /// `containers`. Whether it names a host target is checked at wiring.
    pub exporter: Option<String>,
    /// systemd units on that host.
    pub units: Vec<String>,
    /// Docker containers on that host.
    pub containers: Vec<String>,
}

impl ScopeSection {
    /// Every name trimmed, blank ones dropped. `None` when that leaves
    /// nothing: a scope that names nothing is no scope.
    ///
    /// This is how a scope sent to the API is read before it is checked or
    /// written. A hand-written table is loaded as it stands.
    pub fn normalized(&self) -> Option<ScopeSection> {
        let name = |raw: &Option<String>| {
            raw.as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
        };
        let names = |raw: &[String]| -> Vec<String> {
            raw.iter()
                .map(|name| name.trim())
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        };
        let scope = ScopeSection {
            guest: name(&self.guest),
            node: name(&self.node),
            exporter: name(&self.exporter),
            units: names(&self.units),
            containers: names(&self.containers),
        };
        (scope != ScopeSection::default()).then_some(scope)
    }
}

/// What a save refuses in a scope that loading accepts: an exporter with
/// nothing listed, or one that names no target in `running`. The message
/// starts with "[target.scope] ", as `scope_from_section`'s do.
///
/// Rationale: loading keeps both (a hand-written `guest` beside a stray
/// `exporter` still works, and a missing exporter target is a start-up
/// warning), but each leaves the target, or part of its scope, unchecked in
/// silence. A save from the API must not write that.
pub fn scope_save_problem(scope: &ScopeSection, running: &[Target]) -> Option<String> {
    let exporter = scope
        .exporter
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())?;
    if scope.units.is_empty() && scope.containers.is_empty() {
        return Some("[target.scope] names an exporter but lists no units or containers".into());
    }
    if !running.iter().any(|t| t.name == exporter) {
        return Some(format!(
            "[target.scope] exporter {exporter:?} is not a running target"
        ));
    }
    None
}

/// A `[target.scope]` table as the scope items it names: the guest, then
/// each unit, then each container. Err says what is wrong, for the caller
/// to report against the target.
///
/// `exporter` becomes the `TargetId` of the target it names. Whether that
/// target exists and is a host target is checked at wiring, where the
/// exporter is looked up.
fn scope_from_section(section: &ScopeSection) -> Result<Scope, String> {
    let mut items = Vec::new();
    if section.guest.is_some() && section.node.is_some() {
        return Err("[target.scope] sets both guest and node; set only one of them".into());
    }
    if let Some(guest) = &section.guest {
        items.push(ScopeItem::parse_guest(guest).map_err(|e| format!("[target.scope] {e}"))?);
    }
    if let Some(node) = &section.node {
        items.push(ScopeItem::parse_node(node).map_err(|e| format!("[target.scope] {e}"))?);
    }
    let lists_some = !section.units.is_empty() || !section.containers.is_empty();
    let exporter = section
        .exporter
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    match exporter {
        None if lists_some => {
            return Err(
                "[target.scope] lists units or containers but names no exporter \
                        (the host target whose exporter reports them)"
                    .into(),
            )
        }
        None => {}
        Some(exporter) => {
            let exporter = TargetId(exporter.to_string());
            for name in &section.units {
                items.push(ScopeItem::Unit {
                    exporter: exporter.clone(),
                    name: name.clone(),
                });
            }
            for name in &section.containers {
                items.push(ScopeItem::Container {
                    exporter: exporter.clone(),
                    name: name.clone(),
                });
            }
        }
    }
    Ok(Scope { items })
}

/// A `host` value as `[[target]]` or the API gives it: a DNS name, IPv4,
/// or IPv6 bare or bracketed. Err names what is wrong.
///
/// The shape checks come before `url::Host::parse` so the commonest
/// mistakes (a port or a scheme written into the host) get a message
/// saying what to write instead, not a parser's "invalid domain character".
pub fn parse_host(raw: &str) -> Result<url::Host, String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(trimmed);
    if inner.is_empty() {
        return Err("host must not be empty".into());
    }
    match inner.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => return Ok(url::Host::Ipv4(ip)),
        Ok(IpAddr::V6(ip)) => return Ok(url::Host::Ipv6(ip)),
        Err(_) => {}
    }
    if inner.contains("://") {
        return Err("host is a name or address, not a url".into());
    }
    if inner.contains('/') || inner.chars().any(char::is_whitespace) {
        return Err("host must not contain / or spaces".into());
    }
    if has_port_suffix(inner) {
        return Err("put the port in port = …, not in host".into());
    }
    url::Host::parse(inner).map_err(|e| format!("invalid host: {e}"))
}

/// `name:digits` (one colon, so not a bare IPv6 address) or
/// `[ipv6]:digits`.
fn has_port_suffix(host: &str) -> bool {
    let Some((before, port)) = host.rsplit_once(':') else {
        return false;
    };
    let digits = !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
    let bracketed = before.starts_with('[') && before.ends_with(']');
    digits && (!before.contains(':') || bracketed)
}

/// The address a section names, or the per-target error text.
///
/// Exactly one of `url`, `host` and `heartbeat`; `port` only beside
/// `host`, and never 0. A heartbeat's error never echoes its token.
pub fn section_address(section: &TargetSection) -> Result<Address, String> {
    match (&section.url, &section.host, &section.heartbeat) {
        (None, None, None) => Err("set url, host or heartbeat".into()),
        (Some(url), None, None) => {
            if section.port.is_some() {
                return Err("port applies to a host; a url carries its own port".into());
            }
            Url::parse(url)
                .map(Address::Url)
                .map_err(|e| format!("invalid url: {e}"))
        }
        (None, Some(host), None) => {
            if section.port == Some(0) {
                return Err("port must be 1-65535".into());
            }
            Ok(Address::Host {
                host: parse_host(host)?,
                port: section.port,
            })
        }
        (None, None, Some(token)) => {
            if section.port.is_some() {
                return Err("port applies to a host".into());
            }
            HeartbeatToken::parse(token).map(|token| Address::Heartbeat { token })
        }
        _ => Err("set only one of url, host and heartbeat".into()),
    }
}

/// One `[[notifier.webhook]]` entry.
#[derive(Debug, Clone, Deserialize)]
pub struct WebhookSection {
    /// Webhook endpoint URL, kept as a string for the same reason as
    /// `TargetSection::url`.
    pub url: String,
    /// Send this webhook follow-ups (the `follow_up` kind) as well as
    /// alerts. Off unless set: a receiver that does not know the kind may
    /// treat it as a new alert. Only `beacon.toml` sets it; a settings save
    /// leaves it as written.
    #[serde(default)]
    pub follow_ups: bool,
}

impl WebhookSection {
    /// The keys a `[[notifier.webhook]]` reads.
    pub const KEYS: &'static [&'static str] = &["url", "follow_ups"];
}

/// How the email notifier secures its SMTP connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    /// Plain connection upgraded with STARTTLS before anything is sent.
    #[default]
    Starttls,
    /// TLS from the first byte (implicit TLS, "SMTPS").
    Tls,
    /// No encryption. Named `Plaintext` so it never reads as `Option::None`.
    #[serde(rename = "none")]
    Plaintext,
}

impl Security {
    /// 587, 465, 25.
    pub fn default_port(self) -> u16 {
        match self {
            Self::Starttls => 587,
            Self::Tls => 465,
            Self::Plaintext => 25,
        }
    }

    /// "starttls", "tls", "none".
    pub fn tag(self) -> &'static str {
        match self {
            Self::Starttls => "starttls",
            Self::Tls => "tls",
            Self::Plaintext => "none",
        }
    }
}

/// The `[notifier.email]` table.
///
/// `Debug` is written by hand so the password never reaches a log line.
#[derive(Clone, Deserialize)]
pub struct EmailSection {
    /// SMTP server host name.
    pub host: String,
    /// SMTP port; the security's default when omitted.
    #[serde(default)]
    pub port: Option<u16>,
    /// How the connection is secured.
    #[serde(default)]
    pub security: Security,
    /// SMTP username, when the server wants one.
    #[serde(default)]
    pub username: Option<String>,
    /// SMTP password; `BEACON__NOTIFIER__EMAIL__PASSWORD` overrides it.
    #[serde(default)]
    pub password: Option<String>,
    /// The one mailbox alerts come from.
    pub from: String,
    /// Every mailbox alerts go to.
    pub to: Vec<String>,
    /// Send follow-ups by email as well as alerts. Off unless set. Only
    /// `beacon.toml` sets it; a settings save leaves it as written.
    #[serde(default)]
    pub follow_ups: bool,
}

impl EmailSection {
    /// The keys `[notifier.email]` reads.
    pub const KEYS: &'static [&'static str] = &[
        "host",
        "port",
        "security",
        "username",
        "password",
        "from",
        "to",
        "follow_ups",
    ];

    /// `port` or the security's default.
    pub fn port(&self) -> u16 {
        self.port.unwrap_or(self.security.default_port())
    }

    /// Err names the first problem: empty host; `from` or any `to` not a
    /// mailbox (`lettre::message::Mailbox::from_str`); empty `to`; a
    /// username or password with `security = "none"`; a password without a
    /// username.
    ///
    /// No message ever contains the password.
    pub fn validate(&self) -> Result<(), String> {
        if self.host.trim().is_empty() {
            return Err("email host must not be empty".into());
        }
        if let Err(e) = self.from.parse::<Mailbox>() {
            return Err(format!(
                "email from address '{}' is not a valid mailbox: {e}",
                self.from
            ));
        }
        for to in &self.to {
            if let Err(e) = to.parse::<Mailbox>() {
                return Err(format!(
                    "email to address '{to}' is not a valid mailbox: {e}"
                ));
            }
        }
        if self.to.is_empty() {
            return Err("email `to` must list at least one recipient".into());
        }
        if self.security == Security::Plaintext
            && (self.username.is_some() || self.password.is_some())
        {
            return Err(
                "email credentials with security = \"none\" would cross the network in clear \
                 text; use \"starttls\" or \"tls\""
                    .into(),
            );
        }
        if self.password.is_some() && self.username.is_none() {
            return Err("an email password needs a username".into());
        }
        Ok(())
    }
}

impl std::fmt::Debug for EmailSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmailSection")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("from", &self.from)
            .field("to", &self.to)
            .field("follow_ups", &self.follow_ups)
            .finish()
    }
}

/// All configured notifiers.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct NotifierSection {
    /// Configured webhook notifiers.
    pub webhook: Vec<WebhookSection>,
    /// `[notifier.email]`, at most one.
    pub email: Option<EmailSection>,
}

impl NotifierSection {
    /// The keys `[notifier]` reads.
    pub const KEYS: &'static [&'static str] = &["webhook", "email"];
}

/// The keys the top level of beacon.toml reads. `evidence` is a table of
/// tables each evidence source checks itself.
pub const TOP_LEVEL_KEYS: &[&str] = &["store", "defaults", "target", "notifier", "evidence"];

/// A key in beacon.toml that BEACON does not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownKey {
    /// Where it is, as a person would point at it: "the top level",
    /// "[store]", "[defaults]", "[[target]] \"shop\"", "[notifier]",
    /// "[[notifier.webhook]] #1" or "[notifier.email]". A target is
    /// always named: `load` refuses an entry without a `name`.
    pub table: String,
    /// The key as written.
    pub key: String,
}

impl UnknownKey {
    /// `beacon.toml: {table} has an unknown key "{key}"; BEACON does not
    /// read it, so it has no effect (check the spelling)`
    pub fn line(&self) -> String {
        format!(
            "beacon.toml: {} has an unknown key \"{}\"; BEACON does not read it, so it has no \
             effect (check the spelling)",
            self.table, self.key
        )
    }
}

/// One `warn!` per key, with `UnknownKey::line()` as its message.
pub fn log_unknown_keys(keys: &[UnknownKey]) {
    for key in keys {
        warn!("{}", key.line());
    }
}

/// The keys `text` holds that BEACON does not read; empty when `text` is
/// not TOML (`load` has already refused it).
///
/// Walks only the tables whose keys core reads. A target's `settings` and
/// `scope` and everything under `evidence` are known keys whose contents
/// are not walked: their owners check them. A value of the wrong shape (a
/// `store` that is not a table) is skipped, since the parse reports it.
fn unknown_keys(text: &str) -> Vec<UnknownKey> {
    let Ok(doc) = text.parse::<toml::Table>() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut check = |table: &str, keys: &toml::Table, known: &[&str]| {
        let mut unknown: Vec<&String> = keys
            .keys()
            .filter(|key| !known.contains(&key.as_str()))
            .collect();
        unknown.sort();
        found.extend(unknown.into_iter().map(|key| UnknownKey {
            table: table.to_string(),
            key: key.clone(),
        }));
    };

    check("the top level", &doc, TOP_LEVEL_KEYS);
    if let Some(toml::Value::Table(store)) = doc.get("store") {
        check("[store]", store, StoreSection::KEYS);
    }
    if let Some(toml::Value::Table(defaults)) = doc.get("defaults") {
        check("[defaults]", defaults, DefaultsSection::KEYS);
    }
    if let Some(toml::Value::Array(targets)) = doc.get("target") {
        for target in targets {
            if let toml::Value::Table(target) = target {
                let name = target.get("name").and_then(toml::Value::as_str);
                let table = format!("[[target]] \"{}\"", name.unwrap_or_default());
                check(&table, target, TargetSection::KEYS);
            }
        }
    }
    if let Some(toml::Value::Table(notifier)) = doc.get("notifier") {
        check("[notifier]", notifier, NotifierSection::KEYS);
        if let Some(toml::Value::Array(webhooks)) = notifier.get("webhook") {
            for (i, webhook) in webhooks.iter().enumerate() {
                if let toml::Value::Table(webhook) = webhook {
                    let table = format!("[[notifier.webhook]] #{}", i + 1);
                    check(&table, webhook, WebhookSection::KEYS);
                }
            }
        }
        if let Some(toml::Value::Table(email)) = notifier.get("email") {
            check("[notifier.email]", email, EmailSection::KEYS);
        }
    }
    found
}

/// The whole config file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Store configuration.
    pub store: StoreSection,
    /// Fallback values applied to any target that omits them.
    pub defaults: DefaultsSection,
    /// Configured targets.
    pub target: Vec<TargetSection>,
    /// Configured notifiers.
    pub notifier: NotifierSection,
    /// `[evidence.<source>]`: each evidence source's own table, opaque to
    /// core (it knows no source); the wiring reads the ones it knows. No
    /// secret goes here: a source's credential comes from the environment.
    pub evidence: BTreeMap<String, toml::Value>,
    /// Keys the file holds that BEACON does not read, in the order: the
    /// top level, [store], [defaults], each [[target]] in file order,
    /// [notifier], each webhook, [notifier.email]; sorted by key within a
    /// table. Filled by `load`; empty for a `Config` built any other way.
    #[serde(skip)]
    pub unknown_keys: Vec<UnknownKey>,
}

impl Config {
    /// Read and parse the config file at `path`.
    ///
    /// Both a missing file and a malformed one are fatal: this daemon never
    /// falls back to built-in defaults on a config error, because a customer
    /// who believes they are monitored when they are not is the worst
    /// possible failure mode for a self-hosted monitoring product.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let contents = std::fs::read_to_string(path)
            .map_err(|e| ConfigError::Read(path.to_path_buf(), e.to_string()))?;
        let mut config: Config = toml::from_str(&contents)
            .map_err(|e| ConfigError::Parse(path.to_path_buf(), e.to_string()))?;
        config
            .store
            .check()
            .map_err(|message| ConfigError::Parse(path.to_path_buf(), message))?;
        config.unknown_keys = unknown_keys(&contents);
        Ok(config)
    }

    /// Convert sections into domain targets.
    ///
    /// Returns survivors and per-target errors separately: one malformed
    /// entry (an invalid URL or host, a duplicate or empty name, a zero
    /// duration or threshold) must not ground the whole fleet. These are
    /// misconfigurations that would otherwise parse "successfully" and fail
    /// silently in production, so each is validated explicitly rather than
    /// trusted.
    ///
    /// A `[target.scope]` error is the one exception to "errors skip the
    /// target": the error is still returned, but the target survives with an
    /// empty scope, because the scope only feeds advisory diagnosis.
    pub fn into_targets(self) -> (Vec<Target>, Vec<ConfigError>) {
        let d = &self.defaults;
        let mut targets = Vec::new();
        let mut errors = Vec::new();
        let mut seen_names: HashSet<&str> = HashSet::new();
        // Token hash -> the name of the first section that named it. Keyed
        // by the hash, not the token, so the secret is never held twice.
        let mut seen_tokens: HashMap<String, &str> = HashMap::new();

        // C4: `connect_timeout`, `degraded_above` and `expect_status` moved
        // off `Target` into per-metric `[target.settings.web-vitals.uptime]`
        // when uptime/tls became separate metrics (Task 3). `TargetSection`
        // and `DefaultsSection` still deserialise all three -- otherwise an
        // old-shaped config would be a hard parse error rather than a
        // skippable target -- but nothing downstream ever reads them off
        // either struct again. A config written against the old shape
        // (`beacon.example.toml`'s own shape until this fix: `connect_timeout`
        // under `[defaults]`, `degraded_above` under `[[target]]`) parses,
        // writes back unchanged via `ConfigWriter`, and silently no-ops --
        // the operator's `degraded_above = "2s"` never fires and
        // `connect_timeout` silently reverts to `UptimeConfig::default()`'s
        // hardcoded 5s. `TargetSection` has no `deny_unknown_fields` (a
        // config predating a new plugin's settings must still parse), so
        // nothing else warns about this. `[defaults].connect_timeout` is
        // compared against its own default rather than tracked as `Option`,
        // since `DefaultsSection` intentionally has no such tracking for any
        // of its fields (every field there is a plain value, not an
        // `Option`) -- an operator who explicitly sets it to exactly the
        // default value is the one false negative this accepts, in exchange
        // for not changing `DefaultsSection`'s shape just for this warning.
        if d.connect_timeout != default_connect_timeout() {
            warn!(
                "[defaults] sets connect_timeout, which has no effect: this moved to \
                 [target.settings.web-vitals.uptime].connect_timeout per target when uptime \
                 became its own metric (see beacon.example.toml)"
            );
        }

        for section in &self.target {
            if section.connect_timeout.is_some() {
                warn!(
                    target = %section.name,
                    "[[target]] sets connect_timeout, which has no effect: this moved to \
                     [target.settings.web-vitals.uptime].connect_timeout (see beacon.example.toml)"
                );
            }
            if section.degraded_above.is_some() {
                warn!(
                    target = %section.name,
                    "[[target]] sets degraded_above, which has no effect: this moved to \
                     [target.settings.web-vitals.uptime].degraded_above (see beacon.example.toml)"
                );
            }
            if section.expect_status.is_some() {
                warn!(
                    target = %section.name,
                    "[[target]] sets expect_status, which has no effect: this moved to \
                     [target.settings.web-vitals.uptime].expect_status (see beacon.example.toml)"
                );
            }
            // An empty or whitespace-only name makes every alert and log
            // line unidentifiable, and (combined with the duplicate check
            // below) two such targets would collide in the store.
            if section.name.trim().is_empty() {
                errors.push(ConfigError::Target(
                    section.name.clone(),
                    "target name must not be empty".into(),
                ));
                continue;
            }

            // A duplicate name would collide in the store: TargetId derives
            // from the name and target_state keys on it, so two entries
            // would share one row and overwrite each other's state. Keep
            // the first occurrence, report the second.
            if !seen_names.insert(section.name.as_str()) {
                errors.push(ConfigError::Target(
                    section.name.clone(),
                    "duplicate target name; names must be unique".into(),
                ));
                continue;
            }

            let address = match section_address(section) {
                Ok(address) => address,
                Err(message) => {
                    errors.push(ConfigError::Target(section.name.clone(), message));
                    continue;
                }
            };

            // Two targets sharing a token would share one ping URL, so one
            // job's check-ins would keep the other target Up. Keep the
            // first in file order, as for names; the error names that
            // target, never the token.
            if let Address::Heartbeat { token } = &address {
                if let Some(first) = seen_tokens.get(&token.hash()) {
                    errors.push(ConfigError::Target(
                        section.name.clone(),
                        format!("heartbeat token already used by target \"{first}\""),
                    ));
                    continue;
                }
                seen_tokens.insert(token.hash(), section.name.as_str());
            }

            let interval = section.interval.unwrap_or(d.interval);
            let timeout = section.timeout.unwrap_or(d.timeout);
            let failure_threshold = section.failure_threshold.unwrap_or(d.failure_threshold);
            let recovery_threshold = section.recovery_threshold.unwrap_or(d.recovery_threshold);
            let degraded_threshold = section.degraded_threshold.unwrap_or(d.degraded_threshold);
            let alert_cooldown = section.alert_cooldown.unwrap_or(d.alert_cooldown);
            // Zero means no reminders, so a target can opt out of a default.
            let remind_every = section
                .remind_every
                .or(d.remind_every)
                .filter(|every| !every.is_zero());

            // A zero interval makes the scheduler's tick fire continuously,
            // hot-spinning and hammering the endpoint as fast as the runtime
            // allows. A zero timeout is never satisfiable.
            // Note: alert_cooldown is deliberately NOT checked here — zero is
            // a legitimate "alert on every confirmed transition" setting.
            if interval.is_zero() {
                errors.push(ConfigError::Target(
                    section.name.clone(),
                    "interval must be greater than zero".into(),
                ));
                continue;
            }
            if timeout.is_zero() {
                errors.push(ConfigError::Target(
                    section.name.clone(),
                    "timeout must be greater than zero".into(),
                ));
                continue;
            }
            if failure_threshold == 0 || recovery_threshold == 0 || degraded_threshold == 0 {
                errors.push(ConfigError::Target(
                    section.name.clone(),
                    "thresholds must be at least 1".into(),
                ));
                continue;
            }

            // The scope only feeds diagnosis, which is advisory. A mistake
            // in it is reported, naming the target (so the API refuses the
            // save), but the target is still monitored, unscoped: a typo in
            // an advisory table must never become a missed alarm.
            let scope = match section.scope.as_ref().map(scope_from_section).transpose() {
                Ok(scope) => scope.unwrap_or_default(),
                Err(message) => {
                    errors.push(ConfigError::Target(section.name.clone(), message));
                    Scope::default()
                }
            };

            targets.push(Target {
                id: TargetId(section.name.clone()),
                name: section.name.clone(),
                address,
                interval,
                timeout,
                failure_threshold,
                recovery_threshold,
                degraded_threshold,
                alert_cooldown,
                remind_every,
                settings: section.settings.clone(),
                scope,
            });
        }

        (targets, errors)
    }

    /// Apply one `BEACON__SECTION__KEY` override.
    ///
    /// Containers configure through the environment, and customers expect
    /// secrets such as webhook URLs to come from there rather than a baked file.
    pub fn apply_env_override(&mut self, key: &str, value: &str) {
        match key {
            "BEACON__STORE__PATH" => self.store.path = PathBuf::from(value),
            "BEACON__DEFAULTS__INTERVAL" => match humantime::parse_duration(value) {
                Ok(d) => self.defaults.interval = d,
                Err(e) => warn!(
                    key = %key,
                    error = %e,
                    "ignoring BEACON__ override: value is not a duration such as \"30s\" or \"5m\""
                ),
            },
            "BEACON__DEFAULTS__TIMEOUT" => match humantime::parse_duration(value) {
                Ok(d) => self.defaults.timeout = d,
                Err(e) => warn!(
                    key = %key,
                    error = %e,
                    "ignoring BEACON__ override: value is not a duration such as \"30s\" or \"5m\""
                ),
            },
            // The value is a secret: it is never logged, not even on the
            // ignore path.
            "BEACON__NOTIFIER__EMAIL__PASSWORD" => match self.notifier.email.as_mut() {
                Some(email) => email.password = Some(value.to_string()),
                None => warn!(
                    key = %key,
                    "ignoring BEACON__NOTIFIER__EMAIL__PASSWORD: no [notifier.email] is configured"
                ),
            },
            _ => warn!(key = %key, "ignoring unrecognised BEACON__ environment variable"),
        }
    }

    /// Apply every `BEACON__` variable present in the environment.
    pub fn apply_env(&mut self) {
        for (key, value) in std::env::vars() {
            if key.starts_with("BEACON__") {
                self.apply_env_override(&key, &value);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::diagnosis::GuestKind;

    // Each pin destructures with every field named and no `..`, so a new
    // field does not compile here until its key is added to `KEYS`.

    #[test]
    fn store_keys_name_every_field() {
        let StoreSection {
            path: _,
            retention: _,
        } = StoreSection::default();
        assert_eq!(StoreSection::KEYS, ["path", "retention"]);
    }

    #[test]
    fn defaults_keys_name_every_field() {
        let DefaultsSection {
            interval: _,
            timeout: _,
            connect_timeout: _,
            failure_threshold: _,
            recovery_threshold: _,
            degraded_threshold: _,
            alert_cooldown: _,
            remind_every: _,
        } = DefaultsSection::default();
        assert_eq!(
            DefaultsSection::KEYS,
            [
                "interval",
                "timeout",
                "connect_timeout",
                "failure_threshold",
                "recovery_threshold",
                "degraded_threshold",
                "alert_cooldown",
                "remind_every",
            ]
        );
    }

    #[test]
    fn target_keys_name_every_field() {
        let section: TargetSection = toml::from_str("name = \"shop\"").unwrap();
        let TargetSection {
            name: _,
            url: _,
            host: _,
            port: _,
            heartbeat: _,
            interval: _,
            timeout: _,
            connect_timeout: _,
            degraded_above: _,
            expect_status: _,
            failure_threshold: _,
            recovery_threshold: _,
            degraded_threshold: _,
            alert_cooldown: _,
            remind_every: _,
            settings: _,
            scope: _,
        } = section;
        assert_eq!(
            TargetSection::KEYS,
            [
                "name",
                "url",
                "host",
                "port",
                "heartbeat",
                "interval",
                "timeout",
                "connect_timeout",
                "degraded_above",
                "expect_status",
                "failure_threshold",
                "recovery_threshold",
                "degraded_threshold",
                "alert_cooldown",
                "remind_every",
                "settings",
                "scope",
            ]
        );
    }

    #[test]
    fn webhook_keys_name_every_field() {
        let section: WebhookSection = toml::from_str("url = \"https://h.example/\"").unwrap();
        let WebhookSection {
            url: _,
            follow_ups: _,
        } = section;
        assert_eq!(WebhookSection::KEYS, ["url", "follow_ups"]);
    }

    #[test]
    fn email_keys_name_every_field() {
        let section: EmailSection =
            toml::from_str("host = \"h\"\nfrom = \"a@example.com\"\nto = []").unwrap();
        let EmailSection {
            host: _,
            port: _,
            security: _,
            username: _,
            password: _,
            from: _,
            to: _,
            follow_ups: _,
        } = section;
        assert_eq!(
            EmailSection::KEYS,
            [
                "host",
                "port",
                "security",
                "username",
                "password",
                "from",
                "to",
                "follow_ups",
            ]
        );
    }

    #[test]
    fn notifier_keys_name_every_field() {
        let NotifierSection {
            webhook: _,
            email: _,
        } = NotifierSection::default();
        assert_eq!(NotifierSection::KEYS, ["webhook", "email"]);
    }

    /// `unknown_keys` is named in the pattern but is not a key: it is
    /// `#[serde(skip)]`.
    #[test]
    fn top_level_keys_name_every_field() {
        let Config {
            store: _,
            defaults: _,
            target: _,
            notifier: _,
            evidence: _,
            unknown_keys: _,
        } = Config::default();
        assert_eq!(
            TOP_LEVEL_KEYS,
            ["store", "defaults", "target", "notifier", "evidence"]
        );
    }

    #[test]
    fn env_overrides_the_store_path() {
        let mut config = Config::default();
        config.apply_env_override("BEACON__STORE__PATH", "/custom/beacon.db");
        assert_eq!(config.store.path, PathBuf::from("/custom/beacon.db"));
    }

    #[test]
    fn env_overrides_the_default_interval() {
        let mut config = Config::default();
        config.apply_env_override("BEACON__DEFAULTS__INTERVAL", "90s");
        assert_eq!(config.defaults.interval, Duration::from_secs(90));
    }

    #[test]
    fn an_unrecognised_env_key_is_ignored() {
        let mut config = Config::default();
        config.apply_env_override("BEACON__NOPE", "x");
        assert_eq!(config.store.path, default_db_path());
    }

    /// A notifier takes follow-ups only when its section says
    /// `follow_ups = true`; left out, the switch is off.
    #[test]
    fn follow_ups_default_off() {
        let switches = |extra: &str| -> Vec<(String, bool)> {
            let config: Config = toml::from_str(&format!(
                "[[notifier.webhook]]\nurl = \"http://127.0.0.1:9/hook\"\n{extra}\n\
                 [notifier.email]\nhost = \"127.0.0.1\"\nsecurity = \"none\"\n\
                 from = \"beacon@example.com\"\nto = [\"oncall@example.com\"]\n{extra}\n"
            ))
            .unwrap();
            let (built, warnings) = crate::notify::build(&config.notifier);
            assert!(warnings.is_empty(), "{warnings:?}");
            built
                .iter()
                .map(|n| (n.name().to_string(), n.follow_ups()))
                .collect()
        };
        assert_eq!(
            switches(""),
            vec![("webhook".to_string(), false), ("email".to_string(), false)]
        );
        assert_eq!(
            switches("follow_ups = true"),
            vec![("webhook".to_string(), true), ("email".to_string(), true)]
        );
    }

    #[test]
    fn default_retention_is_90_days() {
        assert_eq!(
            StoreSection::default().retention,
            Duration::from_secs(90 * 86_400)
        );
    }

    fn scoped(scope: &str) -> Config {
        toml::from_str(&format!(
            "[[target]]\nname = \"media\"\nurl = \"https://media.example.com/\"\n\n\
             [target.scope]\n{scope}\n\n\
             [[target]]\nname = \"app01\"\nhost = \"app01.example.com\"\n"
        ))
        .unwrap()
    }

    #[test]
    fn units_without_exporter_is_an_error_naming_the_target() {
        for scope in [r#"units = ["media.service"]"#, r#"containers = ["media"]"#] {
            let (targets, errors) = scoped(scope).into_targets();
            assert_eq!(errors.len(), 1, "{scope}: {errors:?}");
            let message = errors[0].to_string();
            assert!(
                message.contains("'media'") && message.contains("exporter"),
                "{scope}: {message}"
            );
            // The scope is advisory, diagnosis-only: a typo in it must not
            // stop the target being monitored, or a false alarm's fix
            // becomes a missed alarm. The error still names the target, so
            // the API refuses the save; the target runs unscoped.
            let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
            assert_eq!(
                names,
                vec!["media", "app01"],
                "{scope}: a scope error keeps the target"
            );
            assert!(targets[0].scope.is_empty(), "{scope}: kept without a scope");
        }
    }

    #[test]
    fn a_node_scope_loads_and_rejects_both_guest_and_node() {
        let (targets, errors) = scoped(r#"node = "pve1""#).into_targets();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            targets[0].scope.items,
            vec![ScopeItem::Node {
                node: "pve1".into()
            }]
        );

        let (targets, errors) = scoped("guest = \"pve1/ct/101\"\nnode = \"pve1\"").into_targets();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].to_string().contains("sets both guest and node"));
        assert!(targets[0].scope.is_empty(), "kept without a scope");
    }

    #[test]
    fn a_scope_becomes_the_targets_items() {
        let (targets, errors) = scoped(
            r#"guest = "pve1/ct/102"
exporter = "app01"
units = ["media.service"]
containers = ["media"]"#,
        )
        .into_targets();
        assert!(errors.is_empty(), "{errors:?}");
        let exporter = TargetId("app01".into());
        assert_eq!(
            targets[0].scope.items,
            vec![
                ScopeItem::Guest {
                    node: "pve1".into(),
                    kind: GuestKind::Ct,
                    vmid: 102,
                },
                ScopeItem::Unit {
                    exporter: exporter.clone(),
                    name: "media.service".into(),
                },
                ScopeItem::Container {
                    exporter,
                    name: "media".into(),
                },
            ]
        );
        assert!(targets[1].scope.is_empty(), "no [target.scope], no items");

        let (targets, errors) = scoped(r#"guest = "pve/105""#).into_targets();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].to_string().contains("'media'"), "{}", errors[0]);
        let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["media", "app01"],
            "a bad guest keeps the target"
        );
        assert!(targets[0].scope.is_empty(), "kept without a scope");
    }

    #[test]
    fn retention_parses_from_a_humantime_string() {
        let section: StoreSection = toml::from_str(r#"retention = "30d""#).unwrap();
        assert_eq!(section.retention, Duration::from_secs(30 * 86_400));
    }
}

pub mod edit;
pub mod writer;
