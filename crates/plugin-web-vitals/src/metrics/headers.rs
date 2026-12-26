//! Security headers: the response a visitor gets, checked for the headers
//! and cookie flags a silent deploy can drop.
//!
//! Rationale (spec §4, row 2.2): a deploy that loses HSTS or a cookie's
//! `Secure` flag breaks nothing a visitor sees, so nothing else notices.
//! `headers` judges the final response of `perf`'s latest fetch through the
//! shared [`Fetcher`], so while `perf` runs at least as often as `headers`
//! (the default) it asks the site for nothing, and it fetches for itself
//! only when `perf` has nothing recent enough. Like
//! `perf`, it owns no outage: a site that gives no response is Skipped
//! here and is `uptime`'s to report.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use serde::Deserialize;

use super::fetch::{FetchFailure, FetchReport, Fetcher};
use super::perf::{perf_interval, perf_settings};
use super::{because, host};

/// Sample names: one per check, then `score`. `hsts` appears only when the
/// final response was served over https.
const SAMPLES: &[Sample] = &[
    Sample::new("hsts", Unit::Check, "Strict-Transport-Security"),
    Sample::new("csp", Unit::Check, "Content-Security-Policy"),
    Sample::new("nosniff", Unit::Check, "X-Content-Type-Options"),
    Sample::new("referrer_policy", Unit::Check, "Referrer-Policy"),
    Sample::new("frame_options", Unit::Check, "X-Frame-Options"),
    Sample::new("secure_cookies", Unit::Check, "Secure cookies"),
    Sample::new("score", Unit::Percent, "Score"),
];

/// The shortest HSTS `max-age` that passes: 180 days, in seconds.
const HSTS_MIN_MAX_AGE: u64 = 15_552_000;

/// One security check on a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Hsts,
    Csp,
    Nosniff,
    ReferrerPolicy,
    FrameOptions,
    SecureCookies,
}

impl Check {
    /// Every check, in the order results and samples list them.
    pub const ALL: [Check; 6] = [
        Check::Hsts,
        Check::Csp,
        Check::Nosniff,
        Check::ReferrerPolicy,
        Check::FrameOptions,
        Check::SecureCookies,
    ];

    /// The check's sample and settings name.
    pub fn name(self) -> &'static str {
        match self {
            Check::Hsts => "hsts",
            Check::Csp => "csp",
            Check::Nosniff => "nosniff",
            Check::ReferrerPolicy => "referrer_policy",
            Check::FrameOptions => "frame_options",
            Check::SecureCookies => "secure_cookies",
        }
    }

    /// The check's human label: the header it checks, read from its
    /// sample's declaration in [`SAMPLES`] so the two cannot drift.
    pub fn label(self) -> &'static str {
        SAMPLES
            .iter()
            .find(|s| s.name == self.name())
            .map_or(self.name(), |s| s.label)
    }

    /// The check named `name`, exactly as [`Check::name`] spells it.
    pub fn parse(name: &str) -> Option<Check> {
        Check::ALL.into_iter().find(|c| c.name() == name)
    }

    /// Whether the check means anything for this scheme: HSTS is ignored
    /// by browsers on plain http, so it is judged only on https.
    fn applies(self, https: bool) -> bool {
        self != Check::Hsts || https
    }

    fn passes(self, headers: &http::HeaderMap, https: bool) -> bool {
        match self {
            Check::Hsts => hsts_passes(headers),
            Check::Csp => headers.contains_key(http::header::CONTENT_SECURITY_POLICY),
            Check::Nosniff => headers
                .get(http::header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("nosniff")),
            Check::ReferrerPolicy => headers.contains_key(http::header::REFERRER_POLICY),
            Check::FrameOptions => {
                headers.contains_key(http::header::X_FRAME_OPTIONS)
                    || headers
                        .get_all(http::header::CONTENT_SECURITY_POLICY)
                        .iter()
                        .any(|v| has_frame_ancestors(&String::from_utf8_lossy(v.as_bytes())))
            }
            Check::SecureCookies => headers
                .get_all(http::header::SET_COOKIE)
                .iter()
                .all(|v| cookie_is_secure(&String::from_utf8_lossy(v.as_bytes()), https)),
        }
    }
}

