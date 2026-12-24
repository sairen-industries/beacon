//! Defaults and notifier settings.
//!
//! Rationale: webhook URLs are write-only. They frequently carry a token in the
//! path, and a GUI that renders one puts it in browser history and in any
//! screenshot a customer attaches to a support ticket. The SMTP password is
//! write-only for the same reason: `GET` says only whether one is in effect,
//! and a blank one on `PUT` keeps the stored one.

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::api::errors::config_error_response;
use crate::api::AppState;
use crate::config::writer::{DefaultsWrite, EmailWrite, WebhookWrite};
use crate::config::{Config, ConfigError, EmailSection, Security};

/// Default thresholds and timings.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DefaultsView {
    /// Legacy `[defaults] interval`, as a human duration. It has no effect:
    /// each metric runs on its own `interval` setting, or its default.
    /// Reported so an API client can see it; the Settings page does not
    /// show it.
    pub interval: String,
    /// Total request timeout.
    pub timeout: String,
    /// Fallback TCP connect deadline, as a human duration.
    pub connect_timeout: String,
    /// Consecutive failures before alarming.
    pub failure_threshold: u32,
    /// Consecutive successes before reporting recovery.
    pub recovery_threshold: u32,
    /// Consecutive samples required to cross the Up/Degraded latency line.
    pub degraded_threshold: u32,
    /// Minimum gap between alarms for one target.
    pub alert_cooldown: String,
}

/// A notifier without its secret.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NotifierSummary {
    /// Notifier kind, e.g. "webhook".
    pub kind: String,
    /// Whether one is configured.
    pub configured: bool,
    /// Host only, so the user can tell which endpoint it is.
    pub host: Option<String>,
}

/// Email settings without the password.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EmailView {
    /// SMTP server host name.
    pub host: String,
    /// SMTP port: the configured one, or the security's default.
    pub port: u16,
    /// "starttls", "tls" or "none".
    pub security: String,
    /// SMTP username, when one is configured.
    pub username: Option<String>,
    /// The mailbox alerts come from.
    pub from: String,
    /// Every mailbox alerts go to.
    pub to: Vec<String>,
    /// Whether a password is in effect, from the file or the environment.
    pub password_set: bool,
}

/// Email settings as the form submits them.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EmailInput {
    /// SMTP server host name.
    pub host: String,
    /// SMTP port; the security's default when absent.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub port: Option<u16>,
    /// "starttls", "tls" or "none".
    pub security: String,
    /// SMTP username. Blank or absent means none.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub username: Option<String>,
    /// Blank or absent keeps the stored password.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub password: Option<String>,
    /// The mailbox alerts come from.
    pub from: String,
    /// Every mailbox alerts go to.
    pub to: Vec<String>,
}

/// The settings screen's payload.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SettingsResponse {
    /// Fallbacks applied to targets that omit a value.
    pub defaults: DefaultsView,
    /// Configured webhooks, without their URLs. Email is `email`.
    pub notifiers: Vec<NotifierSummary>,
    /// Whether the first configured webhook sends cause-verifier follow-ups.
    /// `false` when no webhook is configured.
    pub webhook_follow_ups: bool,
    /// `[notifier.email]` without its password; `null` when not configured.
    pub email: Option<EmailView>,
}

/// Read settings. Never returns a webhook URL.
pub async fn get(
    State(state): State<AppState>,
) -> Result<Json<SettingsResponse>, (axum::http::StatusCode, String)> {
    let config =
        Config::load(&state.config_path).map_err(|e| config_error_response("/api/settings", e))?;

    let notifiers = config
        .notifier
        .webhook
        .iter()
        .map(|w| NotifierSummary {
            kind: "webhook".into(),
            configured: true,
            host: w
                .url
                .parse::<url::Url>()
                .ok()
                .and_then(|u| u.host_str().map(str::to_string)),
        })
        .collect();

    let webhook_follow_ups = config
        .notifier
        .webhook
        .first()
        .is_some_and(|w| w.follow_ups);

    Ok(Json(SettingsResponse {
        defaults: DefaultsView {
            interval: humantime::format_duration(config.defaults.interval).to_string(),
            timeout: humantime::format_duration(config.defaults.timeout).to_string(),
            connect_timeout: humantime::format_duration(config.defaults.connect_timeout)
                .to_string(),
            failure_threshold: config.defaults.failure_threshold,
            recovery_threshold: config.defaults.recovery_threshold,
            degraded_threshold: config.defaults.degraded_threshold,
            alert_cooldown: humantime::format_duration(config.defaults.alert_cooldown).to_string(),
        },
        notifiers,
        webhook_follow_ups,
        email: email_view(&config),
    }))
}

