#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `checkin` metric turns what a heartbeat's job last reported into an
//! outcome, through `CheckinMetric::probe`, against a hand-rolled
//! `CheckIns` whose facts are scripted relative to the `now` the probe
//! reads at. So every case is at a fixed distance from the probe's own
//! clock, and "exactly period + grace" means exactly that.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::checkins::{CheckInError, CheckInFacts, CheckIns};
use beacon_core::domain::{Address, DownReason, HeartbeatToken, Outcome, Target};
use beacon_core::plugin::{Measurement, Metric};
use beacon_plugin_heartbeat::metrics::checkin::{verdict, CheckinConfig, CheckinMetric};
use chrono::{DateTime, TimeDelta, TimeZone, Utc};

const TOKEN: &str = "q3M1x0y7Vb2dQeFhK9sTzA";

type Script = Box<dyn Fn(DateTime<Utc>) -> Result<CheckInFacts, CheckInError> + Send + Sync>;

/// Answers each read from `script(now)`, and notes what it was asked.
struct FakeCheckIns {
    script: Script,
    reads: Mutex<Vec<(HeartbeatToken, DateTime<Utc>)>>,
}

#[async_trait]
impl CheckIns for FakeCheckIns {
    async fn read(
        &self,
        token: &HeartbeatToken,
        now: DateTime<Utc>,
    ) -> Result<CheckInFacts, CheckInError> {
        self.reads.lock().unwrap().push((token.clone(), now));
        (self.script)(now)
    }
}

fn target(block: Option<&str>) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.name = "nightly backup".into();
    t.address = Address::Heartbeat {
        token: HeartbeatToken::parse(TOKEN).unwrap(),
    };
    if let Some(block) = block {
        t.settings.insert(
            "heartbeat".to_string(),
            BTreeMap::from([("checkin".to_string(), toml::from_str(block).unwrap())]),
        );
    }
    t
}

/// Probe `target` once, with check-ins answered by `script`.
async fn probe(
    target: &Target,
    script: impl Fn(DateTime<Utc>) -> Result<CheckInFacts, CheckInError> + Send + Sync + 'static,
) -> Measurement {
    let fake = Arc::new(FakeCheckIns {
        script: Box::new(script),
        reads: Mutex::new(Vec::new()),
    });
    let m = CheckinMetric::new(fake.clone()).probe(target).await;
    let reads = fake.reads.lock().unwrap();
    assert_eq!(reads.len(), 1, "one read per probe");
    assert!(
        reads[0].0 == HeartbeatToken::parse(TOKEN).unwrap(),
        "the read is for the target's own token"
    );
    m
}

fn sample(m: &Measurement, name: &str) -> Option<f64> {
    m.samples.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
}

fn down(text: &str) -> Outcome {
    Outcome::Down {
        reason: DownReason::Check(text.into()),
    }
}

fn secs(n: i64) -> TimeDelta {
    TimeDelta::seconds(n)
}

const DAY: i64 = 86400;
const HOUR: i64 = 3600;

/// A BEACON start long before every other time in a case, so the case
/// reads as though BEACON has been listening throughout.
fn long_ago(now: DateTime<Utc>) -> DateTime<Utc> {
    now - secs(30 * DAY)
}

const RESTARTED: &str = "BEACON restarted; waiting for the next check-in";

#[tokio::test]
async fn a_recent_checkin_is_up_with_its_age() {
    let m = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(2 * DAY),
            last_ok: Some(now - secs(90)),
            last_fail: None,
            listening_since: long_ago(now),
        })
    })
    .await;

    assert_eq!(m.outcome, Outcome::Up { status: 0 });
    assert_eq!(m.latency, None);
    assert_eq!(sample(&m, "since_checkin_seconds"), Some(90.0));
    assert_eq!(sample(&m, "period_seconds"), Some(86400.0));
}

#[tokio::test]
async fn exactly_period_plus_grace_is_up_and_one_second_more_is_down() {
    let t = target(Some("period = \"10m\"\ngrace = \"5m\""));

    let at_limit = probe(&t, |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(DAY),
            last_ok: Some(now - secs(15 * 60)),
            last_fail: None,
            listening_since: long_ago(now),
        })
    })
    .await;
    assert_eq!(at_limit.outcome, Outcome::Up { status: 0 });
    assert_eq!(sample(&at_limit, "since_checkin_seconds"), Some(900.0));

    let past = probe(&t, |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(DAY),
            last_ok: Some(now - secs(15 * 60 + 1)),
            last_fail: None,
            listening_since: long_ago(now),
        })
    })
    .await;
    assert_eq!(
        past.outcome,
        down("no check-in for 15m (expected every 10m, grace 5m)")
    );
    assert_eq!(past.latency, None);
    assert_eq!(sample(&past, "since_checkin_seconds"), Some(901.0));
    assert_eq!(sample(&past, "period_seconds"), Some(600.0));
}