/// The first `Strict-Transport-Security` header (the only one a browser
/// honours) has a `max-age` of at least 180 days.
fn hsts_passes(headers: &http::HeaderMap) -> bool {
    let Some(value) = headers
        .get(http::header::STRICT_TRANSPORT_SECURITY)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    value.split(';').any(|directive| {
        let Some((name, age)) = directive.split_once('=') else {
            return false;
        };
        name.trim().eq_ignore_ascii_case("max-age")
            && age
                .trim()
                .trim_matches('"')
                .parse::<u64>()
                .is_ok_and(|age| age >= HSTS_MIN_MAX_AGE)
    })
}

/// A CSP value has a `frame-ancestors` directive (names are
/// case-insensitive). One header can carry several policies joined by
/// `,` (CSP3, or a proxy folding two lines), so directives are split on
/// `,` as well as `;`; no source expression contains either.
fn has_frame_ancestors(csp: &str) -> bool {
    csp.split([',', ';']).any(|directive| {
        directive
            .split_whitespace()
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("frame-ancestors"))
    })
}

/// One `Set-Cookie` value carries `HttpOnly`, and `Secure` on https.
/// Attributes follow the first `;`; the name=value pair before it is not
/// an attribute, so a cookie named `Secure` does not count as one.
fn cookie_is_secure(set_cookie: &str, https: bool) -> bool {
    let has = |attribute: &str| {
        set_cookie.split(';').skip(1).any(|a| {
            a.split('=')
                .next()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case(attribute))
        })
    };
    has("httponly") && (!https || has("secure"))
}

/// Every applicable check's result, and the score over the required ones.
#[derive(Debug, Clone, PartialEq)]
pub struct Evaluation {
    /// Each applicable check, required or not, in [`Check::ALL`] order.
    pub results: Vec<(Check, bool)>,
    /// The percentage of required, applicable checks passed; 100 with none.
    pub score: f64,
}

impl Evaluation {
    /// Whether any required, applicable check failed.
    fn a_required_check_failed(&self, required: &[Check]) -> bool {
        self.results
            .iter()
            .any(|(c, ok)| !ok && required.contains(c))
    }
}

/// Judge `headers`, a final response served over https (or not), against
/// every applicable check, scoring only `required` ones.
pub fn evaluate(headers: &http::HeaderMap, https: bool, required: &[Check]) -> Evaluation {
    let results: Vec<(Check, bool)> = Check::ALL
        .into_iter()
        .filter(|c| c.applies(https))
        .map(|c| (c, c.passes(headers, https)))
        .collect();
    let scored: Vec<bool> = results
        .iter()
        .filter(|(c, _)| required.contains(c))
        .map(|(_, ok)| *ok)
        .collect();
    let score = if scored.is_empty() {
        100.0
    } else {
        let passed = scored.iter().filter(|ok| **ok).count();
        passed as f64 * 100.0 / scored.len() as f64
    };
    Evaluation { results, score }
}

/// Judge `report`'s final response by the scheme it was served over, not
/// the target's: with `follow_redirects`, an http target can land on an
/// https page (whose HSTS and `Secure` cookies must be checked) and an
/// https target on a plain-http one (where HSTS means nothing).
fn evaluate_report(report: &FetchReport, required: &[Check]) -> Evaluation {
    evaluate(&report.headers, report.url.scheme() == "https", required)
}

/// Per-target configuration, deserialised from
/// `[target.settings.web-vitals.headers]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HeadersConfig {
    /// How often to judge the headers.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Comma-separated check names that count towards the score and the
    /// Degraded verdict. Default: all six on HTTPS, none (advisory-only) on
    /// plain HTTP.
    pub required: Option<String>,
    /// A score (0–100) below which the target is Down. Unset by default:
    /// a missing header is Degraded until the operator sets a floor.
    pub down_below: Option<f64>,
}

