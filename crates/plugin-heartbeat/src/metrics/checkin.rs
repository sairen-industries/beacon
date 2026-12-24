//! The `checkin` metric: judges what a heartbeat's job last reported.
//!
//! Rationale: core records and the plugin judges. The `/ping` endpoint is
//! core's, since it is the one route a job reaches BEACON by, and it only
//! writes facts: when the job last ran, and when it last said it failed,
//! and why. Whether those facts make the job Up or Down is a monitoring
//! decision, so it lives here, on this metric's own tick and beside its
//! settings (`period`, `grace`), and core names no heartbeat rule. The
//! plugin reads the facts through the one-method `CheckIns` seam, never
//! the store. A check-in therefore shows on the next tick, up to one
//! `interval` late.
//!
//! The verdict is spec section 6's table, in order. A failure newer than
//! the last success is Down with the job's own reason. A success within
//! `period + grace` is Up. An older one is Down with its age only once
//! this run of BEACON (`listening_since`) has proven the miss: a check-in
//! sent while BEACON was down was lost and cannot be told from a job that
//! did not run, so a restart excuses a late check-in only when it was due
//! while BEACON was not listening (user ruling 2026-09-27, narrowed by the
//! 2026-11-12 one). A miss is proven in either of two ways. The run has
//! listened for a whole `period + grace`, which needs no assumption. Or it
//! has listened through a whole due window: the k-th check-in after the
//! last one is due between `k * (period - grace)` and `k * (period +
//! grace)` after it, trusting `grace` both ways, so a run that started
//! before such a window opened and is still running after it closed would
//! have received that check-in. Only one window is judged, the first that
//! opens no sooner than `LISTENING_MARGIN` (5 minutes) after the start:
//! the start is stamped a moment before the listener binds, and a start
//! inside the margin counts as one inside the window, so the margin can
//! only turn a Down into a wait. No earlier restart need be known, so none
//! can make it wrong. With `grace >= period` the windows cover all time
//! and only the whole `period + grace` counts. Until a miss is proven, a
//! stale check-in is `Skipped`, "BEACON restarted".
//!
//! A job that has never checked in waits until `period + grace` after the
//! later of BEACON first seeing its token and BEACON starting, and that
//! wait is `Skipped` too. Neither wait is `Unmeasured`: an Unmeasured
//! streak opens a BEACON fault and alerts, and a job that has not had its
//! next run since BEACON came up is nobody's fault. Unmeasured is kept for
//! a check-in read that failed, which is BEACON's own fault, never the
//! job's.
//!
//! Times keep the store's milliseconds, so a `/fail` and a retry's success
//! within one second keep their order. A check-in stamped after `now`
//! (BEACON's clock stepped back) is age zero: Up, never a negative age.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::checkins::{CheckInFacts, CheckIns};
use beacon_core::domain::{Address, DownReason, HeartbeatToken, Outcome, Target};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use chrono::{DateTime, Utc};
use serde::Deserialize;

/// `[target.settings.heartbeat.checkin]`.
///
/// `deny_unknown_fields`: a typo'd `perod` must fail `prepare` loudly, not
/// leave the job judged against the default day.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CheckinConfig {
    /// How often BEACON looks at the recorded check-ins.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// How often the job runs.
    #[serde(with = "humantime_serde")]
    pub period: Duration,
    /// How late a check-in may be before the heartbeat is Down. May be zero.
    #[serde(with = "humantime_serde")]
    pub grace: Duration,
}

impl Default for CheckinConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(30),
            period: Duration::from_secs(86400),
            grace: Duration::from_secs(3600),
        }
    }
}

/// Down reasons. `describe` reads them back, so both sides share these.
const FAILED: &str = "the job reported a failure";
const NO_CHECKIN_FOR: &str = "no check-in for ";
const NEVER_CHECKED_IN: &str = "no check-in since the target was added";
const WAITING: &str = "waiting for the first check-in";
const RESTARTED: &str = "BEACON restarted; waiting for the next check-in";
const NOT_A_HEARTBEAT: &str = "prepare should have rejected a target that is not a heartbeat";