#[tokio::test]
async fn a_reported_failure_is_down_with_its_reason() {
    let with_reason = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(2 * DAY),
            last_ok: Some(now - secs(HOUR)),
            last_fail: Some((now - secs(10), Some("disk full".into()))),
            listening_since: long_ago(now),
        })
    })
    .await;
    assert_eq!(
        with_reason.outcome,
        down("the job reported a failure: disk full")
    );
    assert_eq!(sample(&with_reason, "since_checkin_seconds"), Some(3600.0));
    assert_eq!(sample(&with_reason, "period_seconds"), Some(86400.0));

    let without = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(2 * DAY),
            last_ok: Some(now - secs(HOUR)),
            last_fail: Some((now - secs(10), None)),
            listening_since: long_ago(now),
        })
    })
    .await;
    assert_eq!(without.outcome, down("the job reported a failure"));

    // A job whose very first report is a failure is Down at once, even
    // inside its first wait.
    let first_is_a_failure = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(60),
            last_ok: None,
            last_fail: Some((now - secs(10), Some("disk full".into()))),
            listening_since: long_ago(now),
        })
    })
    .await;
    assert_eq!(
        first_is_a_failure.outcome,
        down("the job reported a failure: disk full")
    );
    assert_eq!(sample(&first_is_a_failure, "since_checkin_seconds"), None);
}

/// Review Focus 3: a job that reports `/fail` and then succeeds on a retry
/// within the same second reads Up; the reverse order reads Down.
#[tokio::test]
async fn a_fail_then_an_ok_in_the_same_second_is_up() {
    // Both times inside one whole second, 400 ms apart.
    fn second(now: DateTime<Utc>) -> DateTime<Utc> {
        Utc.timestamp_opt(now.timestamp() - 60, 0).unwrap()
    }
    fn early(now: DateTime<Utc>) -> DateTime<Utc> {
        second(now) + TimeDelta::milliseconds(100)
    }
    fn late(now: DateTime<Utc>) -> DateTime<Utc> {
        second(now) + TimeDelta::milliseconds(500)
    }

    let fail_then_ok = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(DAY),
            last_ok: Some(late(now)),
            last_fail: Some((early(now), Some("flaky mount".into()))),
            listening_since: long_ago(now),
        })
    })
    .await;
    assert_eq!(fail_then_ok.outcome, Outcome::Up { status: 0 });

    let ok_then_fail = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(DAY),
            last_ok: Some(early(now)),
            last_fail: Some((late(now), Some("flaky mount".into()))),
            listening_since: long_ago(now),
        })
    })
    .await;
    assert_eq!(
        ok_then_fail.outcome,
        down("the job reported a failure: flaky mount")
    );
}

/// An Unmeasured streak opens a BEACON fault and alerts; waiting for a
/// job's first run is not BEACON's fault.
#[tokio::test]
async fn waiting_for_the_first_checkin_is_skipped_never_unmeasured() {
    let waiting = Outcome::Skipped {
        reason: "waiting for the first check-in".into(),
    };
    for first_seen_ago in [0, HOUR, DAY + HOUR, -60] {
        let m = probe(&target(None), move |now| {
            Ok(CheckInFacts {
                first_seen: now - secs(first_seen_ago),
                last_ok: None,
                last_fail: None,
                listening_since: long_ago(now),
            })
        })
        .await;
        assert_eq!(m.outcome, waiting, "first seen {first_seen_ago}s ago");
        assert_eq!(m.latency, None);
        assert_eq!(sample(&m, "since_checkin_seconds"), None);
        assert_eq!(sample(&m, "period_seconds"), Some(86400.0));
    }
}

#[tokio::test]
async fn never_checked_in_past_the_limit_is_down() {
    let m = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(DAY + HOUR + 1),
            last_ok: None,
            last_fail: None,
            listening_since: long_ago(now),
        })
    })
    .await;

    assert_eq!(m.outcome, down("no check-in since the target was added"));
    assert_eq!(sample(&m, "since_checkin_seconds"), None);
    assert_eq!(sample(&m, "period_seconds"), Some(86400.0));
}

