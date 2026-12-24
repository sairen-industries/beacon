//! The `ping` metric: does a host target answer ICMP echo, how fast, and
//! how many requests go unanswered.
//!
//! Rationale: a router, a printer or a switch often has no port to
//! connect to, and answering ping is all it offers. `ping` applies to
//! every host target, with or without a port, so a host target always has
//! a reachability check.
//!
//! The mechanism lives in [`super::icmp`]; this module turns a run into a
//! verdict. Loss is judged, not only silence: one reply in five is a
//! failing link, not a healthy host, so loss at or over
//! `loss_degraded_pct` is Degraded, and only no reply at all is Down.
//! When the OS refuses the socket, or it fails in any other way, the
//! probe is Unmeasured: BEACON could not ask, which says nothing about the
//! host, and must never page as its outage.
//!
//! A name's addresses are pinged in the resolver's order until one
//! replies, the target's `timeout` shared between them, so an address
//! BEACON cannot reach (an IPv6 address with no IPv6 route) does not hide
//! one it can. When none replies, the first address's result stands, as
//! for a single address. A name with one address is probed exactly as
//! before. A name with several gives each a share of the `timeout`, so a
//! reply slower than its address's share is not waited for.

use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{Address, DownReason, Outcome, Target};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use serde::Deserialize;

use super::icmp::{self, IcmpError, Opener, PingRun, SystemOpener};
use super::port::deadline_after;
use super::resolve::resolve;

/// `[target.settings.network.ping]`.
///
/// `deny_unknown_fields`: a typo'd `cuont` must fail `prepare` loudly, not
/// leave the default in place unnoticed.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PingConfig {
    /// How often to probe.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Echo requests per probe, 1 to 20.
    pub count: u32,
    /// Loss, in percent, at or over which the host is Degraded, 1 to 100.
    pub loss_degraded_pct: u32,
    /// Mean round trip above which the host is Degraded. Unset by default:
    /// round trips are measured but never judged slow.
    #[serde(with = "humantime_serde::option")]
    pub degraded_above: Option<Duration>,
}

impl Default for PingConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(30),
            count: 5,
            loss_degraded_pct: 40,
            degraded_above: None,
        }
    }
}

/// This target's `ping` settings, or the defaults when it sets none.
///
/// A malformed block, or a value out of range, is an error, never a
/// fallback to defaults. The ranges are the settings form's: 20 requests
/// 200 ms apart take four seconds, and a loss threshold of 0% would
/// degrade every probe.
fn ping_settings(target: &Target) -> Result<PingConfig, String> {
    let config: PingConfig = match target.metric_settings("network", "ping") {
        Some(value) => value
            .clone()
            .try_into()
            .map_err(|e| format!("invalid [target.settings.network.ping]: {e}"))?,
        None => PingConfig::default(),
    };
    if !(1..=20).contains(&config.count) {
        return Err(format!(
            "invalid [target.settings.network.ping]: count must be 1 to 20, not {}",
            config.count
        ));
    }
    if !(1..=100).contains(&config.loss_degraded_pct) {
        return Err(format!(
            "invalid [target.settings.network.ping]: loss_degraded_pct must be 1 to 100, not {}",
            config.loss_degraded_pct
        ));
    }
    Ok(config)
}

/// The host this metric pings: any host target, with or without a port.
/// Every address kind is named, with no `_ =>` arm, so a new kind must
/// decide here.
fn host(target: &Target) -> Option<&url::Host> {
    match &target.address {
        Address::Host { host, .. } => Some(host),
        Address::Url(_) => None,
        Address::Heartbeat { .. } => None,
    }
}

fn unmeasured(reason: String) -> Measurement {
    Measurement {
        outcome: Outcome::Unmeasured { reason },
        latency: None,
        samples: Vec::new(),
    }
}

/// ICMP echo to a host target.
///
/// Holds only the socket opener: settings are read fresh on every probe,
/// so the default `forget` has nothing to drop.
pub struct PingMetric {
    opener: Arc<dyn Opener>,
}