/// `[notifier.email]` as the settings screen shows it.
///
/// Everything but `password_set` comes from the file, which is what a save
/// writes back. `password_set` comes from the config with the environment
/// applied, so a password supplied only by
/// `BEACON__NOTIFIER__EMAIL__PASSWORD` counts, as it does when alerting.
fn email_view(config: &Config) -> Option<EmailView> {
    let email = config.notifier.email.as_ref()?;
    let mut effective = config.clone();
    effective.apply_env();
    let password_set = effective
        .notifier
        .email
        .as_ref()
        .is_some_and(|e| e.password.is_some());
    Some(EmailView {
        host: email.host.clone(),
        port: email.port(),
        security: email.security.tag().to_string(),
        username: email.username.clone(),
        from: email.from.clone(),
        to: email.to.clone(),
        password_set,
    })
}

/// Settings as the GUI submits them.
///
/// The webhook field is write-only in both directions (see the module
/// doc comment): absent or empty means "leave the configured webhook, if
/// any, unchanged" -- never "delete it." Deleting a notifier is a real,
/// alert-silencing action and must not be a side effect of an operator
/// saving the probe interval on the same form.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SettingsInput {
    /// Fallback probe interval, as a human duration such as "30s". Absent
    /// keeps the configured `[defaults] interval`, or its absence: no
    /// ticker reads it, so the Settings page need not send it.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub interval: Option<String>,
    /// Fallback total request timeout.
    pub timeout: String,
    /// Legacy fallback TCP connect timeout. Absent or blank leaves the key
    /// untouched without writing a dead `connect_timeout` under `[defaults]`.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub connect_timeout: Option<String>,
    /// Fallback consecutive-failure threshold.
    pub failure_threshold: u32,
    /// Fallback consecutive-recovery threshold.
    pub recovery_threshold: u32,
    /// Fallback consecutive-degraded-sample threshold.
    pub degraded_threshold: u32,
    /// Fallback minimum gap between alerts.
    pub alert_cooldown: String,
    /// Replacement webhook URL. Absent or blank means "leave unchanged."
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub webhook_url: Option<String>,
    /// Enable or disable cause-verifier follow-ups on the first configured
    /// webhook. Absent leaves the configured `follow_ups` value unchanged.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub webhook_follow_ups: Option<bool>,
    /// Absent: unchanged. Object: replace. `null`: remove.
    #[serde(default, with = "double_option")]
    #[cfg_attr(feature = "ts", ts(as = "Option<Option<EmailInput>>", optional))]
    pub email: Option<Option<EmailInput>>,
}

/// Tells an absent field (`None`, via `#[serde(default)]`) from an explicit
/// `null` (`Some(None)`) and a value (`Some(Some(..))`).
///
/// A `with` module rather than `deserialize_with`, because `ts-rs` warns on
/// every build about a serde attribute it cannot parse, and `with` it can.
mod double_option {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}