#[tokio::test]
async fn a_read_failure_is_unmeasured_never_down() {
    let m = probe(&target(None), |_| {
        Err(CheckInError("database is locked".into()))
    })
    .await;

    assert_eq!(
        m.outcome,
        Outcome::Unmeasured {
            reason: "could not read check-ins: database is locked".into()
        }
    );
    assert_eq!(m.latency, None);
}

/// Review Focus 5: BEACON's clock is behind a check-in (an NTP step back).
#[tokio::test]
async fn a_checkin_in_the_future_is_up_not_negative() {
    for ahead_ms in [400, 5 * 60 * 1000] {
        let m = probe(&target(None), move |now| {
            Ok(CheckInFacts {
                first_seen: now - secs(DAY),
                last_ok: Some(now + TimeDelta::milliseconds(ahead_ms)),
                last_fail: None,
                listening_since: long_ago(now),
            })
        })
        .await;
        assert_eq!(m.outcome, Outcome::Up { status: 0 }, "{ahead_ms} ms ahead");
        assert_eq!(sample(&m, "since_checkin_seconds"), Some(0.0));
    }
}

/// User ruling 2026-09-27 (option b), as narrowed on 2026-11-12: a
/// check-in sent while BEACON was down was never received, so a stale
/// check-in whose due time this run did not listen through waits, Skipped,
/// until the run has listened through the next one or for a whole period +
/// grace. A run that listened through the whole time it was due proves the
/// miss at once.
#[tokio::test]
async fn a_restart_while_or_after_the_checkin_was_due_waits_for_the_next() {
    let restarted = Outcome::Skipped {
        reason: RESTARTED.into(),
    };
    // The last check-in 30 h ago, so the next was due from 7 h to 5 h ago;
    // BEACON started just now, and 6 h ago, inside that time.
    for started_ago in [0, 6 * HOUR] {
        let m = probe(&target(None), move |now| {
            Ok(CheckInFacts {
                first_seen: now - secs(40 * DAY),
                last_ok: Some(now - secs(30 * HOUR)),
                last_fail: None,
                listening_since: now - secs(started_ago),
            })
        })
        .await;
        assert_eq!(m.outcome, restarted, "started {started_ago}s ago");
        assert_eq!(m.latency, None);
        assert_eq!(sample(&m, "since_checkin_seconds"), Some(30.0 * 3600.0));
        assert_eq!(sample(&m, "period_seconds"), Some(86400.0));
    }

    // One second past the start + period + grace, the job has had a full
    // period + grace to check in while BEACON listened.
    let past = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(40 * DAY),
            last_ok: Some(now - secs(30 * HOUR)),
            last_fail: None,
            listening_since: now - secs(DAY + HOUR + 1),
        })
    })
    .await;
    assert_eq!(
        past.outcome,
        down("no check-in for 1d 6h (expected every 1d, grace 1h)")
    );

    // Started exactly period + grace ago, 18 h before the check-in was
    // due: the run listened through the whole time it was due.
    let listened = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(40 * DAY),
            last_ok: Some(now - secs(30 * HOUR)),
            last_fail: None,
            listening_since: now - secs(DAY + HOUR),
        })
    })
    .await;
    assert_eq!(
        listened.outcome,
        down("no check-in for 1d 6h (expected every 1d, grace 1h)")
    );
}

/// The owner's settings.
const NIGHTLY: Option<&str> = Some("period = \"1d\"\ngrace = \"2h\"");

const MINUTE: i64 = 60;

/// The outcome for a last check-in `ok_ago` seconds and a start
/// `started_ago` seconds before the probe's own `now`, against `block`.
async fn judged(block: Option<&str>, ok_ago: i64, started_ago: i64) -> Outcome {
    probe(&target(block), move |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(40 * DAY),
            last_ok: Some(now - secs(ok_ago)),
            last_fail: None,
            listening_since: now - secs(started_ago),
        })
    })
    .await
    .outcome
}

/// Each `(ok_ago, started_ago)` judged against `block`, beside it, so a
/// failure shows every row.
async fn rows(block: Option<&str>, cases: &[(i64, i64)]) -> Vec<(i64, i64, Outcome)> {
    let mut seen = Vec::new();
    for &(ok_ago, started_ago) in cases {
        seen.push((
            ok_ago,
            started_ago,
            judged(block, ok_ago, started_ago).await,
        ));
    }
    seen
}