/// This target's `checkin` settings, or the defaults when it sets none.
///
/// A malformed block is an error, never a fallback to the defaults, which
/// would judge the job against a period the operator did not ask for. A
/// zero period is an error too: every check-in would be late at once.
fn checkin_settings(target: &Target) -> Result<CheckinConfig, String> {
    let config: CheckinConfig = match target.metric_settings("heartbeat", "checkin") {
        Some(value) => value
            .clone()
            .try_into()
            .map_err(|e| format!("invalid [target.settings.heartbeat.checkin]: {e}"))?,
        None => CheckinConfig::default(),
    };
    if config.period.is_zero() {
        return Err(
            "invalid [target.settings.heartbeat.checkin]: period must be more than zero"
                .to_string(),
        );
    }
    Ok(config)
}

/// The token this metric reads check-ins for: a heartbeat target's. Every
/// address kind is named, with no `_ =>` arm, so a new kind must decide
/// here.
fn token_of(target: &Target) -> Option<&HeartbeatToken> {
    match &target.address {
        Address::Heartbeat { token } => Some(token),
        Address::Url(_) => None,
        Address::Host { .. } => None,
    }
}

/// An age or a setting as humantime text rounded down to the minute, with
/// days as `d` (`1d 2h 5m`); under a minute, whole seconds (`45s`).
///
/// Days by hand: humantime prints `1day`, and folds long ages into months
/// and years whose lengths are not whole minutes.
fn age_text(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        return format!("{secs}s");
    }
    let days = secs / 86400;
    let rest = Duration::from_secs(secs % 86400 / 60 * 60);
    match (days, rest.is_zero()) {
        (0, _) => humantime::format_duration(rest).to_string(),
        (days, true) => format!("{days}d"),
        (days, false) => format!("{days}d {}", humantime::format_duration(rest)),
    }
}

/// How long ago `then` was at `now`: zero when `then` is after `now`.
fn age(now: DateTime<Utc>, then: DateTime<Utc>) -> Duration {
    (now - then).to_std().unwrap_or(Duration::ZERO)
}

fn down(text: String) -> Outcome {
    Outcome::Down {
        reason: DownReason::Check(text),
    }
}

/// How long before a due window opens this run must have started to count
/// as having listened through it. `listening_since` is stamped a moment
/// before the listener binds, so a run's first moments are not listening.
/// A start inside the margin counts as a start inside the window, so the
/// margin can only turn a Down into a wait.
const LISTENING_MARGIN: Duration = Duration::from_secs(300);

/// Whether this run of BEACON listened through the whole of one due window
/// that has closed (pure).
///
/// The k-th check-in after `last_ok` is due between `k * (period - grace)`
/// and `k * (period + grace)` after it. This looks at the first such window
/// that opens no sooner than `listening_since + LISTENING_MARGIN`, and is
/// true once `now` is past its close. False when `grace >= period` (the
/// windows cover all time) and whenever the arithmetic cannot be held.
fn listened_through_a_due_window(
    last_ok: DateTime<Utc>,
    listening_since: DateTime<Utc>,
    now: DateTime<Utc>,
    config: &CheckinConfig,
) -> bool {
    // Whole milliseconds as i128: wide enough that only a checked step
    // can fail, and any that does proves nothing.
    let millis = |d: Duration| i128::try_from(d.as_millis()).ok();
    let Some(early) = config.period.checked_sub(config.grace).and_then(millis) else {
        return false;
    };
    if early == 0 {
        return false;
    }
    let (Some(late), Some(margin)) = (
        millis(config.period.saturating_add(config.grace)),
        millis(LISTENING_MARGIN),
    ) else {
        return false;
    };
    let last_ok = i128::from(last_ok.timestamp_millis());
    let wait = i128::from(listening_since.timestamp_millis()) + margin - last_ok;
    // The first window that opens no sooner than the start plus the margin.
    let k = if wait <= 0 {
        1
    } else {
        (wait + early - 1) / early
    };
    match k
        .checked_mul(late)
        .and_then(|span| last_ok.checked_add(span))
    {
        Some(closes) => i128::from(now.timestamp_millis()) > closes,
        None => false,
    }
}