impl Default for HeadersConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(3600),
            required: None,
            down_below: None,
        }
    }
}

impl HeadersConfig {
    /// Validate `required` whenever it is explicitly set.
    pub fn validate_required(&self) -> Result<(), String> {
        if let Some(raw) = &self.required {
            parse_required(raw)?;
        }
        Ok(())
    }

    /// `required` as checks for a response served over `https`.
    ///
    /// `Some(raw)` is enforced on both schemes (an empty string means none).
    /// `None` requires all six on HTTPS and none on plain HTTP, where the
    /// checks are advisory-only.
    pub fn required_checks(&self, https: bool) -> Result<Vec<Check>, String> {
        match &self.required {
            Some(raw) => parse_required(raw),
            None if https => Ok(Check::ALL.to_vec()),
            None => Ok(Vec::new()),
        }
    }
}

/// Parse comma-separated check names. An empty entry (a trailing comma) is
/// skipped; an unknown name is an error naming the valid ones.
fn parse_required(raw: &str) -> Result<Vec<Check>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| {
            Check::parse(name).ok_or_else(|| {
                format!(
                    "unknown header check \"{name}\"; valid: {}",
                    Check::ALL.map(Check::name).join(", ")
                )
            })
        })
        .collect()
}

/// This target's `headers` settings, falling back to defaults.
///
/// A malformed settings block warns and falls back rather than failing the
/// probe, as in `perf.rs`: one operator typo must not stop a site being
/// measured.
fn headers_settings(target: &Target) -> HeadersConfig {
    match target.metric_settings("web-vitals", "headers") {
        Some(value) => match value.clone().try_into() {
            Ok(config) => config,
            Err(e) => {
                tracing::warn!(
                    target = %target.name,
                    error = %e,
                    "invalid [target.settings.web-vitals.headers]; using defaults"
                );
                HeadersConfig::default()
            }
        },
        None => HeadersConfig::default(),
    }
}

/// `headers`' resolved interval for `target`: its per-target override, or
/// the 1h default.
fn headers_interval(target: &Target) -> Duration {
    target.resolve_metric_interval("web-vitals", "headers", HeadersConfig::default().interval)
}

/// The verdict on one evaluation: Down under `down_below`, else Degraded
/// when a required check failed, else Up.
///
/// Down is a failed check naming the score and the floor it fell under;
/// the per-check samples say which headers are missing.
fn verdict(evaluation: &Evaluation, required: &[Check], down_below: Option<f64>) -> Outcome {
    if let Some(floor) = down_below.filter(|floor| evaluation.score < *floor) {
        Outcome::Down {
            reason: DownReason::Check(format!(
                "security header score {:.0} is under the floor of {floor:.0}",
                evaluation.score
            )),
        }
    } else if evaluation.a_required_check_failed(required) {
        let failing: Vec<&str> = evaluation
            .results
            .iter()
            .filter(|(check, ok)| !ok && required.contains(check))
            .map(|(check, _)| check.label())
            .collect();
        Outcome::Degraded {
            status: 0,
            reason: Some(format!(
                "required security headers failing: {}",
                failing.join(", ")
            )),
        }
    } else {
        Outcome::Up { status: 0 }
    }
}

/// Judges security headers on the plugin's shared [`Fetcher`].
///
/// One `HeadersMetric` serves every target, so per-target settings are
/// read from the `Target` on each probe, never baked in at construction.
#[derive(Debug)]
pub struct HeadersMetric {
    fetcher: Arc<Fetcher>,
}

impl HeadersMetric {
    pub fn new(fetcher: Arc<Fetcher>) -> Self {
        Self { fetcher }
    }
}

#[async_trait]
impl Metric for HeadersMetric {
    fn id(&self) -> &str {
        "headers"
    }

