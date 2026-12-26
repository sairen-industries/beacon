//! Target create, read-as-configured, update and delete.
//!
//! Rationale: every write validates through the daemon's own config path
//! before the file is touched, so a config the GUI writes is always one the
//! daemon would accept on a cold boot. The read returns a target's own
//! `[[target]]` section so the edit form can show what is set, with the URL
//! redacted: no credential leaves the process through this view.
//!
//! A target is a URL, a host (with an optional port) or a heartbeat. An
//! edit that names none of them keeps the configured kind and address, so
//! the redacted URL the form was shown can never be written back; only a
//! URL the operator typed switches a host target back to a URL.
//!
//! A heartbeat's token is minted here, never chosen through the API: every
//! job calls it, so an edit keeps it until the target is switched to a URL
//! or a host. The config view is the one API response that carries it, as
//! the ping path the operator copies into the job.
//!
//! `[target.scope]`, what stands behind the target, is shown as written and
//! replaced whole: absent keeps it, `null` or a scope naming nothing removes
//! it. A scope the daemon would report, or read as nothing, refuses the
//! save (see `validate_with`), so the form can show why beside the field.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use tracing::{error, warn};

use crate::api::errors::{config_error_response, json_not_found};
use crate::api::{reload, AppState};
use crate::config::{
    parse_host, scope_save_problem, section_address, Config, ConfigError, ScopeSection,
    TargetSection,
};
use crate::domain::{redacted_url, Address, HeartbeatToken};

/// Request body for `POST /api/targets/probe-exporter`: a host name or IP
/// address only, never a URL, scheme, path, query or custom port.
#[derive(Debug, Deserialize)]
pub struct ExporterProbeRequest {
    pub host: String,
}

/// Which Prometheus exporter answered on a host.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum DetectedExporterPlatform {
    NodeExporter,
    WindowsExporter,
}

/// What `POST /api/targets/probe-exporter` found on a host.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ExporterProbeResponse {
    pub found: bool,
    pub url: Option<String>,
    pub platform: Option<DetectedExporterPlatform>,
    pub has_services: bool,
}

/// Request body for `POST /api/targets/probe-url`: a website URL to inspect
/// for a redirect without following it.
#[derive(Debug, Deserialize)]
pub struct UrlProbeRequest {
    pub url: String,
}

/// What `POST /api/targets/probe-url` found on the first hop.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UrlProbeResponse {
    /// HTTP status code returned by the first hop, if reachable.
    pub status: Option<u16>,
    /// True when the first hop returned a 3xx redirect with a valid http(s) Location.
    pub redirected: bool,
    /// Resolved redirect target URL (credentials redacted), when `redirected` is true.
    pub location: Option<String>,
    /// True when redirecting from `http://` to `https://`.
    pub scheme_upgrade: bool,
}

/// Fixed exporter ports probed by the endpoint.
const NODE_EXPORTER_PORT: u16 = 9100;
const WINDOWS_EXPORTER_PORT: u16 = 9182;
/// Hard cap on how much of an exporter response is read.
const PROBE_BODY_CAP: usize = 512 * 1024;
/// Total per-probe timeout and connect timeout.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
const PROBE_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1200);

/// Validate a probe host and return it formatted for a URL authority.
///
/// Accepts only a DNS name, IPv4 address, or IPv6 address bare or bracketed.
/// Rejects schemes, paths, queries, fragments, credentials, ports, whitespace
/// and control characters with a message suitable for a `400`.
fn probe_host_for_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("host must not be empty".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("host must not contain whitespace or control characters".into());
    }
    if trimmed.contains(['/', '?', '#', '@']) {
        return Err("host must be a hostname or IP address, not a URL".into());
    }
    let parsed = parse_host(trimmed)?;
    match parsed {
        url::Host::Ipv6(ip) => Ok(format!("[{ip}]")),
        url::Host::Ipv4(ip) => Ok(ip.to_string()),
        url::Host::Domain(name) => Ok(name.to_string()),
    }
}

/// Probe `node_exporter` on `node_port` and `windows_exporter` on
/// `windows_port` concurrently, preferring `node_exporter` when both answer.
///
/// `host_for_url` is an already validated host formatted for a URL authority
/// (IPv6 bracketed). Transport errors are swallowed into `found: false` so no
/// internal socket or DNS detail leaks through the API.
pub async fn probe_exporter_on_ports(
    host_for_url: &str,
    node_port: u16,
    windows_port: u16,
) -> ExporterProbeResponse {
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PROBE_TIMEOUT)
        .connect_timeout(PROBE_CONNECT_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(_) => return not_found(),
    };
    let node_url = format!("http://{host_for_url}:{node_port}/metrics");
    let windows_url = format!("http://{host_for_url}:{windows_port}/metrics");
    let (node, windows) = tokio::join!(
        probe_one(&client, &node_url, DetectedExporterPlatform::NodeExporter),
        probe_one(
            &client,
            &windows_url,
            DetectedExporterPlatform::WindowsExporter
        ),
    );
    if let Some((platform, has_services)) = node {
        return ExporterProbeResponse {
            found: true,
            url: Some(node_url),
            platform: Some(platform),
            has_services,
        };
    }
    if let Some((platform, has_services)) = windows {
        return ExporterProbeResponse {
            found: true,
            url: Some(windows_url),
            platform: Some(platform),
            has_services,
        };
    }
    not_found()
}

fn not_found() -> ExporterProbeResponse {
    ExporterProbeResponse {
        found: false,
        url: None,
        platform: None,
        has_services: false,
    }
}

