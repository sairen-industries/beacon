//! The `traffic` metric: request and server-error rates from a counter.
//!
//! Rationale (spec §4–§5): a host can be up, its services running and its
//! resources healthy, while the app on it answers half its requests with
//! 500s. Web apps already count their requests by status code (promhttp's
//! `http_requests_total{code}`, OpenTelemetry's
//! `http_server_request_duration_seconds_count{http_response_status_code}`,
//! nginx's exporter), so the check reads that counter from the app's own
//! metrics URL, which the operator names and which may be the exporter's.
//!
//! The counter is summed over all its series (methods, paths, handlers),
//! and the series whose status label starts with `5` are the server
//! errors, which also covers NGINX Plus's `5xx` class. A counter says
//! nothing on its own, so the rate is the change between two scrapes over
//! BEACON's clock. The error share is judged only when both scrapes carry
//! the status label and at least `min_requests` arrived between them: a
//! quiet app with one failed request of two is not half down, and plain
//! `stub_status` has no codes to judge. Without an error verdict the check
//! is Up with the rate alone.
//!
//! A first sample and a counter that went down (the app restarted) are
//! Skipped, never judged, as is a pair with more new 5xx than new
//! requests (a non-5xx series went down or vanished). A failed scrape of
//! traffic's own URL is its outage, reported as `exporter` reports its
//! own; when the URL is the exporter's (compared after parsing),
//! `exporter` reports it and traffic is Skipped, so one cause pages once.
//! Either way the pair starts again.
//! A counter the scrape does not carry is Unmeasured, naming the setting
//! to change.
//!
//! The opt-in is `[host.traffic] url` being set, not being valid, as for
//! the exporter: a mistyped URL must reach `prepare`, which refuses it
//! loudly, rather than make the check silently not apply.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{Address, DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use serde::Deserialize;
use url::Url;

use crate::metrics::common::{
    check_url, counter_reset, exporter_url, missing, no_scrape, not_prepared, outcome_only, pct,
    settings, unmeasured, waiting, PLUGIN,
};
use crate::metrics::readings::Readings;
use crate::parse::Families;
use crate::scrape::{ScrapeFailure, Scraper};

/// How often traffic is read unless the target says otherwise.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);

/// This metric's id, and its settings table's name.
const METRIC: &str = "traffic";

/// Summed counter: (total, 5xx total, whether any series carried the label).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Counts {
    pub total: f64,
    pub errors: f64,
    pub labelled: bool,
}

/// Err is the `missing` text: "no {counter} in the scrape: set traffic's counter".
///
/// A series whose value is not finite is left out: it would poison the
/// sum, and it cannot be judged anyway.
pub fn counts(families: &Families, counter: &str, status_label: &str) -> Result<Counts, String> {
    let series = families.get(counter);
    if series.is_empty() {
        return Err(format!("no {counter} in the scrape: set traffic's counter"));
    }
    let mut counts = Counts {
        total: 0.0,
        errors: 0.0,
        labelled: false,
    };
    for sample in series.iter().filter(|s| s.value.is_finite()) {
        counts.total += sample.value;
        if let Some(status) = sample.labels.get(status_label) {
            counts.labelled = true;
            if status.starts_with('5') {
                counts.errors += sample.value;
            }
        }
    }
    Ok(counts)
}

/// The measurement for two readings `elapsed` apart.
///
/// Waiting when no time passed; a counter reset when either count went
/// down, or when more 5xx than requests arrived: every 5xx series is in
/// the total too, so that pair means a non-5xx series went down or
/// vanished, and its share would be impossible. Otherwise
/// `requests_per_s`, and `error_pct` with its verdict when both readings
/// carry the status label and enough requests arrived.
pub fn verdict(
    prev: &Counts,
    cur: &Counts,
    elapsed: Duration,
    config: &TrafficConfig,
) -> Measurement {
    if elapsed.is_zero() {
        return waiting();
    }
    let requests = cur.total - prev.total;
    let errors = cur.errors - prev.errors;
    if requests < 0.0 || errors < 0.0 || errors > requests {
        return counter_reset();
    }
    let mut samples = vec![(
        "requests_per_s".to_string(),
        requests / elapsed.as_secs_f64(),
    )];
    let judged = prev.labelled && cur.labelled && requests >= f64::from(config.min_requests);
    if !judged {
        return Measurement {
            outcome: Outcome::Up { status: 0 },
            latency: None,
            samples,
        };
    }
    let error_pct = errors / requests * 100.0;
    samples.push(("error_pct".to_string(), error_pct));
    let outcome = if error_pct >= f64::from(config.error_down_pct) {
        Outcome::Down {
            reason: DownReason::Check(format!(
                "{}% of requests failed with 5xx ({errors:.0} of {requests:.0})",
                pct(error_pct)
            )),
        }
    } else if error_pct >= f64::from(config.error_degraded_pct) {
        Outcome::Degraded {
            status: 0,
            reason: Some(format!(
                "{}% of requests failed with 5xx ({errors:.0} of {requests:.0})",
                pct(error_pct)
            )),
        }
    } else {
        Outcome::Up { status: 0 }
    };
    Measurement {
        outcome,
        latency: None,
        samples,
    }
}