    /// The default cadence, 1h. A per-target `interval` override is applied
    /// by the metric factory through `Target::resolve_metric_interval`.
    fn interval(&self) -> Duration {
        HeadersConfig::default().interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// Drop this target's slot in the shared [`Fetcher`]. `perf` and
    /// `headers` both call it; the second call finds nothing to drop.
    fn forget(&self, target: &TargetId) {
        self.fetcher.forget(target);
    }

    /// URL targets only: a host has no web page to fetch.
    fn applies_to(&self, target: &Target) -> bool {
        target.url().is_some()
    }

    /// Rejects a target with no URL, and an unknown check name in
    /// `required`, naming the valid ones.
    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        super::url_or_reject(target)?;
        headers_settings(target)
            .validate_required()
            .map_err(PrepareError)
    }

    /// Judges `perf`'s fetch if it completed within the shorter of `perf`'s
    /// and `headers`' own interval, plus 10%, else fetches with `perf`'s
    /// redirect setting, so both metrics ask for the same request. The
    /// shorter interval: with `perf` overridden to hours, an hourly
    /// `headers` must not re-judge a fetch hours old (Review Focus 4).
    /// With the defaults (`perf` 60s, `headers` 1h) that is `perf`'s, so
    /// while `perf` runs `headers` asks the site for nothing.
    async fn probe(&self, target: &Target) -> Measurement {
        let config = headers_settings(target);
        if let Err(e) = config.validate_required() {
            return Measurement {
                outcome: Outcome::Unmeasured {
                    reason: format!("{e}; prepare() should have rejected this target"),
                },
                latency: None,
                samples: Vec::new(),
            };
        }
        let fetched = self
            .fetcher
            .fetch_recent(
                target,
                perf_settings(target).follow_redirects,
                perf_interval(target)
                    .min(headers_interval(target))
                    .mul_f64(1.1),
            )
            .await;
        match fetched {
            Ok(report) => {
                let required = match config.required_checks(report.url.scheme() == "https") {
                    Ok(r) => r,
                    Err(e) => {
                        return Measurement {
                            outcome: Outcome::Unmeasured {
                                reason: format!("{e}; prepare() should have rejected this target"),
                            },
                            latency: None,
                            samples: Vec::new(),
                        }
                    }
                };
                let evaluation = evaluate_report(&report, &required);
                let mut samples: Vec<(String, f64)> = evaluation
                    .results
                    .iter()
                    .map(|(c, ok)| (c.name().to_string(), if *ok { 1.0 } else { 0.0 }))
                    .collect();
                samples.push(("score".to_string(), evaluation.score));
                Measurement {
                    outcome: verdict(&evaluation, &required, config.down_below),
                    // The fetch's timing is perf's to report; headers
                    // measures content, not time.
                    latency: None,
                    samples,
                }
            }
            Err(FetchFailure::NoResponse(r)) => Measurement {
                outcome: Outcome::Skipped {
                    reason: format!("no response: {r}"),
                },
                latency: None,
                samples: Vec::new(),
            },
            Err(FetchFailure::Beacon(r)) => Measurement {
                outcome: Outcome::Unmeasured { reason: r },
                latency: None,
                samples: Vec::new(),
            },
        }
    }

