//! The disk fill forecast: when a mount will run out of space.
//!
//! Rationale (spec §5): a disk at 70% that loses a gigabyte every few
//! minutes is closer to an outage than one that has sat at 90% for a
//! year, and a percentage threshold alone sees only the second. So BEACON
//! keeps each mount's free space over the last hour, in memory, and fits
//! a least-squares line through it: a line rather than the first and last
//! points, so one noisy reading (a log rotated, a temp file written and
//! deleted) does not swing the forecast. It forecasts only from at least
//! five points spanning at least an hour, and only while free space is
//! shrinking; anything less is too little to say when the disk fills.
//!
//! Points are kept for 65 minutes, not 60: scrapes arrive one interval
//! apart, so a window of exactly an hour would rarely hold two points an
//! hour apart. Times are the scrapes' `at` (BEACON's clock), never an
//! exporter's. A point no newer than the last one kept (the same scrape
//! read twice, or a clock stepped back) adds nothing, so a shared scrape
//! is one point. History lives in memory only: it starts empty after a
//! restart or a target edit that repoints the exporter.
//!
//! An edit keeps the target's id (its name), and core re-spawns an edited
//! target's tasks without calling `forget`, so the history remembers the
//! exporter URL its points came from. A point from another URL starts the
//! target's history again: a mount called `/` on host B is not the `/` of
//! host A, and one line through both would forecast a disk filling that is
//! not. An edit that keeps the URL (a threshold, the mounts filter) keeps
//! the points, which are still that disk's.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use beacon_core::domain::TargetId;
use chrono::{DateTime, TimeDelta, Utc};

/// How long a point is kept: an hour plus one scrape interval's slack.
const KEEP: TimeDelta = TimeDelta::minutes(65);

/// The least time between the oldest and newest points to forecast from.
const SPAN: TimeDelta = TimeDelta::minutes(60);

/// The fewest points to forecast from.
const MIN_POINTS: usize = 5;

type Points = VecDeque<(DateTime<Utc>, f64)>;

/// Free-space points per (target, mount) over the last hour.
#[derive(Debug, Default)]
pub struct History {
    targets: Mutex<HashMap<TargetId, Scraped>>,
}

/// One target's points per mount, and the URL they were scraped from.
#[derive(Debug, Default)]
struct Scraped {
    source: String,
    mounts: HashMap<String, Points>,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a point scraped from `source` (the exporter URL) and drop
    /// points 65 minutes or more before `at`. A point no newer than the
    /// newest kept is ignored. A point from another source than the
    /// target's points drops them all first.
    pub fn add(&self, target: &TargetId, source: &str, mount: &str, at: DateTime<Utc>, avail: f64) {
        let mut map = self.lock();
        let scraped = map.entry(target.clone()).or_default();
        if scraped.source != source {
            *scraped = Scraped {
                source: source.to_string(),
                mounts: HashMap::new(),
            };
        }
        let points = scraped.mounts.entry(mount.to_string()).or_default();
        if points.back().is_some_and(|&(newest, _)| at <= newest) {
            return;
        }
        points.push_back((at, avail));
        while points.front().is_some_and(|&(t, _)| t <= at - KEEP) {
            points.pop_front();
        }
    }

    /// Hours until full: requires ≥ 5 points spanning ≥ 60 minutes (the
    /// oldest kept point may be exactly 60 min old) and a negative
    /// least-squares slope; `avail / -slope_per_hour`, with `avail` the
    /// newest point's. None otherwise.
    pub fn hours_to_full(&self, target: &TargetId, mount: &str) -> Option<f64> {
        let map = self.lock();
        let points = map.get(target)?.mounts.get(mount)?;
        let (&(oldest, _), &(newest, avail)) = (points.front()?, points.back()?);
        if points.len() < MIN_POINTS || newest - oldest < SPAN {
            return None;
        }
        let points: Vec<_> = points.iter().copied().collect();
        let slope = slope_per_hour(&points)?;
        (slope < 0.0).then(|| avail / -slope)
    }

    /// Drop every mount's points for a stopped target.
    pub fn forget(&self, target: &TargetId) {
        self.lock().remove(target);
    }