/// Ruling 2026-11-12: the last check-in 26 h + 1 s ago, so the next was due
/// from 4 h + 1 s ago to 1 s ago. A run that started before that time
/// listened right through it, and the miss is Down at once.
#[tokio::test]
async fn a_restart_before_the_checkin_was_due_does_not_excuse_it() {
    let missed = down("no check-in for 1d 2h (expected every 1d, grace 2h)");
    let ok_ago = 26 * HOUR + 1;
    let early = 6 * HOUR + 35 * MINUTE;
    let earlier = 18 * HOUR + 35 * MINUTE;
    assert_eq!(
        rows(NIGHTLY, &[(ok_ago, early), (ok_ago, earlier)]).await,
        vec![(ok_ago, early, missed.clone()), (ok_ago, earlier, missed)]
    );
}

/// The due window opened 4 h + 1 s ago. A start exactly the 5-minute margin
/// before it listened through it; one second later did not.
#[tokio::test]
async fn a_restart_inside_the_margin_before_the_due_window_still_waits() {
    let ok_ago = 26 * HOUR + 1;
    let inside = 4 * HOUR + 300;
    let at_margin = 4 * HOUR + 301;
    assert_eq!(
        rows(NIGHTLY, &[(ok_ago, inside), (ok_ago, at_margin)]).await,
        vec![
            (
                ok_ago,
                inside,
                Outcome::Skipped {
                    reason: RESTARTED.into()
                }
            ),
            (
                ok_ago,
                at_margin,
                down("no check-in for 1d 2h (expected every 1d, grace 2h)")
            ),
        ]
    );
}

/// A start inside the time the check-in was due (00:35 to 04:35 for a
/// 02:35 job): it may have been sent and lost.
#[tokio::test]
async fn a_restart_while_the_checkin_was_due_still_waits() {
    let restarted = Outcome::Skipped {
        reason: RESTARTED.into(),
    };
    let ok_ago = 26 * HOUR + 1;
    let late = HOUR + 35 * MINUTE;
    let at_open = 4 * HOUR;
    assert_eq!(
        rows(NIGHTLY, &[(ok_ago, late), (ok_ago, at_open)]).await,
        vec![
            (ok_ago, late, restarted.clone()),
            (ok_ago, at_open, restarted)
        ]
    );
}

/// The first check-in after the last one was due before this run started,
/// so it is excused; the second was due from 44 h to 52 h after it (2 × 22 h
/// to 2 × 26 h), and a run started 8 h 35 min before that closed
/// listened through it.
#[tokio::test]
async fn after_a_lost_checkin_the_next_due_window_decides() {
    let at_close = (52 * HOUR, 8 * HOUR + 35 * MINUTE);
    let past_close = (52 * HOUR + 1, 8 * HOUR + 35 * MINUTE + 1);
    assert_eq!(
        rows(NIGHTLY, &[at_close, past_close]).await,
        vec![
            (
                at_close.0,
                at_close.1,
                Outcome::Skipped {
                    reason: RESTARTED.into()
                }
            ),
            (
                past_close.0,
                past_close.1,
                down("no check-in for 2d 4h (expected every 1d, grace 2h)")
            ),
        ]
    );
}

/// With `grace` as long as `period` the due windows cover all time, so
/// only today's rule proves a miss: a whole period + grace of listening.
#[tokio::test]
async fn with_grace_as_long_as_the_period_only_a_whole_limit_of_listening_proves_a_miss() {
    let block = Some("period = \"1h\"\ngrace = \"1h\"");
    let at_limit = (3 * HOUR, 2 * HOUR);
    let past_limit = (3 * HOUR, 2 * HOUR + 1);
    assert_eq!(
        rows(block, &[at_limit, past_limit]).await,
        vec![
            (
                at_limit.0,
                at_limit.1,
                Outcome::Skipped {
                    reason: RESTARTED.into()
                }
            ),
            (
                past_limit.0,
                past_limit.1,
                down("no check-in for 3h (expected every 1h, grace 1h)")
            ),
        ]
    );
}

/// A start stamped an hour after `now` (the clock stepped back since)
/// proves nothing.
#[tokio::test]
async fn a_clock_behind_the_start_proves_nothing() {
    assert_eq!(
        judged(None, 30 * HOUR, -HOUR).await,
        Outcome::Skipped {
            reason: RESTARTED.into()
        }
    );
}

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