/// The verdict at `now` (pure): spec section 6's table.
///
/// Samples: `since_checkin_seconds` (whole seconds, never negative) when
/// the job has checked in, and `period_seconds` always, so the card can
/// say when the next check-in is due. Never a latency, never Degraded.
pub fn verdict(facts: &CheckInFacts, config: &CheckinConfig, now: DateTime<Utc>) -> Measurement {
    let limit = config.period.saturating_add(config.grace);
    let since = facts.last_ok.map(|ok| age(now, ok));

    let failure = match (&facts.last_fail, facts.last_ok) {
        (Some((failed_at, reason)), Some(ok)) if *failed_at > ok => Some(reason),
        (Some((_, reason)), None) => Some(reason),
        _ => None,
    };
    let outcome = match (failure, since) {
        (Some(reason), _) => match reason.as_deref().filter(|r| !r.is_empty()) {
            Some(reason) => down(format!("{FAILED}: {reason}")),
            None => down(FAILED.to_string()),
        },
        (None, Some(since)) if since <= limit => Outcome::Up { status: 0 },
        // Stale, but this run of BEACON has neither listened for a whole
        // period + grace nor listened through a whole time the next
        // check-in was due in: the one due may have been lost.
        (None, Some(_))
            if age(now, facts.listening_since) <= limit
                && !facts.last_ok.is_some_and(|ok| {
                    listened_through_a_due_window(ok, facts.listening_since, now, config)
                }) =>
        {
            Outcome::Skipped {
                reason: RESTARTED.to_string(),
            }
        }
        (None, Some(since)) => down(format!(
            "{NO_CHECKIN_FOR}{} (expected every {}, grace {})",
            age_text(since),
            age_text(config.period),
            age_text(config.grace)
        )),
        // Timed from the later of first seen and the start, for the same
        // reason: a first check-in sent while BEACON was down was lost.
        (None, None) if age(now, facts.first_seen.max(facts.listening_since)) <= limit => {
            Outcome::Skipped {
                reason: WAITING.to_string(),
            }
        }
        (None, None) => down(NEVER_CHECKED_IN.to_string()),
    };

    let mut samples = Vec::with_capacity(2);
    if let Some(since) = since {
        samples.push(("since_checkin_seconds".to_string(), since.as_secs() as f64));
    }
    samples.push(("period_seconds".to_string(), config.period.as_secs_f64()));
    Measurement {
        outcome,
        latency: None,
        samples,
    }
}

fn unmeasured(reason: String) -> Measurement {
    Measurement {
        outcome: Outcome::Unmeasured { reason },
        latency: None,
        samples: Vec::new(),
    }
}

/// Reads a heartbeat's check-ins and judges them.
///
/// Holds nothing per target: settings are read fresh on every probe, and
/// the check-ins live in the store behind `checkins`, so the default
/// `forget` has nothing to drop.
pub struct CheckinMetric {
    checkins: Arc<dyn CheckIns>,
}

impl CheckinMetric {
    pub fn new(checkins: Arc<dyn CheckIns>) -> Self {
        Self { checkins }
    }
}

/// By hand: `dyn CheckIns` is not `Debug`.
impl std::fmt::Debug for CheckinMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckinMetric").finish_non_exhaustive()
    }
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[
    Sample::new(
        "since_checkin_seconds",
        Unit::Seconds,
        "Since last check-in",
    ),
    Sample::new("period_seconds", Unit::Seconds, "Expected every"),
];

#[async_trait]
impl Metric for CheckinMetric {
    fn id(&self) -> &str {
        "checkin"
    }