/// `[target.settings.host.traffic]`.
///
/// `deny_unknown_fields`: a typo'd `countr` must fail `prepare` loudly,
/// not leave the check reading a counter the operator did not mean.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TrafficConfig {
    /// The app's or nginx exporter's metrics URL; setting it turns traffic on.
    pub url: Option<String>,
    /// The request counter; `http_requests_total` by default.
    pub counter: String,
    /// The label holding the status code; `code` by default.
    pub status_label: String,
    /// Degraded at or above this 5xx %; 5 by default.
    pub error_degraded_pct: u8,
    /// Down at or above this 5xx %; 50 by default.
    pub error_down_pct: u8,
    /// Fewer requests between two scrapes give no error verdict; 20 by default.
    pub min_requests: u32,
    /// How often to scrape; 30s when unset.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
}

impl Default for TrafficConfig {
    fn default() -> Self {
        Self {
            url: None,
            counter: "http_requests_total".to_string(),
            status_label: "code".to_string(),
            error_degraded_pct: 5,
            error_down_pct: 50,
            min_requests: 20,
            interval: DEFAULT_INTERVAL,
        }
    }
}

/// `[host.traffic]` and its URL as `prepare` accepts them, or why not.
///
/// The URL is checked as the exporter's is; its errors name traffic's url.
fn config_and_url(target: &Target) -> Result<(TrafficConfig, Url), String> {
    match &target.address {
        Address::Host { .. } => {}
        Address::Url(_) | Address::Heartbeat { .. } => {
            return Err("traffic needs a host target".to_string())
        }
    }
    let config: TrafficConfig = settings(target, METRIC)?;
    let invalid = |why: &str| format!("invalid [target.settings.{PLUGIN}.{METRIC}]: {why}");
    for (key, value) in [
        ("error_degraded_pct", config.error_degraded_pct),
        ("error_down_pct", config.error_down_pct),
    ] {
        if !(1..=100).contains(&value) {
            return Err(invalid(&format!("{key} must be between 1 and 100")));
        }
    }
    if !(1..=100_000).contains(&config.min_requests) {
        return Err(invalid("min_requests must be between 1 and 100000"));
    }
    if config.counter.trim().is_empty() {
        return Err(invalid("counter must not be empty"));
    }
    if config.status_label.trim().is_empty() {
        return Err(invalid("status_label must not be empty"));
    }
    let raw = config
        .url
        .as_deref()
        .ok_or_else(|| format!("[target.settings.{PLUGIN}.{METRIC}] sets no url"))?;
    let url = check_url(raw).map_err(|e| e.replacen("exporter url", "traffic url", 1))?;
    Ok((config, url))
}

/// Whether `target` is a host target whose `[host.traffic]` sets a `url`
/// key, valid or not. A `traffic` value that is not a table counts too,
/// so `prepare` refuses it. Every address kind is named, with no `_ =>`
/// arm, so a new kind must decide here.
fn opted_in(target: &Target) -> bool {
    match &target.address {
        Address::Host { .. } => match target.metric_settings(PLUGIN, METRIC) {
            Some(toml::Value::Table(table)) => table.contains_key("url"),
            Some(_) => true,
            None => false,
        },
        Address::Url(_) => false,
        Address::Heartbeat { .. } => false,
    }
}

/// Reads request and 5xx rates from its own URL.
pub struct TrafficMetric {
    scraper: Arc<Scraper>,
    readings: Readings<Counts>,
}

impl TrafficMetric {
    pub fn new(scraper: Arc<Scraper>) -> Self {
        Self {
            scraper,
            readings: Readings::new(),
        }
    }
}