/// Probe one fixed exporter URL, reading at most [`PROBE_BODY_CAP`] bytes and
/// stopping early once both the platform marker and its service marker are
/// seen. Returns `None` for non-200 responses, redirects, transport errors,
/// or bodies without genuine exporter metric names.
async fn probe_one(
    client: &reqwest::Client,
    url: &str,
    platform: DetectedExporterPlatform,
) -> Option<(DetectedExporterPlatform, bool)> {
    let mut response = client
        .get(url)
        .header(reqwest::header::ACCEPT, "text/plain;version=0.0.4")
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let mut body = Vec::new();
    let mut detected = false;
    let mut has_services = false;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = PROBE_BODY_CAP.saturating_sub(body.len());
                if remaining == 0 {
                    break;
                }
                let take = chunk.len().min(remaining);
                body.extend_from_slice(&chunk[..take]);
                let text = String::from_utf8_lossy(&body);
                detected = match platform {
                    DetectedExporterPlatform::NodeExporter => {
                        text.contains("node_cpu_seconds_total")
                            || text.contains("node_memory_")
                            || text.contains("node_filesystem_size_bytes")
                    }
                    DetectedExporterPlatform::WindowsExporter => {
                        text.contains("windows_cpu_time_total")
                            || text.contains("windows_logical_disk_")
                            || text.contains("windows_os_physical_memory_free_bytes")
                    }
                };
                has_services = match platform {
                    DetectedExporterPlatform::NodeExporter => {
                        text.contains("node_systemd_unit_state")
                    }
                    DetectedExporterPlatform::WindowsExporter => {
                        text.contains("windows_service_state")
                    }
                };
                if detected && has_services {
                    break;
                }
                if body.len() >= PROBE_BODY_CAP {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    detected.then_some((platform, has_services))
}

/// Probe a host for `node_exporter` (`:9100`) or `windows_exporter` (`:9182`).
///
/// Read-only and token-gated like every other `/api` route. Invalid host input
/// is a `400`; a probe that finds nothing is a `200` with `found: false`.
pub async fn probe_exporter(
    Json(request): Json<ExporterProbeRequest>,
) -> Result<Json<ExporterProbeResponse>, (StatusCode, String)> {
    let host_for_url =
        probe_host_for_url(&request.host).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok(Json(
        probe_exporter_on_ports(&host_for_url, NODE_EXPORTER_PORT, WINDOWS_EXPORTER_PORT).await,
    ))
}

/// Validate a website URL for `POST /api/targets/probe-url`.
fn validate_probe_url(raw: &str) -> Result<url::Url, String> {
    if raw.chars().any(char::is_control) {
        return Err("url must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("url must not be empty".into());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("invalid url: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("url must use http:// or https://".into());
    }
    if parsed.host_str().is_none() {
        return Err("url must include a host".into());
    }
    Ok(parsed)
}

/// Strip only userinfo from a URL, keeping path, query and fragment intact.
fn strip_userinfo(url: &url::Url) -> String {
    let mut clean = url.clone();
    if clean.set_username("").is_err() || clean.set_password(None).is_err() {
        return format!("{}://{}", url.scheme(), url.host_str().unwrap_or("unknown"));
    }
    clean.to_string()
}

/// Probe one URL without following redirects or reading its body.
pub async fn probe_url_once(base_url: &url::Url) -> UrlProbeResponse {
    let empty = UrlProbeResponse {
        status: None,
        redirected: false,
        location: None,
        scheme_upgrade: false,
    };
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_millis(1500))
        .timeout(std::time::Duration::from_millis(3000))
        .build()
    {
        Ok(client) => client,
        Err(_) => return empty,
    };
    let response = match client.get(base_url.clone()).send().await {
        Ok(response) => response,
        Err(_) => return empty,
    };
    let status = response.status().as_u16();
    let location_header = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    drop(response);
    let mut out = UrlProbeResponse {
        status: Some(status),
        redirected: false,
        location: None,
        scheme_upgrade: false,
    };
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        if let Some(loc) = location_header {
            if let Ok(resolved) = base_url.join(&loc) {
                if matches!(resolved.scheme(), "http" | "https") {
                    out.redirected = true;
                    out.scheme_upgrade =
                        base_url.scheme() == "http" && resolved.scheme() == "https";
                    out.location = Some(strip_userinfo(&resolved));
                }
            }
        }
    }
    out
}

/// Probe a website URL for a first-hop redirect without following it.
///
/// Invalid URLs are a `400`; transport errors are a `200` with `status: null`.
pub async fn probe_url(
    Json(request): Json<UrlProbeRequest>,
) -> Result<Json<UrlProbeResponse>, (StatusCode, String)> {
    let url =
        validate_probe_url(&request.url).map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    Ok(Json(probe_url_once(&url).await))
}

/// `[target.scope]` as the API shows and takes it: the five keys the
/// config accepts, and no other.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ScopeFields {
    /// A Proxmox guest, `<node>/<ct|vm>/<vmid>`, as in "pve1/ct/101".
    pub guest: Option<String>,
    /// A Proxmox node name, as in "pve1".
    pub node: Option<String>,
    /// The name of the host target whose exporter reports `units` and
    /// `containers`.
    pub exporter: Option<String>,
    /// systemd units on that host.
    #[serde(default)]
    pub units: Vec<String>,
    /// Docker containers on that host.
    #[serde(default)]
    pub containers: Vec<String>,
}

impl ScopeFields {
    /// The table as the config holds it, nothing trimmed or dropped.
    fn section(&self) -> ScopeSection {
        ScopeSection {
            guest: self.guest.clone(),
            node: self.node.clone(),
            exporter: self.exporter.clone(),
            units: self.units.clone(),
            containers: self.containers.clone(),
        }
    }

    /// The table as written in the file.
    fn of(section: &ScopeSection) -> Self {
        Self {
            guest: section.guest.clone(),
            node: section.node.clone(),
            exporter: section.exporter.clone(),
            units: section.units.clone(),
            containers: section.containers.clone(),
        }
    }
}