    /// The map; a poisoned lock still holds whole point lists, as each
    /// operation completes its change before it can panic.
    fn lock(&self) -> MutexGuard<'_, HashMap<TargetId, Scraped>> {
        self.targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Least-squares slope (units per hour) of (time, value) points; None for
/// fewer than 2 points or zero time spread.
pub fn slope_per_hour(points: &[(DateTime<Utc>, f64)]) -> Option<f64> {
    let &(first, _) = points.first()?;
    if points.len() < 2 {
        return None;
    }
    // Hours since the first point, so the sums stay small.
    let hours = |t: DateTime<Utc>| (t - first).num_milliseconds() as f64 / 3_600_000.0;
    let n = points.len() as f64;
    let mean_x = points.iter().map(|&(t, _)| hours(t)).sum::<f64>() / n;
    let mean_y = points.iter().map(|&(_, v)| v).sum::<f64>() / n;
    let (mut sxy, mut sxx) = (0.0, 0.0);
    for &(t, v) in points {
        let dx = hours(t) - mean_x;
        sxy += dx * (v - mean_y);
        sxx += dx * dx;
    }
    (sxx > 0.0).then(|| sxy / sxx)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use chrono::TimeDelta;

    use super::*;

    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;

    fn t0() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-09-27T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn minutes(m: i64) -> DateTime<Utc> {
        t0() + TimeDelta::minutes(m)
    }

    fn target() -> TargetId {
        TargetId("db".into())
    }

    /// The exporter URL every point here was scraped from.
    const SRC: &str = "http://db.internal:9100/metrics";

    /// 13 points 5 minutes apart over 60 minutes, losing 1 GiB per 10
    /// minutes and ending at 10 GiB, each plus `noise(i)`.
    fn shrinking(history: &History, noise: impl Fn(usize) -> f64) {
        for i in 0..13 {
            let avail = 10.0 * GIB + (12 - i) as f64 * 0.5 * GIB + noise(i);
            history.add(&target(), SRC, "/var", minutes(5 * i as i64), avail);
        }
    }

    #[test]
    fn slope_of_a_straight_line() {
        // 3 units lost per hour, sampled every 20 minutes.
        let points: Vec<_> = (0..4)
            .map(|i| (minutes(20 * i), 100.0 - f64::from(i as i32)))
            .collect();
        let slope = slope_per_hour(&points).unwrap();
        assert!((slope + 3.0).abs() < 1e-9, "{slope}");

        // Rising 2 per hour over half an hour.
        let points = [(minutes(0), 5.0), (minutes(30), 6.0)];
        let slope = slope_per_hour(&points).unwrap();
        assert!((slope - 2.0).abs() < 1e-9, "{slope}");

        assert_eq!(slope_per_hour(&[(minutes(0), 1.0)]), None, "one point");
        assert_eq!(slope_per_hour(&[]), None, "no point");
        assert_eq!(
            slope_per_hour(&[(minutes(5), 1.0), (minutes(5), 2.0)]),
            None,
            "no time spread"
        );
    }

    #[test]
    fn a_shrinking_disk_forecasts() {
        let history = History::new();
        shrinking(&history, |_| 0.0);
        // 6 GiB lost per hour with 10 GiB left: 1h40m.
        let hours = history.hours_to_full(&target(), "/var").unwrap();
        assert!((hours - 10.0 / 6.0).abs() < 1e-9, "{hours}");
        assert_eq!(history.hours_to_full(&target(), "/"), None, "another mount");
        assert_eq!(
            history.hours_to_full(&TargetId("web".into()), "/var"),
            None,
            "another target"
        );
    }

    #[test]
    fn flat_and_growing_do_not_forecast() {
        let flat = History::new();
        let growing = History::new();
        let flat_points: Vec<_> = (0..13).map(|i| (minutes(5 * i), 10.0 * GIB)).collect();
        let growing_points: Vec<_> = (0..13)
            .map(|i| (minutes(5 * i), 10.0 * GIB + i as f64 * GIB))
            .collect();
        for &(at, avail) in &flat_points {
            flat.add(&target(), SRC, "/", at, avail);
        }
        for &(at, avail) in &growing_points {
            growing.add(&target(), SRC, "/", at, avail);
        }
        assert_eq!(slope_per_hour(&flat_points), Some(0.0));
        assert!(slope_per_hour(&growing_points).is_some_and(|s| s > 0.0));
        assert_eq!(flat.hours_to_full(&target(), "/"), None, "flat");
        assert_eq!(growing.hours_to_full(&target(), "/"), None, "growing");
    }

    #[test]
    fn under_an_hour_or_under_five_points_does_not_forecast() {
        // Four points spanning an hour: too few.
        let few = History::new();
        for (m, gib) in [(0, 14.0), (20, 12.0), (40, 11.0), (60, 10.0)] {
            few.add(&target(), SRC, "/", minutes(m), gib * GIB);
        }
        assert_eq!(few.hours_to_full(&target(), "/"), None, "four points");
        // A point older than the newest (a clock step back) adds nothing.
        few.add(&target(), SRC, "/", minutes(50), 10.5 * GIB);
        assert_eq!(
            few.hours_to_full(&target(), "/"),
            None,
            "an out-of-order point is not a fifth"
        );
        // Nor does the newest scrape read twice.
        few.add(&target(), SRC, "/", minutes(60), 10.0 * GIB);
        assert_eq!(few.hours_to_full(&target(), "/"), None, "a repeat");

        let short = History::new();
        // Twelve points 5 minutes apart: 55 minutes, one short.
        for i in 0..12 {
            short.add(
                &target(),
                SRC,
                "/",
                minutes(5 * i),
                (20.0 - i as f64 * 0.5) * GIB,
            );
        }
        assert_eq!(short.hours_to_full(&target(), "/"), None, "55 minutes");
        // The thirteenth, exactly 60 minutes after the first: it forecasts.
        short.add(&target(), SRC, "/", minutes(60), 14.0 * GIB);
        assert!(
            short.hours_to_full(&target(), "/").is_some(),
            "13 points spanning 60 minutes"
        );
    }

    #[test]
    fn old_points_are_dropped() {
        let history = History::new();
        // Five points spanning 64 minutes: a forecast.
        for (m, gib) in [(0, 20.0), (61, 14.0), (62, 13.9), (63, 13.8), (64, 13.7)] {
            history.add(&target(), SRC, "/", minutes(m), gib * GIB);
        }
        assert!(
            history.hours_to_full(&target(), "/").is_some(),
            "64 minutes"
        );
        // A point at 66 minutes drops the one at 0 (over 65 minutes old):
        // what is left spans 5 minutes.
        history.add(&target(), SRC, "/", minutes(66), 13.6 * GIB);
        assert_eq!(history.hours_to_full(&target(), "/"), None, "dropped");

        // A point exactly 65 minutes old is dropped too; one just newer
        // stays.
        let dropped = History::new();
        let kept = History::new();
        for (m, gib) in [(0, 20.0), (62, 14.0), (63, 13.9), (64, 13.8), (65, 13.7)] {
            dropped.add(&target(), SRC, "/", minutes(m), gib * GIB);
        }
        for (m, gib) in [(1, 20.0), (62, 14.0), (63, 13.9), (64, 13.8), (65, 13.7)] {
            kept.add(&target(), SRC, "/", minutes(m), gib * GIB);
        }
        assert_eq!(
            dropped.hours_to_full(&target(), "/"),
            None,
            "65 minutes old: dropped, four remain"
        );
        assert!(
            kept.hours_to_full(&target(), "/").is_some(),
            "64 minutes old: kept, five remain"
        );

        let forgotten = History::new();
        shrinking(&forgotten, |_| 0.0);
        assert!(forgotten.hours_to_full(&target(), "/var").is_some());
        forgotten.forget(&TargetId("web".into()));
        assert!(
            forgotten.hours_to_full(&target(), "/var").is_some(),
            "another target's forget"
        );
        forgotten.forget(&target());
        assert_eq!(
            forgotten.hours_to_full(&target(), "/var"),
            None,
            "forgotten"
        );
    }

    #[test]
    fn a_noisy_series_follows_its_trend() {
        let noiseless = History::new();
        shrinking(&noiseless, |_| 0.0);
        let clean = noiseless.hours_to_full(&target(), "/var").unwrap();

        let noisy = History::new();
        shrinking(&noisy, |i| if i % 2 == 0 { 200.0 } else { -200.0 } * MIB);
        let hours = noisy.hours_to_full(&target(), "/var").unwrap();
        assert!(
            (hours - clean).abs() / clean < 0.10,
            "noisy {hours} vs clean {clean}"
        );
    }
}