    fn interval(&self) -> Duration {
        CheckinConfig::default().interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// A heartbeat target only: a URL is web-vitals' to check and a host
    /// network's, and neither has check-ins.
    fn applies_to(&self, target: &Target) -> bool {
        token_of(target).is_some()
    }

    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        if token_of(target).is_none() {
            return Err(PrepareError("checkin needs a heartbeat target".to_string()));
        }
        checkin_settings(target).map(|_| ()).map_err(PrepareError)
    }

    /// Read the facts at `now` and judge them there. A failed read is
    /// Unmeasured with its error: BEACON's fault, never the job's.
    async fn probe(&self, target: &Target) -> Measurement {
        let config = match checkin_settings(target) {
            Ok(config) => config,
            Err(e) => {
                return unmeasured(format!("{e}; prepare() should have rejected this target"))
            }
        };
        let Some(token) = token_of(target) else {
            return unmeasured(NOT_A_HEARTBEAT.to_string());
        };
        let now = Utc::now();
        match self.checkins.read(token, now).await {
            Ok(facts) => verdict(&facts, &config, now),
            Err(e) => {
                tracing::debug!(target_name = %target.name, error = %e, "could not read check-ins");
                unmeasured(format!("could not read check-ins: {e}"))
            }
        }
    }

    /// The headline names the target and what the job did, never the
    /// token. It reads back the reason `verdict` wrote.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let name = &target.name;
        match facts.change {
            AlertChange::Down => {
                let DownReason::Check(text) = facts.reason? else {
                    return None;
                };
                if let Some(rest) = text.strip_prefix(FAILED) {
                    return match rest.strip_prefix(": ") {
                        Some(reason) => Some(format!("{name} reported a failure: {reason}")),
                        None if rest.is_empty() => Some(format!("{name} reported a failure")),
                        None => None,
                    };
                }
                if let Some(rest) = text.strip_prefix(NO_CHECKIN_FOR) {
                    let age = rest.split(" (expected").next().unwrap_or(rest);
                    return Some(format!("{name}: no check-in for {age}"));
                }
                (text == NEVER_CHECKED_IN)
                    .then(|| format!("{name}: no check-in since it was added"))
            }
            AlertChange::Recovered => Some(format!("{name} checked in again")),
            AlertChange::Degraded | AlertChange::Improved => None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;

    use beacon_core::checkins::DetachedCheckIns;
    use beacon_core::domain::{Address, DownReason, HeartbeatToken};
    use beacon_core::notify::AlertChange;

    use super::*;

    fn heartbeat_target() -> Target {
        let mut t = beacon_core::testing::sample_target();
        t.name = "nightly backup".into();
        t.address = Address::Heartbeat {
            token: HeartbeatToken::parse("q3M1x0y7Vb2dQeFhK9sTzA").unwrap(),
        };
        t
    }

    fn with_checkin_block(mut t: Target, block: &str) -> Target {
        let value: toml::Value = toml::from_str(block).unwrap();
        t.settings.insert(
            "heartbeat".to_string(),
            BTreeMap::from([("checkin".to_string(), value)]),
        );
        t
    }

    fn metric() -> CheckinMetric {
        CheckinMetric::new(Arc::new(DetachedCheckIns))
    }

    fn down(text: &str) -> AlertFacts<'static> {
        let reason: &'static DownReason = Box::leak(Box::new(DownReason::Check(text.into())));
        AlertFacts {
            change: AlertChange::Down,
            reason: Some(reason),
            samples: &[],
            outage: None,
        }
    }