/// A target as the GUI submits it.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(optional_fields))]
pub struct TargetInput {
    /// Unique, non-empty name; also the target's id.
    pub name: String,
    /// Endpoint to probe.
    ///
    /// A create gives exactly one of `url`, `host` and `heartbeat: true`
    /// (none is a 400, `give a url, a host or heartbeat`; more than one is
    /// a 400, `give a url, a host or heartbeat, not more than one`). On an
    /// edit, a `url` makes the target a URL target. Omitted with `host`
    /// and `heartbeat` also omitted means "keep the configured address":
    /// the config view redacts credentials and query, so the form cannot
    /// send the URL back and only sends one the operator typed. That holds
    /// across a rename.
    #[serde(default)]
    pub url: Option<String>,
    /// Machine to check, by DNS name or IP address (IPv6 bare or in
    /// brackets), with no scheme, path or port. On an edit it makes the
    /// target a host target, with the port as `port` says.
    #[serde(default)]
    pub host: Option<String>,
    /// TCP port on the host, 1-65535. Only beside a host: a number with a
    /// `url` or `heartbeat` is a 400, and `null` there is ignored.
    ///
    /// On an edit of a host target, with or without `host` sent, a number
    /// sets the port, `null` removes it, and absent keeps the configured
    /// one. A `host` sent to a URL or heartbeat target starts with no
    /// port unless a number is sent.
    #[serde(default, with = "nullable")]
    #[cfg_attr(feature = "ts", ts(type = "number | null", optional))]
    pub port: Option<Option<u16>>,
    /// True makes this a heartbeat target: a create mints its token, an
    /// edit of a heartbeat target keeps it, an edit of a URL or host target
    /// mints one, replacing any stray `heartbeat` key its section carries.
    /// With `url` or `host`: 400. False counts as not given.
    #[serde(default)]
    pub heartbeat: Option<bool>,
    /// Legacy target-wide probe interval, as a human duration such as
    /// "30s". It has no effect: each metric runs on its own `interval`
    /// setting, or its default. Accepted and stored so an API client can
    /// still set it; absent keeps the configured value.
    #[serde(default)]
    pub interval: Option<String>,
    /// Optional per-target total request timeout override. Here and in the
    /// thresholds and `alert_cooldown` below, absent keeps the configured
    /// value and `null` removes it, so the default applies.
    #[serde(default, with = "nullable")]
    #[cfg_attr(feature = "ts", ts(type = "string | null", optional))]
    pub timeout: Option<Option<String>>,
    /// Optional per-target TCP connect timeout override.
    #[serde(default)]
    pub connect_timeout: Option<String>,
    /// Optional per-target degraded-latency threshold override.
    #[serde(default)]
    pub degraded_above: Option<String>,
    /// Optional exact status code expected.
    #[serde(default)]
    pub expect_status: Option<u16>,
    /// Optional per-target consecutive-failure threshold override.
    #[serde(default, with = "nullable")]
    #[cfg_attr(feature = "ts", ts(type = "number | null", optional))]
    pub failure_threshold: Option<Option<u32>>,
    /// Optional per-target consecutive-recovery threshold override.
    #[serde(default, with = "nullable")]
    #[cfg_attr(feature = "ts", ts(type = "number | null", optional))]
    pub recovery_threshold: Option<Option<u32>>,
    /// Optional per-target consecutive-degraded-sample threshold override.
    #[serde(default, with = "nullable")]
    #[cfg_attr(feature = "ts", ts(type = "number | null", optional))]
    pub degraded_threshold: Option<Option<u32>>,
    /// Optional per-target minimum gap between alerts override, as a human
    /// duration such as "1h".
    #[serde(default, with = "nullable")]
    #[cfg_attr(feature = "ts", ts(type = "string | null", optional))]
    pub alert_cooldown: Option<Option<String>>,
    /// `[target.scope]`: what stands behind the target, for the cause
    /// verifier. Absent keeps the configured table, `null` removes it, and
    /// an object replaces the whole table. Every name is trimmed and blank
    /// ones are dropped first; a scope that then names nothing removes the
    /// table, as `null` does. A scope the daemon would report or ignore is
    /// a 400 whose message has `[target.scope]` in it: a `guest` that is
    /// not `<node>/<ct|vm>/<vmid>`, a `node` with `/` or empty, both `guest`
    /// and `node`, `units` or `containers` with no
    /// `exporter`, an `exporter` with neither, or an `exporter` that is not
    /// a running target. A key other than the five is a 422.
    #[serde(default, with = "nullable")]
    #[cfg_attr(feature = "ts", ts(type = "ScopeFields | null", optional))]
    pub scope: Option<Option<ScopeFields>>,
    /// Per-metric settings, keyed `plugin_id -> metric_id -> field -> value`.
    ///
    /// This is what the schema-driven settings form submits: the shell
    /// renders `UiManifest::settings_schema` as form fields and packs the
    /// result into this shape before PUTting it here. Omitted means
    /// unchanged at every level: a plugin, a metric or a field the
    /// submission does not name keeps whatever is on disk (see
    /// `merge_with_existing`), so editing one plugin's settings can never
    /// silently wipe another plugin's hand-written config.
    ///
    /// A field sent as JSON `null` is cleared: the key is removed from
    /// `beacon.toml`, and a metric table or plugin block left empty by that
    /// is removed too. `null` for a field that is not set is a no-op.
    #[serde(default)]
    // `nullable` is here only because ts-rs 12 needs it to mark a non-Option
    // field optional (plain `optional` does not compile); it emits
    // `settings?: …` with no `| null`. A top-level `settings: null` is still
    // rejected by serde, so do not make this field accept null.
    #[cfg_attr(
        feature = "ts",
        ts(
            type = "Record<string, Record<string, Record<string, unknown | null>>>",
            optional = nullable
        )
    )]
    pub settings: SettingsPatch,
}

/// Tells an absent field (`None`, via `#[serde(default)]`) from an explicit
/// `null` (`Some(None)`) and a value (`Some(Some(..))`).
///
/// A `with` module rather than `deserialize_with`, because `ts-rs` warns on
/// every build about a serde attribute it cannot parse, and `with` it can
/// (as `settings.rs`'s `double_option`).
mod nullable {
    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        Option::<T>::deserialize(d).map(Some)
    }
}

/// A three-way field merged onto the configured value: absent keeps
/// `existing`, `null` removes it, and a value replaces it.
fn merged<T>(sent: Option<Option<T>>, existing: Option<T>) -> Option<T> {
    sent.unwrap_or(existing)
}

/// Parse an optional human duration string such as "30s".
fn parse_duration(s: &Option<String>) -> Result<Option<std::time::Duration>, ConfigError> {
    match s {
        None => Ok(None),
        Some(text) => humantime::parse_duration(text).map(Some).map_err(|e| {
            ConfigError::Target(text.clone(), format!("not a duration such as \"30s\": {e}"))
        }),
    }
}

/// Submitted settings: `plugin_id -> metric_id -> field -> value`, where
/// `None` (JSON `null`) means "clear this field".
pub type SettingsPatch = BTreeMap<String, BTreeMap<String, BTreeMap<String, Option<toml::Value>>>>;

/// One `(plugin_id, metric_id, field)` a submission cleared with `null`.
type ClearedKey = (String, String, String);

/// Error text for a write that has no address to use.
const GIVE_AN_ADDRESS: &str = "give a url, a host or heartbeat";

/// Error text for a write that gives more than one kind of address.
const NOT_MORE_THAN_ONE: &str = "give a url, a host or heartbeat, not more than one";

/// Error text for a `port` beside a `url`, as the config file gives it.
const PORT_NEEDS_A_HOST: &str = "port applies to a host; a url carries its own port";

/// Error text for a `port` beside `heartbeat`, as the config file gives it.
const PORT_BESIDE_HEARTBEAT: &str = "port applies to a host";

/// Error text for a token the OS RNG could not supply. The cause is logged.
const MINT_FAILED: &str = "could not create a heartbeat token";

impl TargetInput {
    /// True when the submission asks for a heartbeat target.
    fn wants_heartbeat(&self) -> bool {
        self.heartbeat == Some(true)
    }

    /// True when the submission names an address: a URL, a host or a
    /// heartbeat.
    fn names_an_address(&self) -> bool {
        self.url.is_some() || self.host.is_some() || self.wants_heartbeat()
    }

    /// The address checks a create and an edit share: at most one of
    /// `url`, `host` and `heartbeat: true`, a port number only beside a `host`,
    /// and a `host` that `parse_host` accepts. Naming none passes here: a
    /// create rejects it, and an edit keeps the configured address.
    fn check_address(&self) -> Result<(), ConfigError> {
        let invalid = |message: String| ConfigError::Target(self.name.clone(), message);
        // Only a port number counts: a `null` port asks for none.
        let port = self.port.flatten();
        let named = [
            self.url.is_some(),
            self.host.is_some(),
            self.wants_heartbeat(),
        ];
        if named.iter().filter(|&&given| given).count() > 1 {
            return Err(invalid(NOT_MORE_THAN_ONE.into()));
        }
        match (&self.url, &self.host) {
            (Some(_), _) if port.is_some() => Err(invalid(PORT_NEEDS_A_HOST.into())),
            (_, Some(host)) => parse_host(host).map(|_| ()).map_err(invalid),
            _ if self.wants_heartbeat() && port.is_some() => {
                Err(invalid(PORT_BESIDE_HEARTBEAT.into()))
            }
            _ => Ok(()),
        }
    }

