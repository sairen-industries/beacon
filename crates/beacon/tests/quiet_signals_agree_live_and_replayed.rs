//! A wobble and a lone spike show nothing, a slowdown shows from its second
//! probe, and the live analyst host and `beacon replay` agree on all of it.
//!
//! Rationale: the floor (`intelligence/floor.rs` in the `web-vitals`
//! plugin) lives inside each analyst's `observe` so that the daemon and
//! replay cannot apply different rules. The analysts' own tests call
//! `observe` by hand. Only the analysts the real wiring builds, fed by the
//! real host into a real store, and the same file then replayed, prove that
//! what a replay reports is what the dashboard would list.
//!
//! The host is driven by hand, as `outages_are_kept_out_of_learning.rs` in
//! core does. A history made by the real scheduler would take minutes of
//! wall clock; the host reads time from each result's `at`, so recorded
//! times do as well. The scheduler-to-host hop is proven by
//! `replay_agrees_with_live.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::analyst_host::{AnalystHost, AnalystSlot, HostConfig};
use beacon_core::domain::{Outcome, ProbeResult, Signal, Target, TargetId, TargetKey};
use beacon_core::plugin::{Analyst, Plugin};
use beacon_core::replay::{replay, ReplayEpisode, ReplayOptions};
use beacon_core::status_board::AnalystStatusBoard;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{SignalRow, Store};
use beacon_daemon::wiring::analyst_factory_for;
use beacon_plugin_web_vitals::WebVitalsPlugin;
use chrono::{DateTime, TimeZone, Utc};
use tokio_util::sync::CancellationToken;

/// Probes in the history: tick `k` is at `t0 + 30·k` seconds.
const TICKS: i64 = 1404;

/// The last tick's latency, seen nowhere else in the history.
const LAST_LATENCY: f64 = 3.25;

fn at(tick: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap() + chrono::Duration::seconds(30 * tick)
}

/// What `uptime` read at `tick`.
///
/// | Ticks | Latency | From the replay of the owner's instance |
/// |---|---|---|
/// | 1300 to 1303 | 6 ms | App02's 3 ms wobble |
/// | 1341 | 152 ms | media-server's lone spike |
/// | 1400 to 1402 | 152 ms | a slowdown of three probes |
/// | 1403 | 3.25 ms | the last value |
/// | otherwise | 2, 2.5, 3 ms in turn | normal; 90th percentile 3 ms |
fn latency_ms(tick: i64) -> f64 {
    match tick {
        1300..=1303 => 6.0,
        1341 => 152.0,
        1400..=1402 => 152.0,
        1403 => LAST_LATENCY,
        _ => [2.0, 2.5, 3.0][(tick % 3) as usize],
    }
}

/// What `perf` read at an even `tick`: 6 ms in the wobble, otherwise 2.5
/// and 3 ms in turn.
fn ttfb_ms(tick: i64) -> f64 {
    match tick {
        1300..=1303 => 6.0,
        _ => [2.5, 3.0][((tick / 2) % 2) as usize],
    }
}

fn result(target: &Target, metric: &str, tick: i64, sample: &str, value: f64) -> ProbeResult {
    ProbeResult {
        key: TargetKey::new(target.id.clone(), "web-vitals", metric),
        at: at(tick),
        outcome: Outcome::Up { status: 200 },
        latency: Some(Duration::from_millis(3)),
        samples: vec![(sample.into(), value)],
    }
}

/// The whole history, in the order the daemon would record it: `uptime`
/// every tick, `perf` every second tick in the same second, `tls` every
/// 120th tick, last in its second.
fn history(target: &Target) -> Vec<ProbeResult> {
    let mut out = Vec::new();
    for tick in 0..TICKS {
        out.push(result(
            target,
            "uptime",
            tick,
            "latency_ms",
            latency_ms(tick),
        ));
        if tick % 2 == 0 {
            out.push(result(target, "perf", tick, "ttfb_ms", ttfb_ms(tick)));
        }
        if tick % 120 == 0 {
            out.push(result(target, "tls", tick, "days_remaining", 60.0));
        }
    }
    out
}

/// Records every `latency_ms` it observes, and signals nothing. It is the
/// host's last slot, so once it has seen a result the real analysts have
/// finished it too.
struct Recording(Arc<Mutex<Vec<f64>>>);

#[async_trait]
impl Analyst for Recording {
    fn id(&self) -> &str {
        "recording"
    }
    fn inputs(&self) -> &[&str] {
        &["latency_ms"]
    }
    async fn observe(&mut self, _t: &TargetId, s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.0.lock().unwrap().push(s[0]);
        vec![]
    }
}

