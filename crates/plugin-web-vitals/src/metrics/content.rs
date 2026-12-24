//! Page content: the page a visitor gets, checked for the phrases it must
//! and must not contain.
//!
//! Rationale (spec §2, rows 2.6 and 11.2): a defaced page, an empty
//! template or a framework's error page served with a 200 passes every
//! other check, since uptime sees a good status and perf a fast one. So
//! `content` judges the body. It is keyword-only and opt-in: a target runs
//! it only when the operator names a phrase, which contains row 2.6's
//! false-positive risk to pages whose words the operator chose. It judges
//! the body of `perf`'s latest fetch through the shared [`Fetcher`], as
//! `headers` does, so while `perf` runs at least as often as `content`
//! (the default) it asks the site for nothing. Like `perf`, it owns no
//! outage: no response, or an error status, is Skipped here and is
//! `uptime`'s to report. It reads the HTML the server sends, so text drawn
//! by JavaScript after load is not seen.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use serde::Deserialize;

use super::fetch::{FetchFailure, FetchReport, Fetcher, BODY_CAP};
use super::perf::{perf_interval, perf_settings, PerfConfig};
use super::{because, host};

/// Sample names: `matched` (1 when Up, 0 when Down) and the `bytes` judged.
const SAMPLES: &[Sample] = &[
    Sample::new("matched", Unit::Check, "Content check"),
    Sample::new("bytes", Unit::Bytes, "Page size"),
];

/// `[target.settings.web-vitals.content]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContentConfig {
    /// Comma-separated phrases the page must contain.
    pub expect: String,
    /// Comma-separated phrases the page must not contain.
    pub forbid: String,
    /// How often to judge. 60s by default, perf's default.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
}

impl Default for ContentConfig {
    fn default() -> Self {
        Self {
            expect: String::new(),
            forbid: String::new(),
            interval: PerfConfig::default().interval,
        }
    }
}

/// Trimmed, non-empty entries of a comma-separated list.
///
/// The house convention of `headers.required` and
/// `dns.expected_addresses`: an empty entry (a trailing comma) is skipped,
/// so a phrase cannot contain a comma.
pub fn phrases(list: &str) -> Vec<String> {
    list.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// This target's content settings: `Ok(None)` with no block, `Err` naming
/// `web-vitals.content` when the block does not parse.
///
/// Unlike `perf` and `headers`, a malformed block is an error rather than
/// a fallback to defaults: the defaults check nothing, so falling back
/// would silently disable the check the operator asked for.
pub fn content_settings(target: &Target) -> Result<Option<ContentConfig>, String> {
    target
        .metric_settings("web-vitals", "content")
        .map(|value| {
            value
                .clone()
                .try_into()
                .map_err(|e| format!("invalid [target.settings.web-vitals.content]: {e}"))
        })
        .transpose()
}

/// `content`'s resolved interval for `target`: its per-target override,
/// or perf's 60s default.
fn content_interval(target: &Target) -> Duration {
    target.resolve_metric_interval("web-vitals", "content", ContentConfig::default().interval)
}

/// The verdict on one body. Case-insensitive, on the body decoded as UTF-8
/// (lossy). `truncated` adds " in its first 5 MiB" to a missing-phrase
/// reason. `status` is the final status, echoed in `Up`.
///
/// HTML entities are not decoded: a phrase is matched as the HTML writes
/// it (`Tom &amp; Jerry`, not `Tom & Jerry`). A reason quotes the phrase
/// as the operator wrote it (trimmed), never the URL.
pub fn judge(
    body: &[u8],
    truncated: bool,
    status: u16,
    expect: &[String],
    forbid: &[String],
) -> Outcome {
    let page = String::from_utf8_lossy(body).to_lowercase();
    let found = |p: &String| page.contains(&p.to_lowercase());
    if let Some(p) = expect.iter().find(|p| !found(p)) {
        let suffix = if truncated { " in its first 5 MiB" } else { "" };
        return Outcome::Down {
            reason: DownReason::Check(format!("page does not contain \"{p}\"{suffix}")),
        };
    }
    if let Some(p) = forbid.iter().find(|p| found(p)) {
        return Outcome::Down {
            reason: DownReason::Check(format!("page contains \"{p}\"")),
        };
    }
    Outcome::Up { status }
}

/// The final response's content codings other than `identity`, joined, or
/// `None` when the body arrived as sent. BEACON asks for no encoding and
/// decodes none, so a coded body cannot be searched for a phrase.
fn content_encoding(report: &FetchReport) -> Option<String> {
    let codings: Vec<String> = report
        .headers
        .get_all(http::header::CONTENT_ENCODING)
        .iter()
        .flat_map(|v| {
            String::from_utf8_lossy(v.as_bytes())
                .split(',')
                .map(|c| c.trim().to_string())
                .collect::<Vec<_>>()
        })
        .filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("identity"))
        .collect();
    (!codings.is_empty()).then(|| codings.join(", "))
}