    /// The scope the submission sent, with every name trimmed and blank
    /// ones dropped; `None` when it sent none, `null`, or one that names
    /// nothing.
    fn sent_scope(&self) -> Option<ScopeSection> {
        self.scope
            .as_ref()?
            .as_ref()
            .and_then(|scope| scope.section().normalized())
    }

    fn no_address(&self) -> ConfigError {
        ConfigError::Target(self.name.clone(), GIVE_AN_ADDRESS.into())
    }

    /// Convert to a config section, parsing durations, plus the settings
    /// fields the submission cleared.
    ///
    /// The section carries only the `Some` settings values, rebuilt as TOML
    /// tables; a metric or plugin with nothing but `null`s is left out, so
    /// `merge_with_existing` carries the existing one forward untouched and
    /// only the listed keys are removed from it. `section.url` and
    /// `section.host` are `None` when omitted, and `section.heartbeat` is
    /// always `None`: the caller mints or keeps a token, supplies the
    /// configured address, or rejects the write. A core key or `port` sent
    /// as `null` is `None` here, as if absent: `update` tells the two
    /// apart, removing a `null` core key after the merge (see `clear_core`)
    /// and merging the port with `merged`. `section.scope` is the sent
    /// scope, normalised; `None` when none was sent or it names nothing.
    fn to_section(&self) -> Result<(TargetSection, Vec<ClearedKey>), ConfigError> {
        let mut settings: BTreeMap<String, BTreeMap<String, toml::Value>> = BTreeMap::new();
        let mut cleared = Vec::new();
        for (plugin_id, metrics) in &self.settings {
            for (metric_id, fields) in metrics {
                let mut table = toml::Table::new();
                for (key, value) in fields {
                    match value {
                        Some(value) => {
                            table.insert(key.clone(), value.clone());
                        }
                        None => cleared.push((plugin_id.clone(), metric_id.clone(), key.clone())),
                    }
                }
                // An empty submitted table (`{}`) still names the metric,
                // as before; only a metric of nothing but `null`s is left
                // out so the existing value carries forward as-is.
                if !table.is_empty() || fields.is_empty() {
                    settings
                        .entry(plugin_id.clone())
                        .or_default()
                        .insert(metric_id.clone(), toml::Value::Table(table));
                }
            }
        }

        let section = TargetSection {
            name: self.name.clone(),
            url: self.url.clone(),
            host: self.host.as_deref().map(|host| host.trim().to_string()),
            port: self.port.flatten(),
            heartbeat: None,
            interval: parse_duration(&self.interval)?,
            timeout: parse_duration(&self.timeout.clone().flatten())?,
            connect_timeout: parse_duration(&self.connect_timeout)?,
            degraded_above: parse_duration(&self.degraded_above)?,
            expect_status: self.expect_status,
            failure_threshold: self.failure_threshold.flatten(),
            recovery_threshold: self.recovery_threshold.flatten(),
            degraded_threshold: self.degraded_threshold.flatten(),
            alert_cooldown: parse_duration(&self.alert_cooldown.clone().flatten())?,
            // The API does not edit the reminder interval;
            // `merge_with_existing` carries the configured one forward.
            remind_every: None,
            settings,
            // Absent here means "keep": `merge_with_existing` carries the
            // configured one forward, and `clear_core` removes it when the
            // submission asked for that.
            scope: self.sent_scope(),
        };
        Ok((section, cleared))
    }

    /// Remove each core tuning key the submission sent as `null`, after
    /// `merge_with_existing` carried the configured ones forward: `null`
    /// means "use the default", absent means "leave it alone".
    fn clear_core(&self, section: &mut TargetSection) {
        if self.timeout == Some(None) {
            section.timeout = None;
        }
        if self.failure_threshold == Some(None) {
            section.failure_threshold = None;
        }
        if self.recovery_threshold == Some(None) {
            section.recovery_threshold = None;
        }
        if self.degraded_threshold == Some(None) {
            section.degraded_threshold = None;
        }
        if self.alert_cooldown == Some(None) {
            section.alert_cooldown = None;
        }
        // `null` and a scope that names nothing both remove the table.
        if self.scope.is_some() && self.sent_scope().is_none() {
            section.scope = None;
        }
    }
}

/// Remove each cleared field from `settings`, then prune what that emptied.
///
/// Only a metric table a field was removed from is pruned when empty, then
/// only a plugin block a metric was removed from: a hand-written empty
/// table the submission did not touch stays as it is. A cleared field that
/// is not set, or whose metric value is not a table, is a no-op.
fn clear_settings(
    settings: &mut BTreeMap<String, BTreeMap<String, toml::Value>>,
    cleared: &[ClearedKey],
) {
    for (plugin_id, metric_id, key) in cleared {
        let Some(metrics) = settings.get_mut(plugin_id) else {
            continue;
        };
        let Some(toml::Value::Table(table)) = metrics.get_mut(metric_id) else {
            continue;
        };
        if table.remove(key).is_none() {
            continue;
        }
        if table.is_empty() {
            metrics.remove(metric_id);
            if metrics.is_empty() {
                settings.remove(plugin_id);
            }
        }
    }
}

/// Text `validate_with` uses to signal a name collision.
///
/// There is no dedicated `ConfigError` variant for "a target with this name
/// already exists" — it is a `Target` error like any other validation
/// failure — but a name collision is a 409 (retryable with a different name)
/// rather than a 400 (the request itself is malformed), so it is matched on
/// message text here rather than losing that distinction.
const NAME_COLLISION: &str = "a target with this name already exists";

/// Map a config error to an HTTP response, with targets-specific special cases.
///
/// This wraps the shared `config_error_response` to handle the `NAME_COLLISION`
/// case, which is a 409 (retryable conflict) rather than a 400 (bad request).
/// The name collision is detected by matching the error message text because
/// it is a `Target` error like any other validation failure, but it needs a
/// different HTTP status to signal the client that retrying with a different
/// name will succeed.
fn response_for(endpoint: &str, err: ConfigError) -> (StatusCode, String) {
    // Check for name collision before moving the error.
    let is_name_collision = matches!(&err, ConfigError::Target(_, msg) if msg == NAME_COLLISION);

    let (mut status, body) = config_error_response(endpoint, err);

    // Name collision is a 409 (retryable), not a 400 (malformed request).
    if is_name_collision {
        status = StatusCode::CONFLICT;
    }

    (status, body)
}