/// `Some(trimmed)`, or `None` when absent or blank.
fn non_blank(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Turn the submitted email object into a config write, validated first.
///
/// The section to write carries `password: None` when the submitted one is
/// blank or absent, meaning "keep the stored one". Validation runs on the
/// section as the runtime will see it after the write, so a password kept
/// from the file counts: it still needs a username, and still cannot go
/// with `security = "none"`. So does `BEACON__NOTIFIER__EMAIL__PASSWORD`,
/// which overrides the file once the section exists: a save the reload
/// would refuse is a 400 here, never a 200 that silently stops email.
fn email_write(
    config_path: &std::path::Path,
    input: Option<Option<EmailInput>>,
) -> Result<EmailWrite, ConfigError> {
    let input = match input {
        None => return Ok(EmailWrite::Unchanged),
        Some(None) => return Ok(EmailWrite::Remove),
        Some(Some(input)) => input,
    };
    let invalid = |msg: String| ConfigError::Target("email".into(), msg);

    let security = match input.security.trim() {
        "starttls" => Security::Starttls,
        "tls" => Security::Tls,
        "none" => Security::Plaintext,
        _ => {
            return Err(invalid(
                "email security must be \"starttls\", \"tls\" or \"none\"".into(),
            ))
        }
    };
    let section = EmailSection {
        host: input.host.trim().to_string(),
        port: input.port,
        security,
        username: non_blank(input.username.as_deref()),
        // Taken as typed when not blank: spaces can be part of a password.
        password: input.password.filter(|p| !p.trim().is_empty()),
        from: input.from.trim().to_string(),
        to: input.to.iter().map(|t| t.trim().to_string()).collect(),
        // The settings screen has no follow-ups switch, and the writer
        // never writes this one: the file's own value stands.
        follow_ups: false,
    };

    // The section as the reload will see it: the file's password when the
    // submitted one is blank, then the environment applied on top, exactly
    // as `api::reload` does before `notify::build` validates.
    let mut effective = Config::load(config_path)?;
    let file_password = effective.notifier.email.take().and_then(|e| e.password);
    let mut runtime_section = section.clone();
    if runtime_section.password.is_none() {
        runtime_section.password = file_password;
    }
    effective.notifier.email = Some(runtime_section);
    effective.apply_env();
    if let Some(runtime_section) = &effective.notifier.email {
        runtime_section.validate().map_err(invalid)?;
    }

    Ok(EmailWrite::Replace { section })
}

/// Parse a required human duration string such as "30s".
fn parse_duration(field: &str, s: &str) -> Result<std::time::Duration, ConfigError> {
    humantime::parse_duration(s).map_err(|e| {
        ConfigError::Target(
            field.to_string(),
            format!("not a duration such as \"30s\": {e}"),
        )
    })
}

/// Replace `[defaults]`, and optionally the webhook and email, then reload.
///
/// Validate-first, atomic, mtime-checked -- the same discipline
/// `src/api/targets.rs` uses for target writes. Unlike a target write there
/// is no `Config::into_targets`-shaped validator for defaults alone, so
/// validation here is: durations parse, thresholds are non-zero (the same
/// rule `Config::into_targets` enforces once the defaults are actually
/// applied to a target), if a webhook URL was submitted it parses as a URL,
/// and a submitted email section passes `EmailSection::validate`. Nothing
/// is written unless all of them pass.
pub async fn put(
    State(state): State<AppState>,
    Json(input): Json<SettingsInput>,
) -> Result<StatusCode, (StatusCode, String)> {
    let endpoint = "PUT /api/settings";

    let interval = input
        .interval
        .as_deref()
        .map(|interval| parse_duration("interval", interval))
        .transpose()
        .map_err(|e| config_error_response(endpoint, e))?;
    let timeout = parse_duration("timeout", &input.timeout)
        .map_err(|e| config_error_response(endpoint, e))?;
    let connect_timeout = non_blank(input.connect_timeout.as_deref())
        .map(|s| parse_duration("connect_timeout", &s))
        .transpose()
        .map_err(|e| config_error_response(endpoint, e))?;
    let alert_cooldown = parse_duration("alert_cooldown", &input.alert_cooldown)
        .map_err(|e| config_error_response(endpoint, e))?;

    if interval.is_some_and(|interval| interval.is_zero()) {
        return Err(config_error_response(
            endpoint,
            ConfigError::Target("interval".into(), "must be greater than zero".into()),
        ));
    }
    if timeout.is_zero() || connect_timeout.is_some_and(|d| d.is_zero()) {
        return Err(config_error_response(
            endpoint,
            ConfigError::Target(
                "timeout".into(),
                "timeout and connect_timeout must be greater than zero".into(),
            ),
        ));
    }
    if input.failure_threshold == 0
        || input.recovery_threshold == 0
        || input.degraded_threshold == 0
    {
        return Err(config_error_response(
            endpoint,
            ConfigError::Target(
                "failure_threshold".into(),
                "thresholds must be at least 1".into(),
            ),
        ));
    }

    let webhook_url = match input.webhook_url.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(url) => {
            if url.parse::<url::Url>().is_err() {
                return Err(config_error_response(
                    endpoint,
                    ConfigError::Target("webhook_url".into(), "not a valid URL".into()),
                ));
            }
            Some(url.to_string())
        }
    };
    let webhook = match (webhook_url, input.webhook_follow_ups) {
        (None, None) => WebhookWrite::Unchanged,
        (Some(url), None) => WebhookWrite::Replace(url),
        (url, follow_ups) => WebhookWrite::Update { url, follow_ups },
    };

    // Held from the first read of the config (`email_write` reads the
    // stored password) through the reload, so a concurrent edit waits and
    // then applies on top of this one.
    let held = state.writer.lock().await;
    let email = email_write(&state.config_path, input.email)
        .map_err(|e| config_error_response(endpoint, e))?;

    let defaults = DefaultsWrite {
        interval,
        timeout,
        connect_timeout,
        failure_threshold: input.failure_threshold,
        recovery_threshold: input.recovery_threshold,
        degraded_threshold: input.degraded_threshold,
        alert_cooldown,
    };

    let mtime = state
        .writer
        .mtime()
        .map_err(|e| config_error_response(endpoint, e))?;
    state
        .writer
        .upsert_settings(mtime, &defaults, &webhook, &email)
        .map_err(|e| config_error_response(endpoint, e))?;

    crate::api::reload(&state, &held)
        .await
        .map_err(|e| config_error_response(endpoint, e))?;

    Ok(StatusCode::OK)
}