/// A measurement with no samples and no latency.
fn bare(outcome: Outcome) -> Measurement {
    Measurement {
        outcome,
        latency: None,
        samples: Vec::new(),
    }
}

/// Judges page content on the plugin's shared [`Fetcher`].
///
/// One `ContentMetric` serves every target, so per-target settings are
/// read from the `Target` on each probe, never baked in at construction.
#[derive(Debug)]
pub struct ContentMetric {
    fetcher: Arc<Fetcher>,
}

impl ContentMetric {
    pub fn new(fetcher: Arc<Fetcher>) -> Self {
        Self { fetcher }
    }
}

#[async_trait]
impl Metric for ContentMetric {
    fn id(&self) -> &str {
        "content"
    }

    /// The default cadence, perf's 60s. A per-target `interval` override is
    /// applied by the metric factory through `Target::resolve_metric_interval`.
    fn interval(&self) -> Duration {
        ContentConfig::default().interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// Opt-in: only a URL target whose block names at least one phrase. A
    /// block that does not parse applies too, so `prepare` can reject it
    /// and fail the target loudly rather than silently check nothing.
    fn applies_to(&self, target: &Target) -> bool {
        if target.url().is_none() {
            return false;
        }
        match content_settings(target) {
            Ok(Some(c)) => !phrases(&c.expect).is_empty() || !phrases(&c.forbid).is_empty(),
            Ok(None) => false,
            Err(_) => true,
        }
    }

    /// Rejects a block that does not parse, naming `web-vitals.content`.
    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        super::url_or_reject(target)?;
        content_settings(target).map(|_| ()).map_err(PrepareError)
    }

    /// Drop this target's slot in the shared [`Fetcher`], as `perf` and
    /// `headers` do; a later call finds nothing to drop.
    fn forget(&self, target: &TargetId) {
        self.fetcher.forget(target);
    }

    /// Judges `perf`'s fetch if it completed within the shorter of `perf`'s
    /// and `content`'s own interval, plus 10%, else fetches with `perf`'s
    /// redirect setting: the rule `headers` uses. Then, in order: no
    /// response is Skipped, BEACON's own failure Unmeasured, a non-2xx
    /// status Skipped (uptime's to report, and one failure pages once), a
    /// coded body Unmeasured (never Down: every phrase would look missing),
    /// and otherwise the body is judged.
    async fn probe(&self, target: &Target) -> Measurement {
        let config = match content_settings(target) {
            Ok(config) => config.unwrap_or_default(),
            Err(e) => {
                return bare(Outcome::Unmeasured {
                    reason: format!("{e}; prepare() should have rejected this target"),
                })
            }
        };
        let fetched = self
            .fetcher
            .fetch_recent(
                target,
                perf_settings(target).follow_redirects,
                perf_interval(target)
                    .min(content_interval(target))
                    .mul_f64(1.1),
            )
            .await;
        let report = match fetched {
            Ok(report) => report,
            Err(FetchFailure::NoResponse(_)) => {
                return bare(Outcome::Skipped {
                    reason: "no response: uptime reports it".to_string(),
                })
            }
            Err(FetchFailure::Beacon(reason)) => return bare(Outcome::Unmeasured { reason }),
        };
        if !(200..=299).contains(&report.status) {
            return bare(Outcome::Skipped {
                reason: format!("status {}: uptime reports it", report.status),
            });
        }
        if let Some(enc) = content_encoding(&report) {
            return bare(Outcome::Unmeasured {
                reason: format!("the page arrived {enc}-encoded, which BEACON does not decode"),
            });
        }
        let outcome = judge(
            &report.body,
            report.bytes >= BODY_CAP,
            report.status,
            &phrases(&config.expect),
            &phrases(&config.forbid),
        );
        let matched = if outcome.is_success() { 1.0 } else { 0.0 };
        Measurement {
            outcome,
            // The fetch's timing is perf's to report; content judges words.
            latency: None,
            samples: vec![
                ("matched".to_string(), matched),
                ("bytes".to_string(), report.bytes as f64),
            ],
        }
    }