/// After a config write and reload, check whether the target we just wrote
/// actually started.
///
/// A write can pass validation and land on disk yet still not take effect:
/// the process may be shutting down, or the metrics may fail to build even
/// though `validate_with`'s dry run built them a moment earlier (a factory
/// whose answer changed in between). A build the dry run already refused
/// never reaches the write. Silently returning 200 in that case would tell
/// the operator their target is monitored when it is not — the exact failure mode this
/// product exists to prevent. Returns `Ok(())` when the name is not present in
/// `failed` at all, which covers both "started fine" and "this was a delete,
/// so absence is success."
///
/// The two `ApplyFailure` variants get different, retry-informing statuses:
/// `ShuttingDown` is 503 (the same request will very likely succeed once the
/// daemon is back up), `MetricBuild` is 502 (retrying the identical
/// request produces the identical failure; the operator must change
/// something first). Matched on the typed variant, not a string, so a future
/// change to `ApplyFailure::ShuttingDown`'s `Display` wording cannot silently
/// turn every 503 into a 502.
fn check_applied(
    endpoint: &str,
    name: &str,
    report: &crate::supervisor::ApplyReport,
) -> Result<(), (StatusCode, String)> {
    use crate::supervisor::ApplyFailure;

    let Some((_, reason)) = report.failed.iter().find(|(n, _)| n == name) else {
        return Ok(());
    };

    match reason {
        ApplyFailure::ShuttingDown => {
            warn!(
                endpoint,
                target = name,
                "write saved but not applied; daemon is shutting down"
            );
            Err((
                StatusCode::SERVICE_UNAVAILABLE,
                format!("target '{name}' was saved but the daemon is shutting down; retry shortly"),
            ))
        }
        ApplyFailure::MetricBuild(msg) => {
            error!(endpoint, target = name, error = %msg, "target written but its metric prober could not be built");
            Err((
                StatusCode::BAD_GATEWAY,
                format!("target '{name}' was written but could not be started: {msg}"),
            ))
        }
    }
}

/// A new heartbeat token, as the text the config file stores.
///
/// A failure of the OS RNG is a 500: the request was fine. The log names
/// the target and the RNG's error, and there is no token to leak.
fn mint_token(endpoint: &str, name: &str) -> Result<String, (StatusCode, String)> {
    match HeartbeatToken::mint() {
        Ok(token) => Ok(token.as_secret().to_string()),
        Err(e) => {
            error!(endpoint, target = name, error = %e, "heartbeat token not minted");
            Err((StatusCode::INTERNAL_SERVER_ERROR, MINT_FAILED.into()))
        }
    }
}

/// Validate a proposed config before any write.
///
/// Loads the on-disk config, applies the proposed change in memory, and runs
/// the real validator. The file is only written if this passes.
///
/// Only an error naming the target being written is returned. `into_targets`
/// validates every `[[target]]` in the file, so a pre-existing, hand-written
/// broken target elsewhere in the config would otherwise fail every unrelated
/// write — the daemon itself tolerates exactly that config (it skips the
/// broken target with a warning and runs the rest at startup), so refusing an
/// unrelated write over it would contradict the "a config the GUI writes must
/// be one the daemon would accept on a cold boot" contract: the daemon does
/// accept it. A pre-existing error in another target is the daemon's business
/// at boot, not a reason to refuse this write.
///
/// A scope gets two more checks than loading gives it
/// (`scope_save_problem`): the daemon would load such a scope without a
/// word and then check nothing, or less than the operator wrote. They apply
/// to the scope the write would leave, sent or carried forward, on a
/// website or host target.
///
/// Last, the target's metrics are built as a dry run
/// (`Supervisor::check_build`), so a setting a plugin's `prepare` refuses
/// is a 400 here rather than a file that holds it and a target that does
/// not start.
async fn validate_with(
    state: &AppState,
    section: &TargetSection,
    replacing: Option<&str>,
) -> Result<(), ConfigError> {
    let mut config = Config::load(&state.config_path)?;
    // The writer edits a section where it stands, so the edited section
    // keeps its place in file order here too: `into_targets` keeps the
    // first section that holds a name or a token, and an edit must be
    // judged the way the daemon will judge the written file.
    let at = replacing.and_then(|old| config.target.iter().position(|t| t.name == old));
    if config
        .target
        .iter()
        .enumerate()
        .any(|(i, t)| Some(i) != at && t.name == section.name)
    {
        return Err(ConfigError::Target(
            section.name.clone(),
            NAME_COLLISION.into(),
        ));
    }
    match at.and_then(|i| config.target.get_mut(i)) {
        Some(slot) => *slot = section.clone(),
        None => config.target.push(section.clone()),
    }
    // A rename carries along the scopes that name it as their exporter
    // (`rename_target`), so judge the file with their exporters already
    // following it.
    if let Some(old) = replacing.filter(|old| *old != section.name) {
        for t in &mut config.target {
            follow_rename(&mut t.scope, old, &section.name);
        }
    }

    let (targets, errors) = config.into_targets();
    if let Some(e) = errors
        .into_iter()
        .find(|e| matches!(e, ConfigError::Target(name, _) if name == &section.name))
    {
        return Err(e);
    }
    // Not for a heartbeat target: it is never diagnosed, and its form has
    // no scope group, so a scope it carries (kept when a website became a
    // heartbeat, or written by hand) could not be put right from the
    // dashboard and every later save of it would be refused.
    if section.heartbeat.is_none() {
        if let Some(message) = section
            .scope
            .as_ref()
            .and_then(|scope| scope_save_problem(scope, &targets))
        {
            return Err(ConfigError::Target(section.name.clone(), message));
        }
    }
    // Every target, heartbeat included: a save BEACON could not start is
    // refused before anything is written. The supervisor's own factory
    // judges it, so the rules stay the plugins'; only this target is
    // judged, so one elsewhere that cannot be built blocks nothing.
    match targets.iter().find(|t| t.name == section.name) {
        Some(target) => state
            .supervisor
            .check_build(target)
            .map_err(|message| ConfigError::Target(section.name.clone(), message)),
        None => Ok(()),
    }
}

/// Point `scope`'s `exporter` at `new` when it names `old`, ignoring
/// surrounding spaces as the loader does.
fn follow_rename(scope: &mut Option<ScopeSection>, old: &str, new: &str) {
    if let Some(scope) = scope {
        if scope.exporter.as_deref().map(str::trim) == Some(old) {
            scope.exporter = Some(new.to_string());
        }
    }
}