/// Ruling 2026-11-12's worked case, on `verdict` itself: a 02:35 nightly
/// backup with period 1d and grace 2h that last checked in on Monday
/// 2026-11-09, and BEACON started at the times listed.
#[test]
fn the_owners_week_is_judged_hour_by_hour() {
    let config = CheckinConfig {
        interval: Duration::from_secs(30),
        period: Duration::from_secs(86400),
        grace: Duration::from_secs(2 * 3600),
    };
    let last_ok = at("2026-11-09T02:35:00Z");
    let up = Outcome::Up { status: 0 };
    let restarted = Outcome::Skipped {
        reason: RESTARTED.into(),
    };
    let expected = vec![
        // Started Monday 22:00, before Tuesday's 00:35 to 04:35.
        ("2026-11-09T22:00:00Z", "2026-11-10T04:35:00Z", up),
        (
            "2026-11-09T22:00:00Z",
            "2026-11-10T04:35:01Z",
            down("no check-in for 1d 2h (expected every 1d, grace 2h)"),
        ),
        // Started inside Tuesday's window: the next is Tue 22:35 to Wed 06:35.
        (
            "2026-11-10T03:00:00Z",
            "2026-11-10T04:36:00Z",
            restarted.clone(),
        ),
        (
            "2026-11-10T03:00:00Z",
            "2026-11-11T02:34:00Z",
            restarted.clone(),
        ),
        (
            "2026-11-10T10:00:00Z",
            "2026-11-10T21:59:00Z",
            restarted.clone(),
        ),
        // Started Tuesday 22:00, before the Tue 22:35 to Wed 06:35 window.
        ("2026-11-10T22:00:00Z", "2026-11-11T06:35:00Z", restarted),
        (
            "2026-11-10T22:00:00Z",
            "2026-11-11T06:35:01Z",
            down("no check-in for 2d 4h (expected every 1d, grace 2h)"),
        ),
    ];
    let seen: Vec<_> = expected
        .iter()
        .map(|(started, now, _)| {
            let facts = CheckInFacts {
                first_seen: at("2026-10-09T02:35:00Z"),
                last_ok: Some(last_ok),
                last_fail: None,
                listening_since: at(started),
            };
            (*started, *now, verdict(&facts, &config, at(now)).outcome)
        })
        .collect();
    assert_eq!(seen, expected);
}

/// The restart wait holds only a check-in made before the start: one made
/// after it has been listened for, so a miss after it is Down on time.
#[tokio::test]
async fn a_miss_after_a_checkin_made_since_the_start_is_down_on_time() {
    let t = target(Some("period = \"10m\"\ngrace = \"5m\""));
    let at_limit = probe(&t, |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(DAY),
            last_ok: Some(now - secs(15 * 60)),
            last_fail: None,
            listening_since: now - secs(15 * 60 + 1),
        })
    })
    .await;
    assert_eq!(at_limit.outcome, Outcome::Up { status: 0 });

    let past = probe(&t, |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(DAY),
            last_ok: Some(now - secs(15 * 60 + 1)),
            last_fail: None,
            listening_since: now - secs(15 * 60 + 2),
        })
    })
    .await;
    assert_eq!(
        past.outcome,
        down("no check-in for 15m (expected every 10m, grace 5m)")
    );
}

/// A reported failure is the job's own word, restart or not.
#[tokio::test]
async fn a_reported_failure_is_down_right_after_a_restart() {
    let m = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(40 * DAY),
            last_ok: Some(now - secs(30 * HOUR)),
            last_fail: Some((now - secs(29 * HOUR), Some("disk full".into()))),
            listening_since: now - secs(60),
        })
    })
    .await;
    assert_eq!(m.outcome, down("the job reported a failure: disk full"));
}

/// A token first seen before a restart, never checked in: the first wait
/// runs from the later of first seen and BEACON's start.
#[tokio::test]
async fn the_first_wait_runs_from_the_later_of_first_seen_and_the_start() {
    let waiting = Outcome::Skipped {
        reason: "waiting for the first check-in".into(),
    };
    for started_ago in [0, HOUR, DAY + HOUR] {
        let m = probe(&target(None), move |now| {
            Ok(CheckInFacts {
                first_seen: now - secs(3 * DAY),
                last_ok: None,
                last_fail: None,
                listening_since: now - secs(started_ago),
            })
        })
        .await;
        assert_eq!(m.outcome, waiting, "started {started_ago}s ago");
        assert_eq!(sample(&m, "since_checkin_seconds"), None);
    }

    let past = probe(&target(None), |now| {
        Ok(CheckInFacts {
            first_seen: now - secs(3 * DAY),
            last_ok: None,
            last_fail: None,
            listening_since: now - secs(DAY + HOUR + 1),
        })
    })
    .await;
    assert_eq!(past.outcome, down("no check-in since the target was added"));
}