/// By hand, to name the metric without printing its readings.
impl std::fmt::Debug for TrafficMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrafficMetric").finish_non_exhaustive()
    }
}

/// The alert's `error_pct` sample, when it carries one.
fn error_pct(facts: &AlertFacts<'_>) -> Option<f64> {
    facts
        .samples
        .iter()
        .find(|(n, _)| n == "error_pct")
        .map(|(_, v)| *v)
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[
    Sample::new("requests_per_s", Unit::PerSecond, "Requests"),
    Sample::new("error_pct", Unit::Percent, "Errors"),
];

#[async_trait]
impl Metric for TrafficMetric {
    fn id(&self) -> &str {
        METRIC
    }

    fn interval(&self) -> Duration {
        DEFAULT_INTERVAL
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// A host target whose `[host.traffic]` sets a url: traffic's own
    /// opt-in, which needs no exporter.
    fn applies_to(&self, target: &Target) -> bool {
        opted_in(target)
    }

    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        config_and_url(target).map(|_| ()).map_err(PrepareError)
    }

    async fn probe(&self, target: &Target) -> Measurement {
        let (config, url) = match config_and_url(target) {
            Ok(accepted) => accepted,
            Err(e) => return not_prepared(&e),
        };
        let scrape = match self
            .scraper
            .scrape_fresh(&target.id, &url, target.timeout)
            .await
        {
            Ok(scrape) => scrape,
            Err(failure) => {
                self.readings.clear(&target.id);
                if exporter_url(target).as_ref() == Some(&url) {
                    return no_scrape();
                }
                return match failure {
                    ScrapeFailure::NoResponse(reason) => outcome_only(Outcome::Down { reason }),
                    // The scraper's text names the exporter; this URL is
                    // the app's, so the alert must point there instead.
                    ScrapeFailure::BadResponse(message) => outcome_only(Outcome::Down {
                        reason: DownReason::Check(message.replacen(
                            "the exporter answered",
                            "the metrics URL answered",
                            1,
                        )),
                    }),
                    ScrapeFailure::Beacon(message) => {
                        tracing::debug!(
                            target_name = %target.name,
                            error = %message,
                            "could not scrape traffic"
                        );
                        unmeasured(message)
                    }
                };
            }
        };
        let cur = match counts(&scrape.families, &config.counter, &config.status_label) {
            Ok(cur) => cur,
            Err(what) => {
                self.readings.clear(&target.id);
                return missing(&what);
            }
        };
        // What was summed: a new URL, counter or label is a first sample.
        let source = format!("{url} {} {}", config.counter, config.status_label);
        let Some((prev_at, prev)) = self.readings.swap(&target.id, &source, scrape.at, cur) else {
            return waiting();
        };
        // A clock stepped back reads as no time passed: wait, never judge.
        let elapsed = (scrape.at - prev_at).to_std().unwrap_or(Duration::ZERO);
        verdict(&prev, &cur, elapsed, &config)
    }

    /// `{name}: {pct}% of requests fail with 5xx` while the errors breach,
    /// from the alert's `error_pct` sample. A Down without that sample is
    /// the URL failing, and says so. A recovery from Down to Degraded is
    /// not "back to normal", so it quotes the share still failing.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let name = &target.name;
        let failing =
            |pct_value: f64| format!("{name}: {}% of requests fail with 5xx", pct(pct_value));
        Some(match facts.change {
            AlertChange::Down => match (error_pct(facts), facts.reason) {
                (Some(value), _) => failing(value),
                (None, Some(reason)) => {
                    format!("{name}: the traffic metrics URL failed ({reason})")
                }
                (None, None) => format!("{name}: the traffic metrics URL failed"),
            },
            AlertChange::Degraded => match error_pct(facts) {
                Some(value) => failing(value),
                None => format!("{name}: requests are failing with 5xx"),
            },
            AlertChange::Recovered | AlertChange::Improved => {
                let degraded_pct = settings::<TrafficConfig>(target, METRIC)
                    .map(|c| c.error_degraded_pct)
                    .unwrap_or(TrafficConfig::default().error_degraded_pct);
                match error_pct(facts) {
                    Some(value) if value >= f64::from(degraded_pct) => failing(value),
                    _ => format!("{name}: server errors are back to normal"),
                }
            }
        })
    }

    /// Drop the target's reading and its scrape slots.
    fn forget(&self, target: &TargetId) {
        self.readings.forget(target);
        self.scraper.forget(target);
    }
}