impl PingMetric {
    /// Pings through the OS's datagram ICMP socket.
    pub fn new() -> Self {
        Self::with_opener(Arc::new(SystemOpener))
    }

    /// Pings through `opener`: the seam tests use to have the OS refuse
    /// the socket.
    pub fn with_opener(opener: Arc<dyn Opener>) -> Self {
        Self { opener }
    }
}

impl Default for PingMetric {
    fn default() -> Self {
        Self::new()
    }
}

/// By hand: `dyn Opener` is not `Debug`.
impl std::fmt::Debug for PingMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PingMetric").finish_non_exhaustive()
    }
}

/// The Down reason's text for `sent` unanswered requests. `describe`
/// reads the count back out of it.
fn no_reply(sent: u32) -> String {
    format!("{NO_REPLY_PREFIX}{sent}{NO_REPLY_SUFFIX}")
}
const NO_REPLY_PREFIX: &str = "no reply to ";
const NO_REPLY_SUFFIX: &str = " pings";

/// Unanswered requests as a whole percentage of those sent.
fn loss_pct(run: &PingRun) -> u32 {
    let replies = u32::try_from(run.rtts.len()).unwrap_or(u32::MAX);
    run.sent.saturating_sub(replies) * 100 / run.sent.max(1)
}

/// The mean round trip, or None with no reply.
fn mean(rtts: &[Duration]) -> Option<Duration> {
    let n = u32::try_from(rtts.len()).ok().filter(|n| *n > 0)?;
    Some(rtts.iter().sum::<Duration>() / n)
}

/// The verdict on one run (pure).
///
/// No request sent (the deadline passed before the first) is Unmeasured:
/// nothing was asked, so nothing can be judged.
pub fn verdict(run: &PingRun, config: &PingConfig) -> Outcome {
    if run.sent == 0 {
        return Outcome::Unmeasured {
            reason: "no ping was sent before the timeout".to_string(),
        };
    }
    let Some(mean) = mean(&run.rtts) else {
        return Outcome::Down {
            reason: DownReason::Check(no_reply(run.sent)),
        };
    };
    let loss = loss_pct(run);
    let mut why = Vec::new();
    if loss >= config.loss_degraded_pct {
        let replies = u32::try_from(run.rtts.len()).unwrap_or(u32::MAX);
        why.push(format!(
            "{} of {} pings unanswered ({loss}% loss)",
            run.sent.saturating_sub(replies),
            run.sent
        ));
    }
    if let Some(limit) = config.degraded_above.filter(|limit| mean > *limit) {
        why.push(format!(
            "pings average {} ms, over the {} limit",
            mean.as_millis(),
            humantime_serde::re::humantime::format_duration(limit)
        ));
    }
    if !why.is_empty() {
        Outcome::Degraded {
            status: 0,
            reason: Some(why.join("; ")),
        }
    } else {
        Outcome::Up { status: 0 }
    }
}