/// Fill omitted fields from the target's existing configuration.
///
/// A PUT that carries only the fields the operator changed must not silently
/// revert everything else to defaults: those values are the customer's
/// alerting thresholds, and quietly changing them alters when they get paged.
fn merge_with_existing(mut section: TargetSection, existing: &TargetSection) -> TargetSection {
    section.interval = section.interval.or(existing.interval);
    section.timeout = section.timeout.or(existing.timeout);
    section.connect_timeout = section.connect_timeout.or(existing.connect_timeout);
    section.degraded_above = section.degraded_above.or(existing.degraded_above);
    section.expect_status = section.expect_status.or(existing.expect_status);
    section.failure_threshold = section.failure_threshold.or(existing.failure_threshold);
    section.recovery_threshold = section.recovery_threshold.or(existing.recovery_threshold);
    section.degraded_threshold = section.degraded_threshold.or(existing.degraded_threshold);
    section.alert_cooldown = section.alert_cooldown.or(existing.alert_cooldown);
    // The API never edits `remind_every`; the configured one is kept (the
    // writer leaves the key on disk alone).
    section.remind_every = section.remind_every.or(existing.remind_every);
    // A submission with no `scope` keeps the configured one; the writer
    // then finds nothing in the table to change.
    section.scope = section.scope.or_else(|| existing.scope.clone());
    // Merge `settings` per plugin id, per metric id, AND per key within a
    // metric's TOML table -- not all-or-nothing at any of those levels. A
    // key the submission omits is kept; a key it sends as `null` is removed
    // afterwards by `clear_settings` (and a core key by `clear_core`), so the
    // default applies. The settings form (ui/src/settings-form.ts) never
    // collects a blank field (see `collect`'s early `continue` on
    // `raw === ""`): a blank field that had a configured value is reported
    // by `nulls()` and sent as `null` ("A blank field uses the default
    // shown", targets.ts), and one whose config never loaded is left out.
    // So a submission naming "web-vitals" is NOT guaranteed to carry every
    // field that plugin's schema declares, and this per-key merge is what
    // keeps every key the submission did not send.
    //
    // `settings` is `plugin_id -> metric_id -> toml::Value`, where each
    // `toml::Value` is normally a `Table` of that metric's own fields (e.g.
    // `warn_days`, `critical_days`, `interval` for `web-vitals.tls`) -- see
    // `TlsConfig`'s `Deserialize` in crates/plugin-web-vitals. Three levels,
    // each filling in only what the submission omitted at that level:
    //   - a plugin id absent from `section.settings` entirely -> carry the
    //     whole existing plugin block forward (unrelated plugin, or this
    //     plugin's form wasn't rendered/submitted at all);
    //   - a metric id absent from a plugin block that IS present -> carry
    //     that metric's whole existing value forward (a plugin with
    //     settings for more than one metric, only one of which was edited);
    //   - a key absent from a metric's TOML table -> carry that key's
    //     existing value forward (the actual bug this fixes: filling in
    //     `warn_days` alone must not silently drop `critical_days`,
    //     `interval`, or any hand-written key the schema doesn't even know
    //     about). If either side is not a table (a malformed hand-edit, or a
    //     plugin whose metric config is not table-shaped), the submitted
    //     value wins outright rather than attempting a per-key merge that
    //     does not apply.
    for (plugin_id, existing_plugin_settings) in &existing.settings {
        let submitted_plugin_settings = section.settings.entry(plugin_id.clone()).or_default();
        for (metric_id, existing_metric_value) in existing_plugin_settings {
            match submitted_plugin_settings.entry(metric_id.clone()) {
                std::collections::btree_map::Entry::Vacant(v) => {
                    v.insert(existing_metric_value.clone());
                }
                std::collections::btree_map::Entry::Occupied(mut o) => {
                    let (Some(existing_table), Some(submitted_table)) =
                        (existing_metric_value.as_table(), o.get().as_table())
                    else {
                        // Not table-shaped on one side or the other: no
                        // per-key merge is possible, so leave the
                        // submission's value as the whole answer for this
                        // metric.
                        continue;
                    };
                    let mut merged = submitted_table.clone();
                    for (key, existing_value) in existing_table {
                        merged
                            .entry(key.clone())
                            .or_insert_with(|| existing_value.clone());
                    }
                    *o.get_mut() = toml::Value::Table(merged);
                }
            }
        }
    }
    section
}

/// Add a target.
pub async fn create(
    State(state): State<AppState>,
    Json(input): Json<TargetInput>,
) -> Result<StatusCode, (StatusCode, String)> {
    input
        .check_address()
        .map_err(|e| response_for("POST /api/targets", e))?;
    if !input.names_an_address() {
        return Err(response_for("POST /api/targets", input.no_address()));
    }
    // A create has nothing to clear: `null` settings fields are dropped.
    let (mut section, _cleared) = input
        .to_section()
        .map_err(|e| response_for("POST /api/targets", e))?;
    if input.wants_heartbeat() {
        section.heartbeat = Some(mint_token("POST /api/targets", &section.name)?);
    }

    // Held from reading the config through the reload, so a concurrent edit
    // waits and then applies on top of this one.
    let held = state.writer.lock().await;
    validate_with(&state, &section, None)
        .await
        .map_err(|e| response_for("POST /api/targets", e))?;

    let mtime = state
        .writer
        .mtime()
        .map_err(|e| response_for("POST /api/targets", e))?;
    state
        .writer
        .upsert_target(mtime, &section)
        .map_err(|e| response_for("POST /api/targets", e))?;

    let report = reload(&state, &held)
        .await
        .map_err(|e| response_for("POST /api/targets", e))?;
    check_applied("POST /api/targets", &section.name, &report)?;
    Ok(StatusCode::OK)
}