    /// Names the page and, for a failed check, the phrase. `content` is
    /// never Degraded, so Degraded and Improved have no headline.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let host = host(target);
        match facts.change {
            AlertChange::Down => Some(match facts.reason {
                Some(DownReason::Check(m)) => format!("Page at {host}: {m}"),
                reason => because(format!("Content check for {host} failed"), reason),
            }),
            AlertChange::Recovered => {
                Some(format!("Page at {host} has the expected content again"))
            }
            AlertChange::Degraded | AlertChange::Improved => None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use beacon_core::domain::DownReason;
    use beacon_core::notify::AlertChange;
    use std::collections::BTreeMap;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn check(reason: &str) -> Outcome {
        Outcome::Down {
            reason: DownReason::Check(reason.to_string()),
        }
    }

    /// `sample_target` with `[target.settings.web-vitals.content]` set to
    /// `content`.
    fn target_with(content: toml::Value) -> Target {
        let mut t = beacon_core::testing::sample_target();
        t.settings.insert(
            "web-vitals".to_string(),
            BTreeMap::from([("content".to_string(), content)]),
        );
        t
    }

    fn metric() -> ContentMetric {
        ContentMetric::new(Arc::new(Fetcher::default()))
    }

    /// Review Focus 2: phrases as an operator types them.
    #[test]
    fn phrases_are_trimmed_and_matched_case_insensitively() {
        assert_eq!(
            phrases(" Add to basket , ,Checkout,"),
            list(&["Add to basket", "Checkout"])
        );
        assert_eq!(
            judge(
                b"<b>ADD TO BASKET</b> checkout",
                false,
                200,
                &list(&["Add to basket", "Checkout"]),
                &[],
            ),
            Outcome::Up { status: 200 }
        );
        assert_eq!(
            judge(b"all fine", false, 200, &list(&["Fatal"]), &[]),
            check("page does not contain \"Fatal\"")
        );
        // Entities are matched as written in the HTML, not decoded.
        assert_eq!(
            judge(b"Tom &amp; Jerry", false, 200, &list(&["Tom & Jerry"]), &[]),
            check("page does not contain \"Tom & Jerry\"")
        );
    }

    #[test]
    fn a_forbidden_phrase_is_down() {
        assert_eq!(
            judge(
                b"PHP Fatal error: Uncaught Exception",
                false,
                200,
                &[],
                &list(&["fatal error"]),
            ),
            check("page contains \"fatal error\"")
        );
    }

    #[test]
    fn a_truncated_body_says_so() {
        let outcome = judge(b"<html>", true, 200, &list(&["Checkout"]), &[]);
        let Outcome::Down {
            reason: DownReason::Check(reason),
        } = outcome
        else {
            panic!("expected Down(Check), got {outcome:?}");
        };
        assert!(reason.ends_with("in its first 5 MiB"), "{reason}");
        assert_eq!(
            reason,
            "page does not contain \"Checkout\" in its first 5 MiB"
        );
    }

    #[test]
    fn invalid_utf8_is_matched_lossily() {
        assert_eq!(
            judge(b"caf\xe9 open", false, 200, &list(&["open"]), &[]),
            Outcome::Up { status: 200 }
        );
    }

    #[test]
    fn applies_only_with_a_phrase() {
        let m = metric();
        assert!(!m.applies_to(&beacon_core::testing::sample_target()));

        let empty: toml::Value = toml::from_str("expect = \"\"\nforbid = \" , \"").unwrap();
        assert!(!m.applies_to(&target_with(empty)));

        let one: toml::Value = toml::from_str("expect = \"x\"").unwrap();
        assert!(m.applies_to(&target_with(one.clone())));
        assert!(m.prepare(&target_with(one)).is_ok());

        let forbid_only: toml::Value = toml::from_str("forbid = \"x\"").unwrap();
        assert!(m.applies_to(&target_with(forbid_only)));

        let a_list: toml::Value = toml::from_str("expect = [\"x\"]").unwrap();
        let t = target_with(a_list);
        assert!(
            m.applies_to(&t),
            "a malformed block applies, so prepare sees it"
        );
        let err = m.prepare(&t).unwrap_err().0;
        assert!(err.contains("web-vitals.content"), "{err}");

        let unknown: toml::Value = toml::from_str("expect = \"x\"\nexpcet = \"y\"").unwrap();
        let err = m.prepare(&target_with(unknown)).unwrap_err().0;
        assert!(err.contains("web-vitals.content"), "{err}");
    }

    #[test]
    fn describe_names_the_page_and_the_phrase() {
        let t = beacon_core::testing::sample_target();
        let missing = DownReason::Check("page does not contain \"Add to basket\"".to_string());
        let facts = |change, reason| AlertFacts {
            change,
            reason,
            samples: &[],
            outage: None,
        };
        let m = metric();
        assert_eq!(
            m.describe(&t, &facts(AlertChange::Down, Some(&missing))),
            Some("Page at example.com: page does not contain \"Add to basket\"".to_string())
        );
        assert_eq!(
            m.describe(&t, &facts(AlertChange::Down, Some(&DownReason::Dns))),
            Some("Content check for example.com failed: dns resolution failed".to_string())
        );
        assert_eq!(
            m.describe(&t, &facts(AlertChange::Recovered, None)),
            Some("Page at example.com has the expected content again".to_string())
        );
        assert_eq!(m.describe(&t, &facts(AlertChange::Degraded, None)), None);
        assert_eq!(m.describe(&t, &facts(AlertChange::Improved, None)), None);
    }
}