/// The run as a measurement: the verdict, the mean as latency, and the
/// samples. With no reply only `loss_pct` is sampled; with nothing sent,
/// nothing is.
fn measurement(run: &PingRun, config: &PingConfig) -> Measurement {
    let outcome = verdict(run, config);
    let mean = mean(&run.rtts);
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let mut samples = Vec::new();
    if let (Some(mean), Some(max)) = (mean, run.rtts.iter().max()) {
        samples.push(("rtt_ms".to_string(), ms(mean)));
        samples.push(("rtt_max_ms".to_string(), ms(*max)));
    }
    if run.sent > 0 {
        samples.push(("loss_pct".to_string(), f64::from(loss_pct(run))));
    }
    Measurement {
        outcome,
        latency: mean,
        samples,
    }
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[
    Sample::new("rtt_ms", Unit::Ms, "Round trip"),
    Sample::new("rtt_max_ms", Unit::Ms, "Slowest round trip"),
    Sample::new("loss_pct", Unit::Percent, "Packet loss"),
];

#[async_trait]
impl Metric for PingMetric {
    fn id(&self) -> &str {
        "ping"
    }

    /// Whether the host replies at all: a Down here is the host being gone.
    fn is_availability(&self) -> bool {
        true
    }

    fn interval(&self) -> Duration {
        PingConfig::default().interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// Any host target. A URL target is web-vitals' to check.
    fn applies_to(&self, target: &Target) -> bool {
        host(target).is_some()
    }

    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        ping_settings(target).map(|_| ()).map_err(PrepareError)
    }

    /// Resolve (under the target's `timeout`), then ping each address in
    /// the resolver's order until one replies, the `timeout` shared between
    /// them ([`first_answering`]). The samples are those of the address
    /// that replied; when none did, the first address's result stands, as
    /// for a single address. A name that resolves to nothing is Down(Dns).
    async fn probe(&self, target: &Target) -> Measurement {
        let config = match ping_settings(target) {
            Ok(config) => config,
            Err(e) => {
                return unmeasured(format!("{e}; prepare() should have rejected this target"))
            }
        };
        let Some(host) = host(target) else {
            return unmeasured(
                "ping needs a host target; applies_to should have excluded this target".to_string(),
            );
        };

        let resolved =
            tokio::time::timeout_at(deadline_after(target.timeout), resolve(host, 0)).await;
        let mut ips: Vec<IpAddr> = Vec::new();
        for addr in resolved.ok().and_then(Result::ok).unwrap_or_default() {
            if !ips.contains(&addr.ip()) {
                ips.push(addr.ip());
            }
        }
        if ips.is_empty() {
            return Measurement {
                outcome: Outcome::Down {
                    reason: DownReason::Dns,
                },
                latency: None,
                samples: Vec::new(),
            };
        }

        let answered = first_answering(&ips, target.timeout, |ip, slice| {
            icmp::ping(&*self.opener, ip, config.count, slice)
        })
        .await;
        match answered {
            Ok(run) => measurement(&run, &config),
            Err(IcmpError::NotPermitted(m)) => unmeasured(m),
            Err(IcmpError::Other(m)) => unmeasured(format!("could not ping: {m}")),
        }
    }

    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        // The host as the target page shows it (`Address::display`): no
        // port follows it here, so an IPv6 address reads bare, not in the
        // brackets `url::Host`'s own Display adds.
        let host = Address::Host {
            host: host(target)?.clone(),
            port: None,
        }
        .display();
        let sample = |name: &str| {
            facts
                .samples
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| *v)
        };
        match facts.change {
            // Only verdict's own "no reply" has a count to give; any other
            // reason (the name did not resolve) is core's line.
            AlertChange::Down => match facts.reason? {
                DownReason::Check(text) => {
                    let n: u32 = text
                        .strip_prefix(NO_REPLY_PREFIX)?
                        .strip_suffix(NO_REPLY_SUFFIX)?
                        .parse()
                        .ok()?;
                    Some(format!("No reply from {host} to {n} pings"))
                }
                _ => None,
            },
            AlertChange::Degraded => {
                let threshold = ping_settings(target)
                    .map(|c| c.loss_degraded_pct)
                    .unwrap_or(PingConfig::default().loss_degraded_pct);
                match (sample("loss_pct"), sample("rtt_ms")) {
                    (Some(loss), _) if loss >= f64::from(threshold) => {
                        Some(format!("{host} is losing {loss:.0}% of pings"))
                    }
                    (_, Some(rtt)) => Some(format!("{host} answers pings slowly ({rtt:.0} ms)")),
                    _ => None,
                }
            }
            AlertChange::Recovered => Some(format!("{host} answers pings again")),
            AlertChange::Improved => Some(format!("{host} answers pings normally again")),
        }
    }
}