    /// Names the security headers and, for Down, the check that failed.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let host = host(target);
        Some(match facts.change {
            AlertChange::Down => because(format!("Security headers for {host}"), facts.reason),
            AlertChange::Recovered => {
                format!("Security headers for {host} are back above the floor")
            }
            AlertChange::Degraded => {
                format!("Security headers for {host} are missing a required check")
            }
            AlertChange::Improved => format!("Security headers for {host} pass again"),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use http::HeaderMap;

    fn map(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(
                http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        h
    }

    fn all() -> Vec<Check> {
        vec![
            Check::Hsts,
            Check::Csp,
            Check::Nosniff,
            Check::ReferrerPolicy,
            Check::FrameOptions,
            Check::SecureCookies,
        ]
    }

    #[test]
    fn a_complete_https_response_passes_every_check() {
        let h = map(&[
            (
                "strict-transport-security",
                "max-age=31536000; includeSubDomains",
            ),
            ("content-security-policy", "default-src 'self'"),
            ("x-content-type-options", "NoSniff"),
            ("referrer-policy", "no-referrer"),
            ("x-frame-options", "DENY"),
            ("set-cookie", "sid=1; Secure; HttpOnly"),
        ]);
        let e = evaluate(&h, true, &all());
        assert!(e.results.iter().all(|(_, ok)| *ok), "{:?}", e.results);
        assert_eq!(e.score, 100.0);
    }

    #[test]
    fn a_short_hsts_and_an_insecure_cookie_fail() {
        let h = map(&[
            ("strict-transport-security", "max-age=86400"),
            ("set-cookie", "sid=1; HttpOnly"),
        ]);
        let e = evaluate(&h, true, &all());
        let failed: Vec<&str> = e
            .results
            .iter()
            .filter(|(_, ok)| !ok)
            .map(|(c, _)| c.name())
            .collect();
        assert!(
            failed.contains(&"hsts") && failed.contains(&"secure_cookies"),
            "{failed:?}"
        );
    }

    #[test]
    fn hsts_does_not_apply_to_plain_http_and_csp_frame_ancestors_counts_as_frame_options() {
        let h = map(&[("content-security-policy", "frame-ancestors 'none'")]);
        let e = evaluate(&h, false, &all());
        assert!(
            !e.results.iter().any(|(c, _)| *c == Check::Hsts),
            "HSTS is not applicable on http"
        );
        assert!(e
            .results
            .iter()
            .any(|(c, ok)| *c == Check::FrameOptions && *ok));
    }

    #[test]
    fn frame_ancestors_in_a_later_comma_joined_csp_policy_counts_as_frame_options() {
        // Two CSP lines folded into one by a proxy: CSP3 separates the
        // policies with ',', so `frame-ancestors` starts a directive.
        let h = map(&[(
            "content-security-policy",
            "default-src 'self', frame-ancestors 'none'",
        )]);
        let e = evaluate(&h, false, &all());
        assert!(
            e.results
                .iter()
                .any(|(c, ok)| *c == Check::FrameOptions && *ok),
            "{:?}",
            e.results
        );
    }

    #[test]
    fn a_score_under_down_below_is_down_and_without_a_floor_is_degraded() {
        let required = [Check::Csp, Check::Nosniff];
        let e = evaluate(&map(&[]), false, &required);
        assert_eq!(e.score, 0.0);
        assert_eq!(
            verdict(&e, &required, Some(50.0)),
            Outcome::Down {
                reason: DownReason::Check(format!(
                    "security header score {:.0} is under the floor of 50",
                    e.score
                ))
            }
        );
        {
            let o = verdict(&e, &required, None);
            assert!(
                matches!(&o, Outcome::Degraded { status: 0, reason: Some(r) } if r.starts_with("required security headers failing: ")),
                "{o:?}"
            );
        }
    }

    /// A Degraded reason names each failing required check by its header,
    /// in check order, not by its short setting name.
    #[test]
    fn a_degraded_reason_names_the_headers() {
        let h = map(&[
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "no-referrer"),
            ("x-frame-options", "DENY"),
            ("set-cookie", "sid=1; Secure; HttpOnly"),
        ]);
        let e = evaluate(&h, true, &all());
        assert_eq!(
            verdict(&e, &all(), None),
            Outcome::Degraded {
                status: 0,
                reason: Some(
                    "required security headers failing: Strict-Transport-Security, \
                     Content-Security-Policy"
                        .to_string()
                ),
            }
        );
    }

    /// Positive control: the Down reason names the score and floor, as before.
    #[test]
    fn the_down_reason_is_unchanged() {
        let required = [Check::Csp, Check::Nosniff];
        let e = evaluate(&map(&[]), true, &required);
        assert_eq!(
            verdict(&e, &required, Some(50.0)),
            Outcome::Down {
                reason: DownReason::Check(
                    "security header score 0 is under the floor of 50".to_string()
                ),
            }
        );
    }

    #[test]
    fn an_unknown_required_check_is_rejected_naming_the_valid_ones() {
        let config = HeadersConfig {
            required: Some("hsts,bogus".to_string()),
            ..HeadersConfig::default()
        };
        let err = config.validate_required().unwrap_err();
        assert!(err.contains("\"bogus\""), "{err}");
        for name in Check::ALL.map(Check::name) {
            assert!(err.contains(name), "{name} missing from: {err}");
        }
    }

    /// A report whose final response came from `url` with `headers`.
    fn report(url: &str, headers: HeaderMap) -> FetchReport {
        FetchReport {
            dns: Duration::ZERO,
            connect: Duration::ZERO,
            tls: None,
            ttfb: Duration::ZERO,
            transfer: Duration::ZERO,
            total: Duration::ZERO,
            bytes: 0,
            body: bytes::Bytes::new(),
            redirects: 1,
            status: 200,
            headers,
            url: url.parse().unwrap(),
        }
    }

    /// The headers judged are the final response's, so its scheme decides
    /// HSTS and `Secure`, not the target's: an http target redirected to
    /// https must have HSTS and `Secure` cookies checked (row 2.2), and an
    /// https target redirected to plain http must not be faulted for HSTS.
    #[test]
    fn the_scheme_judged_is_the_final_responses() {
        let h = || map(&[("set-cookie", "sid=1; HttpOnly")]);
        let e = evaluate_report(&report("https://shop.example/", h()), &all());
        assert!(
            e.results.contains(&(Check::Hsts, false)),
            "HSTS is checked on the https final hop: {:?}",
            e.results
        );
        assert!(
            e.results.contains(&(Check::SecureCookies, false)),
            "a cookie without Secure fails on the https final hop: {:?}",
            e.results
        );

        let e = evaluate_report(&report("http://shop.example/", h()), &all());
        assert!(
            !e.results.iter().any(|(c, _)| *c == Check::Hsts),
            "HSTS is not applicable on a plain-http final hop: {:?}",
            e.results
        );
        assert!(e.results.contains(&(Check::SecureCookies, true)));
    }

    #[test]
    fn required_defaults_to_all_on_https_and_none_on_plain_http() {
        let config = HeadersConfig::default();
        assert_eq!(config.required_checks(true).unwrap(), all());
        assert!(config.required_checks(false).unwrap().is_empty());
    }

    #[test]
    fn explicit_required_is_enforced_on_both_schemes_and_empty_means_none() {
        let config = HeadersConfig {
            required: Some("csp,nosniff".to_string()),
            ..HeadersConfig::default()
        };
        assert_eq!(
            config.required_checks(false).unwrap(),
            vec![Check::Csp, Check::Nosniff]
        );
        assert_eq!(
            config.required_checks(true).unwrap(),
            vec![Check::Csp, Check::Nosniff]
        );
        let empty = HeadersConfig {
            required: Some(String::new()),
            ..HeadersConfig::default()
        };
        assert!(empty.required_checks(true).unwrap().is_empty());
        assert!(empty.validate_required().is_ok());
    }

    #[test]
    fn bogus_explicit_required_is_rejected_by_prepare() {
        let config = HeadersConfig {
            required: Some("bogus".to_string()),
            ..HeadersConfig::default()
        };
        assert!(config.validate_required().is_err());
    }

    #[test]
    fn no_cookies_passes_secure_cookies_and_the_score_counts_only_required_checks() {
        let e = evaluate(&map(&[]), false, &[Check::SecureCookies]);
        assert_eq!(e.score, 100.0);
        let e = evaluate(&map(&[]), false, &[Check::Csp, Check::SecureCookies]);
        assert_eq!(e.score, 50.0);
    }
}