/// An episode's fields that live and replay must agree on.
type Shown = (
    DateTime<Utc>,
    DateTime<Utc>,
    u64,
    String,
    String,
    Option<String>,
);

/// `analyst`'s stored episodes, oldest first.
fn live_episodes(rows: &[SignalRow], analyst: &str) -> Vec<Shown> {
    let mut shown: Vec<Shown> = rows
        .iter()
        .filter(|r| r.plugin_id == "web-vitals" && r.analyst_id == analyst)
        .map(|r| {
            (
                r.first_at,
                r.last_at,
                r.count,
                r.severity.clone(),
                r.summary.clone(),
                r.detail.clone(),
            )
        })
        .collect();
    shown.sort();
    shown
}

/// A replayed analyst's episodes, oldest first.
fn replayed_episodes(episodes: &[ReplayEpisode]) -> Vec<Shown> {
    let mut shown: Vec<Shown> = episodes
        .iter()
        .map(|e| {
            (
                e.first_at,
                e.last_at,
                e.count,
                e.severity.clone(),
                e.summary.clone(),
                e.detail.clone(),
            )
        })
        .collect();
    shown.sort();
    shown
}

#[tokio::test]
async fn a_wobble_and_a_lone_spike_show_nothing_live_and_replayed_alike() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.db");
    let target = beacon_core::testing::sample_target();
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebVitalsPlugin::new())];

    // Live: the analysts the real wiring builds for this target, in a real
    // host, writing to a real store.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let rows = {
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&path).unwrap());
        let mut slots = analyst_factory_for(plugins.clone())(&target);
        let running: Vec<&str> = slots
            .iter()
            .filter_map(|s| match s {
                AnalystSlot::Run { analyst, .. } => Some(analyst.id()),
                AnalystSlot::NotApplicable { .. } => None,
            })
            .collect();
        assert_eq!(
            running,
            ["baseline"],
            "the wiring must run the baseline analyst for an https target"
        );
        slots.push(AnalystSlot::Run {
            plugin_id: "test".into(),
            analyst: Box::new(Recording(Arc::clone(&seen))),
        });
        let host = AnalystHost::spawn(
            target.id.clone(),
            slots,
            BTreeSet::from([("web-vitals".to_string(), "uptime".to_string())]),
            Arc::clone(&store),
            AnalystStatusBoard::default(),
            HostConfig {
                queue: 4096,
                ..HostConfig::default()
            },
            &CancellationToken::new(),
        );
        for r in history(&target) {
            store.record(&r).await.unwrap();
            host.feed().offer(&r);
        }
        assert_eq!(
            host.feed().dropped(),
            0,
            "every result must reach the analysts"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        while !seen.lock().unwrap().contains(&LAST_LATENCY) {
            assert!(
                std::time::Instant::now() < deadline,
                "the host never reached the last result; the recorder saw {} of {TICKS}",
                seen.lock().unwrap().len()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        host.stop().await;
        store.signals(&target.id, 1000).await.unwrap()
    };

    // Replay, over the file the live side wrote.
    let report = replay(&path, &plugins, &ReplayOptions::default())
        .await
        .unwrap();
    assert_eq!(report.targets.len(), 1, "{report:?}");
    let replayed = |analyst: &str| {
        let r = report.targets[0]
            .analysts
            .iter()
            .find(|a| a.plugin == "web-vitals" && a.analyst == analyst)
            .unwrap_or_else(|| panic!("replay did not run {analyst}"));
        assert!(r.not_applicable.is_empty(), "{r:?}");
        replayed_episodes(&r.episodes)
    };

    // 1. What the dashboard would list is what replay reports.
    let live_baseline = live_episodes(&rows, "baseline");
    assert_eq!(
        live_baseline,
        replayed("baseline"),
        "baseline: the stored episodes (left) must equal the replayed ones (right)"
    );

    // 2. baseline shows the slowdown from its second probe, and neither the
    // wobble nor the lone spike.
    assert_eq!(
        live_baseline,
        vec![(
            at(1401),
            at(1402),
            2,
            "info".to_string(),
            "latency 152ms is above the 90th percentile of recent history (3ms)".to_string(),
            None,
        )],
        "baseline must show one episode, the slowdown from its second probe (tick 1401), \
         and nothing for the wobble (ticks 1300 to 1303) or the lone spike (tick 1341)"
    );
}