/// Ping each of `addrs` in order until one answers, within `timeout` in
/// all: before each address the time left is divided equally among the
/// addresses not yet tried, so one address gets all of it and the total
/// never passes `timeout`. Returns the first run with at least one reply.
/// When none has one, returns the first address's result, `Ok` or `Err`,
/// which is what a single-address probe reports.
pub(crate) async fn first_answering<F, Fut>(
    addrs: &[IpAddr],
    timeout: Duration,
    mut ping_one: F,
) -> Result<PingRun, IcmpError>
where
    F: FnMut(IpAddr, Duration) -> Fut,
    Fut: Future<Output = Result<PingRun, IcmpError>>,
{
    let deadline = deadline_after(timeout);
    let mut first = None;
    for (tried, &addr) in addrs.iter().enumerate() {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        // The first address is always asked, as a single-address probe is;
        // a later one only while time is left.
        if left.is_zero() && tried > 0 {
            break;
        }
        let not_yet_tried = u32::try_from(addrs.len() - tried).unwrap_or(u32::MAX);
        let result = ping_one(addr, left / not_yet_tried).await;
        if matches!(&result, Ok(run) if !run.rtts.is_empty()) {
            return result;
        }
        first.get_or_insert(result);
    }
    first.unwrap_or(Ok(PingRun {
        sent: 0,
        rtts: vec![],
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;

    use beacon_core::domain::{Address, DownReason};
    use beacon_core::notify::AlertChange;

    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Drives `first_answering` with a scripted result per address,
    /// recording each `(address, slice)` it was asked for.
    async fn scripted(
        addrs: &[IpAddr],
        timeout: Duration,
        script: Vec<Result<PingRun, IcmpError>>,
    ) -> (Result<PingRun, IcmpError>, Vec<(IpAddr, Duration)>) {
        let asked = std::sync::Mutex::new(Vec::new());
        let mut script = script.into_iter();
        let got = first_answering(addrs, timeout, |ip, slice| {
            asked.lock().unwrap().push((ip, slice));
            std::future::ready(script.next().expect("asked more often than scripted"))
        })
        .await;
        (got, asked.into_inner().unwrap())
    }

    fn silent() -> PingRun {
        PingRun {
            sent: 5,
            rtts: vec![],
        }
    }

    fn answered() -> PingRun {
        PingRun {
            sent: 5,
            rtts: vec![ms(2); 5],
        }
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn near(got: Duration, want: Duration) -> bool {
        got.abs_diff(want) <= ms(50)
    }

    #[tokio::test]
    async fn the_second_address_answers_after_a_silent_first() {
        let (a, b) = (ip("10.0.0.1"), ip("10.0.0.2"));

        let (got, asked) = scripted(&[a, b], ms(4000), vec![Ok(silent()), Ok(answered())]).await;

        assert_eq!(got, Ok(answered()));
        let order: Vec<IpAddr> = asked.iter().map(|(ip, _)| *ip).collect();
        assert_eq!(order, vec![a, b], "both addresses, in order");
        assert!(near(asked[0].1, ms(2000)), "a's slice: {:?}", asked[0].1);
    }

    #[tokio::test]
    async fn an_address_beacon_cannot_ping_does_not_end_the_run() {
        let (got, _) = scripted(
            &[ip("10.0.0.1"), ip("10.0.0.2")],
            ms(4000),
            vec![Err(IcmpError::Other("x".into())), Ok(answered())],
        )
        .await;

        assert_eq!(got, Ok(answered()));
    }

    /// Review Focus 4: when nothing answers, the first address's result
    /// stands, exactly as a single-address probe reports today.
    #[tokio::test]
    async fn when_none_answers_the_first_address_decides() {
        let addrs = [ip("10.0.0.1"), ip("10.0.0.2")];
        let e = || IcmpError::Other("x".into());

        let (got, _) = scripted(&addrs, ms(4000), vec![Ok(silent()), Err(e())]).await;
        assert_eq!(got, Ok(silent()));

        let (got, _) = scripted(&addrs, ms(4000), vec![Err(e()), Ok(silent())]).await;
        assert_eq!(got, Err(e()));

        let (got, _) = scripted(&addrs, ms(4000), vec![Ok(silent()), Ok(silent())]).await;
        assert_eq!(got, Ok(silent()));
    }

    #[tokio::test]
    async fn one_address_gets_the_whole_timeout() {
        let (_, asked) = scripted(&[ip("10.0.0.1")], ms(4000), vec![Ok(silent())]).await;

        assert_eq!(asked.len(), 1);
        assert!(near(asked[0].1, ms(4000)), "{:?}", asked[0].1);
    }

    #[tokio::test]
    async fn the_slices_never_add_up_to_more_than_the_timeout() {
        let addrs = [ip("10.0.0.1"), ip("10.0.0.2"), ip("10.0.0.3")];
        let started = std::time::Instant::now();

        let got = first_answering(&addrs, ms(300), |_, slice| async move {
            tokio::time::sleep(slice).await;
            Ok(silent())
        })
        .await;

        assert_eq!(got, Ok(silent()));
        assert!(started.elapsed() < ms(450), "{:?}", started.elapsed());
    }

    fn run(sent: u32, rtts: &[u64]) -> PingRun {
        PingRun {
            sent,
            rtts: rtts.iter().map(|n| ms(*n)).collect(),
        }
    }

    fn host_target(host: &str, port: Option<u16>) -> Target {
        let mut t = beacon_core::testing::sample_target();
        t.address = Address::Host {
            host: url::Host::parse(host).unwrap(),
            port,
        };
        t
    }

    fn with_ping_block(mut t: Target, block: &str) -> Target {
        let value: toml::Value = toml::from_str(block).unwrap();
        t.settings.insert(
            "network".to_string(),
            BTreeMap::from([("ping".to_string(), value)]),
        );
        t
    }

    fn facts<'a>(
        change: AlertChange,
        reason: Option<&'a DownReason>,
        samples: &'a [(String, f64)],
    ) -> AlertFacts<'a> {
        AlertFacts {
            change,
            reason,
            samples,
            outage: None,
        }
    }

    #[test]
    fn every_reply_is_up() {
        let got = verdict(&run(5, &[1, 2, 3, 2, 2]), &PingConfig::default());
        assert_eq!(got, Outcome::Up { status: 0 });
    }

    #[test]
    fn three_replies_of_five_is_degraded_at_forty_percent_loss() {
        // Loss is 40%, the default threshold, and "at or over" degrades.
        let got = verdict(&run(5, &[1, 2, 3]), &PingConfig::default());
        assert_eq!(
            got,
            Outcome::Degraded {
                status: 0,
                reason: Some("2 of 5 pings unanswered (40% loss)".to_string())
            }
        );
        // One lost of five (20%) stays Up.
        let got = verdict(&run(5, &[1, 2, 3, 4]), &PingConfig::default());
        assert_eq!(got, Outcome::Up { status: 0 });
    }

    #[test]
    fn no_reply_is_down_naming_the_count() {
        let got = verdict(&run(5, &[]), &PingConfig::default());
        assert_eq!(
            got,
            Outcome::Down {
                reason: DownReason::Check("no reply to 5 pings".into())
            }
        );
    }

    #[test]
    fn a_mean_round_trip_over_degraded_above_is_degraded() {
        let config = PingConfig {
            degraded_above: Some(ms(100)),
            ..PingConfig::default()
        };
        // Mean 120 ms, though two replies were under the limit.
        assert_eq!(
            verdict(&run(3, &[50, 60, 250]), &config),
            Outcome::Degraded {
                status: 0,
                reason: Some("pings average 120 ms, over the 100ms limit".to_string())
            }
        );
        // Mean 100 ms: not over.
        assert_eq!(
            verdict(&run(3, &[100, 100, 100]), &config),
            Outcome::Up { status: 0 }
        );
    }

    #[test]
    fn samples_carry_mean_max_and_loss_or_only_loss_without_a_reply() {
        let got = measurement(&run(4, &[10, 30, 20]), &PingConfig::default());
        assert_eq!(
            got.samples,
            vec![
                ("rtt_ms".to_string(), 20.0),
                ("rtt_max_ms".to_string(), 30.0),
                ("loss_pct".to_string(), 25.0),
            ]
        );
        assert_eq!(got.latency, Some(ms(20)), "latency is the mean round trip");

        let got = measurement(&run(5, &[]), &PingConfig::default());
        assert_eq!(got.samples, vec![("loss_pct".to_string(), 100.0)]);
        assert_eq!(got.latency, None);
    }

    #[test]
    fn applies_to_every_host_target_and_no_url_target() {
        let metric = PingMetric::new();
        assert!(!metric.applies_to(&beacon_core::testing::sample_target()));
        assert!(metric.applies_to(&host_target("router.local", None)));
        assert!(metric.applies_to(&host_target("db.internal", Some(5432))));
    }

    #[test]
    fn prepare_rejects_out_of_range_count_and_loss() {
        let metric = PingMetric::new();
        let target = host_target("router.local", None);
        assert!(metric.prepare(&target).is_ok(), "no block is the defaults");
        for good in [
            "count = 1\nloss_degraded_pct = 1",
            "count = 20\nloss_degraded_pct = 100",
            "interval = \"10s\"\ndegraded_above = \"300ms\"",
        ] {
            let t = with_ping_block(target.clone(), good);
            assert!(metric.prepare(&t).is_ok(), "{good}");
        }
        for bad in [
            "count = 0",
            "count = 21",
            "loss_degraded_pct = 0",
            "loss_degraded_pct = 101",
            "count = -1",
            "cuont = 5",
            "degraded_above = 5",
        ] {
            let t = with_ping_block(target.clone(), bad);
            let err = metric.prepare(&t).expect_err(bad);
            assert!(err.0.contains("network.ping"), "{bad}: {}", err.0);
        }
    }

    #[test]
    fn describe_says_how_many_pings_went_unanswered_when_down() {
        let reason = DownReason::Check("no reply to 5 pings".into());
        assert_eq!(
            PingMetric::new().describe(
                &host_target("router.local", None),
                &facts(AlertChange::Down, Some(&reason), &[])
            ),
            Some("No reply from router.local to 5 pings".to_string())
        );
        // Any other reason (the name did not resolve) is core's line.
        assert_eq!(
            PingMetric::new().describe(
                &host_target("router.local", None),
                &facts(AlertChange::Down, Some(&DownReason::Dns), &[])
            ),
            None
        );
    }

    #[test]
    fn describe_names_loss_or_slowness_whichever_degraded() {
        let target = host_target("router.local", None);
        let lossy = [
            ("rtt_ms".to_string(), 3.0),
            ("rtt_max_ms".to_string(), 4.0),
            ("loss_pct".to_string(), 40.0),
        ];
        assert_eq!(
            PingMetric::new().describe(&target, &facts(AlertChange::Degraded, None, &lossy)),
            Some("router.local is losing 40% of pings".to_string())
        );
        let slow = [
            ("rtt_ms".to_string(), 312.4),
            ("rtt_max_ms".to_string(), 400.0),
            ("loss_pct".to_string(), 0.0),
        ];
        assert_eq!(
            PingMetric::new().describe(&target, &facts(AlertChange::Degraded, None, &slow)),
            Some("router.local answers pings slowly (312 ms)".to_string())
        );
        // The target's own threshold decides which: 20% loss is "losing"
        // when the operator degrades at 20%.
        let strict = with_ping_block(target, "loss_degraded_pct = 20");
        let some_loss = [
            ("rtt_ms".to_string(), 3.0),
            ("rtt_max_ms".to_string(), 4.0),
            ("loss_pct".to_string(), 20.0),
        ];
        assert_eq!(
            PingMetric::new().describe(&strict, &facts(AlertChange::Degraded, None, &some_loss)),
            Some("router.local is losing 20% of pings".to_string())
        );
    }

    /// An IPv6 host reads as the target page shows it (`Address::display`,
    /// bare with no port), since no port follows it in a ping headline.
    #[test]
    fn describe_says_pings_are_answered_again() {
        let target = host_target("[2001:db8::1]", None);
        assert_eq!(
            PingMetric::new().describe(&target, &facts(AlertChange::Recovered, None, &[])),
            Some("2001:db8::1 answers pings again".to_string())
        );
        assert_eq!(
            PingMetric::new().describe(&target, &facts(AlertChange::Improved, None, &[])),
            Some("2001:db8::1 answers pings normally again".to_string())
        );
    }
}