/// Replace a target.
pub async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<TargetInput>,
) -> Result<StatusCode, (StatusCode, String)> {
    input
        .check_address()
        .map_err(|e| response_for("PUT /api/targets/{id}", e))?;
    let (mut section, cleared) = input
        .to_section()
        .map_err(|e| response_for("PUT /api/targets/{id}", e))?;

    // Merge onto the target being renamed FROM: `id` is the name in the URL,
    // which is the pre-edit identity even when the request also changes the
    // name. A PUT that omits a field means "leave this alone," not "reset it
    // to the default" — see `merge_with_existing`; a core key sent as `null`
    // is removed, so the default applies — see `clear_core`. That includes
    // the address: with none of `url`, `host` and `heartbeat: true` sent,
    // the section keeps its configured URL (which the form cannot send
    // back, because the config view redacts it), its host, with the port
    // replaced when one is sent and removed on `null`, or its heartbeat
    // token. A `url` or a `host` sent is the whole new address, so a kind
    // switch drops the other kinds' keys; a `host` sent to a host target
    // keeps its port unless `port` is sent. `heartbeat: true` keeps a
    // heartbeat target's token, so every job's ping URL still works, and
    // mints one for any other target, even one whose section carries a
    // stray token.
    //
    // The config lock is held from this read through the reload, so a
    // concurrent edit waits and then merges onto this one's result.
    let held = state.writer.lock().await;
    let existing_config =
        Config::load(&state.config_path).map_err(|e| response_for("PUT /api/targets/{id}", e))?;
    let existing = existing_config.target.iter().find(|t| t.name == id);
    if input.wants_heartbeat() {
        // Only a heartbeat section's token is one a job calls. A stray
        // `heartbeat` beside a `url` or `host` (a hand edit the daemon
        // skips) is replaced: kept, a malformed or duplicate one would
        // fail every save, and the form has no field to clear it.
        let kept = existing
            .filter(|t| t.url.is_none() && t.host.is_none())
            .and_then(|t| t.heartbeat.clone());
        section.heartbeat = match kept {
            Some(token) => Some(token),
            None => Some(mint_token("PUT /api/targets/{id}", &section.name)?),
        };
    }
    match existing {
        Some(existing) => {
            if !input.names_an_address() {
                section.url = existing.url.clone();
                if existing.url.is_some() {
                    // A URL carries its own port, so a stray `host`, `port`
                    // or `heartbeat` beside it (a hand edit the daemon
                    // skips) is dropped: the Website form has no field to
                    // clear it.
                    section.host = None;
                    section.port = None;
                } else if existing.host.is_some() {
                    // The same for a stray `heartbeat` beside a host: the
                    // config view shows this section as a host.
                    section.host = existing.host.clone();
                    section.port = merged(input.port, existing.port);
                } else {
                    // A `port` sent to a heartbeat target is kept here so
                    // the validator rejects it, as the file would.
                    section.heartbeat = existing.heartbeat.clone();
                    section.port = merged(input.port, existing.port);
                }
            } else if input.host.is_some() && existing.url.is_none() && existing.host.is_some() {
                // A host edit of a host target: absent keeps its port.
                section.port = merged(input.port, existing.port);
            }
            section = merge_with_existing(section, existing);
            input.clear_core(&mut section);
        }
        None if !input.names_an_address() => {
            return Err(response_for("PUT /api/targets/{id}", input.no_address()));
        }
        None => {}
    }
    clear_settings(&mut section.settings, &cleared);
    // A renamed target whose own scope names it as the exporter (its
    // units run on itself) keeps naming itself.
    if id != section.name {
        follow_rename(&mut section.scope, &id, &section.name);
    }

    validate_with(&state, &section, Some(&id))
        .await
        .map_err(|e| response_for("PUT /api/targets/{id}", e))?;

    let mtime = state
        .writer
        .mtime()
        .map_err(|e| response_for("PUT /api/targets/{id}", e))?;
    if id != section.name {
        // A rename must be one atomic write: the id derives from the name, so
        // the old row no longer applies, but doing "remove, then upsert" as
        // two separate writes leaves a window where a failure of the second
        // write loses the target entirely — gone from the file under its old
        // name, never written under its new one.
        state
            .writer
            .rename_target(mtime, &id, &section)
            .map_err(|e| response_for("PUT /api/targets/{id}", e))?;
        let old_id = crate::domain::TargetId(id.clone());
        let new_id = crate::domain::TargetId(section.name.clone());
        if let Err(e) = state.store.rename_target(&old_id, &new_id).await {
            error!(
                endpoint = "PUT /api/targets/{id}",
                from = %id,
                to = %section.name,
                error = %e,
                "could not migrate stored history for renamed target"
            );
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not migrate stored history for renamed target; see the daemon logs".into(),
            ));
        }
    } else {
        state
            .writer
            .upsert_target(mtime, &section)
            .map_err(|e| response_for("PUT /api/targets/{id}", e))?;
    }

    let report = reload(&state, &held)
        .await
        .map_err(|e| response_for("PUT /api/targets/{id}", e))?;
    check_applied("PUT /api/targets/{id}", &section.name, &report)?;
    Ok(StatusCode::OK)
}

/// Remove a target.
pub async fn delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    let held = state.writer.lock().await;
    let mtime = state
        .writer
        .mtime()
        .map_err(|e| response_for("DELETE /api/targets/{id}", e))?;
    state
        .writer
        .remove_target(mtime, &id)
        .map_err(|e| response_for("DELETE /api/targets/{id}", e))?;

    reload(&state, &held)
        .await
        .map_err(|e| response_for("DELETE /api/targets/{id}", e))?;
    Ok(StatusCode::OK)
}

/// A target as configured in its own `[[target]]` section, for the edit form.
///
/// Not resolved against `[defaults]`: an override the section does not set
/// is `null`, so the form can tell "not set" from "set to the default".
// `Debug` is written by hand below: `ping_path` carries a heartbeat token.
// A plain comment, so the generated TypeScript doc does not carry it.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TargetConfigView {
    /// The target's name; also its id.
    pub name: String,
    /// The configured URL with userinfo, query and fragment removed; `""`
    /// for a host or heartbeat target.
    pub url: String,
    /// True when `url` is not the configured URL: something was hidden.
    /// Always false for a host or heartbeat target.
    pub url_redacted: bool,
    /// The address kind, as `Address::kind` names it: `"url"`, `"host"`
    /// or `"heartbeat"`. A section the daemon skips reads as `"host"` with
    /// a `host` and no `url`, as `"heartbeat"` with a `heartbeat` and
    /// neither, else as `"url"`.
    pub kind: String,
    /// The configured host, as written; `None` for a URL target, even one
    /// whose section also carries a stray `host` (a URL names its host).
    pub host: Option<String>,
    /// The configured port; `None` when unset and for a URL target, even
    /// one whose section also carries a stray `port` (a URL carries its
    /// own port; a save from the form drops the stray key).
    pub port: Option<u16>,
    /// `"/ping/<token>"` when the section has a valid heartbeat address,
    /// else `None`. A section the daemon skips for another reason (a
    /// duplicate name or token, a zero interval, timeout or threshold)
    /// still shows its path, but that path does not check this target in
    /// until the section is fixed; `/api/status` lists only the targets
    /// that run. The only API response that carries a token (behind the
    /// API token): the operator copies it into the job.
    pub ping_path: Option<String>,
    /// Legacy target-wide probe interval, as humantime text such as "30s".
    /// It has no effect: each metric runs on its own `interval` setting, or
    /// its default. Reported so an API client can see it; the edit form
    /// does not show it, and a save keeps it.
    pub interval: Option<String>,
    /// Per-target total request timeout override, as humantime text.
    pub timeout: Option<String>,
    /// Legacy `[[target]]` TCP connect timeout, as humantime text. It has
    /// no effect: the live value is `settings.web-vitals.uptime`'s (see
    /// `Config::into_targets`). Reported so an API client can see it; the
    /// edit form does not show it, and a save keeps it.
    pub connect_timeout: Option<String>,
    /// Legacy `[[target]]` degraded-latency threshold, as humantime text.
    /// No effect, like `connect_timeout`; the live value is a plugin
    /// setting.
    pub degraded_above: Option<String>,
    /// Legacy `[[target]]` expected status code. No effect, like
    /// `connect_timeout`; the live value is a plugin setting.
    pub expect_status: Option<u16>,
    /// Per-target consecutive-failure threshold override.
    pub failure_threshold: Option<u32>,
    /// Per-target consecutive-recovery threshold override.
    pub recovery_threshold: Option<u32>,
    /// Per-target consecutive-degraded-sample threshold override.
    pub degraded_threshold: Option<u32>,
    /// Per-target minimum gap between alerts override, as humantime text.
    pub alert_cooldown: Option<String>,
    /// `[target.scope]` as written: what stands behind the target, for the
    /// cause verifier. `None` when the section has no such table. One the
    /// daemon reports (see `Config::into_targets`) still shows here, so the
    /// form can show what the file says.
    pub scope: Option<ScopeFields>,
    /// `plugin_id -> metric_id -> {field: value}`, converted from TOML.
    ///
    /// No settings field is secret today. A secret field kind added later
    /// must be redacted here, as `/api/settings` treats webhook URLs.
    #[cfg_attr(
        feature = "ts",
        ts(type = "Record<string, Record<string, Record<string, unknown>>>")
    )]
    pub settings: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
}