    fn change(change: AlertChange) -> AlertFacts<'static> {
        AlertFacts {
            change,
            reason: None,
            samples: &[],
            outage: None,
        }
    }

    #[test]
    fn applies_only_to_heartbeat_targets() {
        let metric = metric();
        assert!(metric.applies_to(&heartbeat_target()));
        assert!(
            !metric.applies_to(&beacon_core::testing::sample_target()),
            "a URL target is web-vitals' to check"
        );
        let mut host = beacon_core::testing::sample_target();
        host.address = Address::Host {
            host: beacon_core::config::parse_host("db.internal").unwrap(),
            port: Some(5432),
        };
        assert!(!metric.applies_to(&host), "a host target is network's");
    }

    #[test]
    fn prepare_rejects_a_malformed_block_and_a_zero_period() {
        let metric = metric();
        let target = heartbeat_target();
        assert!(metric.prepare(&target).is_ok(), "no block is the defaults");
        let good = with_checkin_block(
            target.clone(),
            "interval = \"10s\"\nperiod = \"15m\"\ngrace = \"0s\"",
        );
        assert!(metric.prepare(&good).is_ok(), "a zero grace is allowed");

        // A typo'd key would otherwise leave the operator's period unset.
        let typo = with_checkin_block(target.clone(), "perod = \"1h\"");
        let err = metric.prepare(&typo).expect_err("an unknown key");
        assert!(err.0.contains("heartbeat.checkin"), "{}", err.0);

        let wrong_type = with_checkin_block(target.clone(), "period = 5");
        let err = metric
            .prepare(&wrong_type)
            .expect_err("a number, not a duration");
        assert!(err.0.contains("heartbeat.checkin"), "{}", err.0);

        // A zero period would make every check-in late at once.
        let zero = with_checkin_block(target, "period = \"0s\"");
        let err = metric.prepare(&zero).expect_err("a zero period");
        assert!(err.0.contains("period"), "{}", err.0);

        let url = beacon_core::testing::sample_target();
        assert!(
            metric.prepare(&url).is_err(),
            "a target that is not a heartbeat has no check-ins to read"
        );
    }

    #[test]
    fn settings_override_period_and_grace() {
        let defaults = checkin_settings(&heartbeat_target()).unwrap();
        assert_eq!(defaults.interval, Duration::from_secs(30));
        assert_eq!(defaults.period, Duration::from_secs(86400));
        assert_eq!(defaults.grace, Duration::from_secs(3600));

        let set = checkin_settings(&with_checkin_block(
            heartbeat_target(),
            "period = \"6h\"\ngrace = \"10m\"",
        ))
        .unwrap();
        assert_eq!(set.period, Duration::from_secs(6 * 3600));
        assert_eq!(set.grace, Duration::from_secs(600));
        assert_eq!(
            set.interval,
            Duration::from_secs(30),
            "unset keeps its default"
        );
    }

    #[test]
    fn ages_are_humantime_text_rounded_down_to_the_minute() {
        let cases = [
            (0, "0s"),
            (45, "45s"),
            (59, "59s"),
            (60, "1m"),
            (90, "1m"),
            (3600, "1h"),
            (86400, "1d"),
            (86400 + 2 * 3600 + 5 * 60 + 59, "1d 2h 5m"),
            (2 * 86400 + 3 * 60, "2d 3m"),
            (40 * 86400, "40d"),
        ];
        for (secs, text) in cases {
            let got = age_text(Duration::from_secs(secs));
            assert_eq!(got, text, "{secs}s");
            // Text an operator could paste back into `period` or `grace`.
            let parsed = humantime::parse_duration(&got).unwrap();
            assert!(parsed <= Duration::from_secs(secs), "{got} rounds down");
        }
    }

    #[test]
    fn describe_names_a_reported_failure_with_its_reason() {
        let metric = metric();
        let target = heartbeat_target();
        assert_eq!(
            metric.describe(&target, &down("the job reported a failure: disk full")),
            Some("nightly backup reported a failure: disk full".to_string())
        );
        assert_eq!(
            metric.describe(&target, &down("the job reported a failure")),
            Some("nightly backup reported a failure".to_string())
        );
    }

    #[test]
    fn describe_gives_the_age_of_a_missed_checkin() {
        assert_eq!(
            metric().describe(
                &heartbeat_target(),
                &down("no check-in for 1d 2h 5m (expected every 1d, grace 1h)")
            ),
            Some("nightly backup: no check-in for 1d 2h 5m".to_string())
        );
    }

    #[test]
    fn describe_says_a_job_that_never_checked_in_has_not_since_it_was_added() {
        assert_eq!(
            metric().describe(
                &heartbeat_target(),
                &down("no check-in since the target was added")
            ),
            Some("nightly backup: no check-in since it was added".to_string())
        );
    }

    #[test]
    fn describe_says_it_checked_in_again_on_recovery() {
        let metric = metric();
        let target = heartbeat_target();
        assert_eq!(
            metric.describe(&target, &change(AlertChange::Recovered)),
            Some("nightly backup checked in again".to_string())
        );
        // Never Degraded, and any other reason is core's generic line.
        assert_eq!(
            metric.describe(&target, &change(AlertChange::Degraded)),
            None
        );
        assert_eq!(
            metric.describe(&target, &change(AlertChange::Improved)),
            None
        );
        assert_eq!(metric.describe(&target, &down("something else")), None);
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn every(period: Duration, grace: Duration) -> CheckinConfig {
        CheckinConfig {
            interval: Duration::from_secs(30),
            period,
            grace,
        }
    }

    const HOUR: Duration = Duration::from_secs(3600);
    const DAY: Duration = Duration::from_secs(86400);

    /// The owner's nightly backup: last check-in Monday 02:35, period 1d,
    /// grace 2h, so the next was due from Tuesday 00:35 to 04:35. A run
    /// started Monday 22:00 listened through all of it.
    #[test]
    fn the_first_due_window_after_the_margin_decides() {
        let config = every(DAY, 2 * HOUR);
        let last_ok = at("2026-11-09T02:35:00Z");
        let started = at("2026-11-09T22:00:00Z");
        assert!(
            !listened_through_a_due_window(last_ok, started, at("2026-11-10T04:35:00Z"), &config),
            "at the window's close the check-in may still arrive"
        );
        assert!(
            listened_through_a_due_window(last_ok, started, at("2026-11-10T04:35:01Z"), &config),
            "one second past the close, the run listened through the window"
        );
    }

    /// With `grace` as long as `period`, or longer, the due windows cover
    /// all time and prove nothing.
    #[test]
    fn a_grace_as_long_as_the_period_proves_nothing() {
        let now = at("2026-11-12T12:00:00Z");
        let day = chrono::TimeDelta::days(1);
        for grace in [HOUR, 2 * HOUR] {
            let config = every(HOUR, grace);
            for (ok_days, started_days) in [(30, 20), (30, 31), (2, 1), (1, 0)] {
                assert!(
                    !listened_through_a_due_window(
                        now - day * ok_days,
                        now - day * started_days,
                        now,
                        &config
                    ),
                    "grace {grace:?}, last check-in {ok_days}d ago, started {started_days}d ago"
                );
            }
        }
    }

    #[test]
    fn absurd_durations_prove_nothing_and_do_not_panic() {
        let now = at("2026-11-12T12:00:00Z");
        let endless = every(Duration::MAX, Duration::ZERO);
        assert!(!listened_through_a_due_window(
            now - chrono::TimeDelta::days(1),
            now - chrono::TimeDelta::days(2),
            now,
            &endless
        ));

        // A huge window number: one every millisecond for ten years.
        let tiny = every(Duration::from_millis(1), Duration::ZERO);
        assert!(!listened_through_a_due_window(
            now - chrono::TimeDelta::days(3652),
            now - chrono::TimeDelta::seconds(1),
            now,
            &tiny
        ));
    }

    #[tokio::test]
    async fn a_target_that_is_not_a_heartbeat_is_unmeasured() {
        let m = metric().probe(&beacon_core::testing::sample_target()).await;
        assert_eq!(
            m.outcome,
            Outcome::Unmeasured {
                reason: "prepare should have rejected a target that is not a heartbeat".into()
            }
        );
    }
}