/// A configured URL reduced to what is safe to show, and whether anything
/// was removed.
///
/// A URL that does not parse is never echoed: it may still hold
/// credentials. Only a well-formed scheme before `://` is kept, followed by
/// `…`. The comparison is against the parsed form, so a URL the parser only
/// normalises (for example `https://example.com` gaining its `/`) is not
/// flagged as hiding anything.
fn view_url(configured: &str) -> (String, bool) {
    match url::Url::parse(configured) {
        Ok(parsed) => {
            let shown = redacted_url(&parsed);
            let hidden = shown != parsed.as_str();
            (shown, hidden)
        }
        Err(_) => {
            let scheme = configured
                .split_once("://")
                .map(|(scheme, _)| scheme)
                .filter(|scheme| {
                    let mut chars = scheme.chars();
                    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                        && chars.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                });
            let shown = match scheme {
                Some(scheme) => format!("{scheme}://…"),
                None => "…".to_string(),
            };
            (shown, true)
        }
    }
}

/// Format an optional duration as humantime text, such as "5s".
fn duration_text(d: Option<std::time::Duration>) -> Option<String> {
    d.map(|d| humantime::format_duration(d).to_string())
}

/// Every field as a derived `Debug` would print it, except `ping_path`,
/// which shows `Some("/ping/…")`: the token is a secret, as
/// `HeartbeatToken`'s own `Debug` treats it.
impl std::fmt::Debug for TargetConfigView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TargetConfigView")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("url_redacted", &self.url_redacted)
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("ping_path", &self.ping_path.as_ref().map(|_| "/ping/…"))
            .field("interval", &self.interval)
            .field("timeout", &self.timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("degraded_above", &self.degraded_above)
            .field("expect_status", &self.expect_status)
            .field("failure_threshold", &self.failure_threshold)
            .field("recovery_threshold", &self.recovery_threshold)
            .field("degraded_threshold", &self.degraded_threshold)
            .field("alert_cooldown", &self.alert_cooldown)
            .field("scope", &self.scope)
            .field("settings", &self.settings)
            .finish()
    }
}

/// Which address fields a config view shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewShape {
    Url,
    Host,
    Heartbeat,
}

impl ViewShape {
    /// The kind a section the daemon skips reads as, by the keys it has:
    /// `host` with no `url` is a host (say, a port written into it),
    /// `heartbeat` with neither is a heartbeat (say, a token of the wrong
    /// shape), and anything else, including no key, is a URL target, so
    /// the form asks for a URL.
    fn of_keys(section: &TargetSection) -> Self {
        match (&section.url, &section.host, &section.heartbeat) {
            (None, Some(_), _) => Self::Host,
            (None, None, Some(_)) => Self::Heartbeat,
            _ => Self::Url,
        }
    }

    /// The kind's name, as `Address::kind` gives it.
    fn kind(self) -> &'static str {
        match self {
            Self::Url => "url",
            Self::Host => "host",
            Self::Heartbeat => "heartbeat",
        }
    }
}

impl TargetConfigView {
    /// Build the view from a section, redacting its URL.
    ///
    /// The kind is the section's `Address::kind`, matched with no catch-all
    /// so a new address kind is a compile error here. A host or heartbeat
    /// target has no URL to show, so `url` is `""` and nothing is flagged
    /// as hidden. Only a heartbeat target has a `ping_path`.
    ///
    /// A section with no valid `Address` has its kind fall back to which
    /// keys it has (see `ViewShape::of_keys`), and it has no ping path: its
    /// token is not one BEACON answers to. A section the daemon skips for
    /// another reason (see `Config::into_targets`) keeps its ping path.
    fn from_section(section: &TargetSection) -> Result<Self, serde_json::Error> {
        let address = section_address(section).ok();
        let (shape, ping_path) = match &address {
            Some(Address::Url(_)) => (ViewShape::Url, None),
            Some(Address::Host { .. }) => (ViewShape::Host, None),
            Some(Address::Heartbeat { token }) => (
                ViewShape::Heartbeat,
                Some(format!("/ping/{}", token.as_secret())),
            ),
            None => (ViewShape::of_keys(section), None),
        };
        let kind = match &address {
            Some(address) => address.kind(),
            None => shape.kind(),
        };
        let is_host = shape == ViewShape::Host;
        let (url, url_redacted) = match shape {
            ViewShape::Url => view_url(section.url.as_deref().unwrap_or_default()),
            ViewShape::Host | ViewShape::Heartbeat => (String::new(), false),
        };
        let settings = section
            .settings
            .iter()
            .map(|(plugin_id, metrics)| {
                let metrics = metrics
                    .iter()
                    .map(|(metric_id, value)| Ok((metric_id.clone(), serde_json::to_value(value)?)))
                    .collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
                Ok((plugin_id.clone(), metrics))
            })
            .collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;

        Ok(Self {
            name: section.name.clone(),
            url,
            url_redacted,
            kind: kind.to_string(),
            host: if is_host { section.host.clone() } else { None },
            port: if is_host { section.port } else { None },
            ping_path,
            interval: duration_text(section.interval),
            timeout: duration_text(section.timeout),
            connect_timeout: duration_text(section.connect_timeout),
            degraded_above: duration_text(section.degraded_above),
            expect_status: section.expect_status,
            failure_threshold: section.failure_threshold,
            recovery_threshold: section.recovery_threshold,
            degraded_threshold: section.degraded_threshold,
            alert_cooldown: duration_text(section.alert_cooldown),
            scope: section.scope.as_ref().map(ScopeFields::of),
            settings,
        })
    }
}

/// Read one target as configured, for the edit form.
///
/// Read from the config file, not the running targets, so a target the
/// daemon skipped (an invalid URL, say) can still be opened and fixed. An
/// unknown name is the JSON 404.
pub async fn config(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    const ENDPOINT: &str = "GET /api/targets/{id}/config";

    let config = match Config::load(&state.config_path) {
        Ok(config) => config,
        Err(e) => return config_error_response(ENDPOINT, e).into_response(),
    };
    let Some(section) = config.target.iter().find(|t| t.name == id) else {
        return json_not_found();
    };
    match TargetConfigView::from_section(section) {
        Ok(view) => Json(view).into_response(),
        Err(e) => {
            error!(endpoint = ENDPOINT, target = %id, error = %e, "settings did not convert to JSON");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error; see the daemon logs",
            )
                .into_response()
        }
    }
}
