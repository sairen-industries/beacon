//! `beacon replay`: measure analysts against recorded history.
//!
//! Rationale (row 3.3): an operator points this at a BEACON database and
//! learns, before trusting an analyst, how often it raises episodes, how
//! many of them a real incident explains, and (with `--inject`) how many
//! synthetic faults it catches and how fast.
//!
//! - **The fault names live here, in the binary.** `latency-step` and
//!   `ttfb-drift` name samples (`latency_ms`, `ttfb_ms`), and core knows no
//!   plugin's sample names, so `beacon_core::replay` takes a generic
//!   `Injection` and this module maps each name onto one.
//! - **The database is read-only.** `beacon_core::replay::replay` opens it
//!   with SQLite `mode=ro` and never migrates it, so this is safe against
//!   the file a running daemon holds open. A database of another schema
//!   version, an unknown target or an unknown analyst is an error: it
//!   reaches stderr through `anyhow` and `main` exits non-zero.
//! - **The same plugins as the daemon.** Analysts come from
//!   `wiring::load_plugins(CONFIGURED_PLUGIN_IDS, ..)`, so replay measures
//!   exactly what the daemon would run. Replay never probes, so its deps
//!   are `PluginDeps::detached()`: a check-in read fails rather than
//!   touching a database.
//! - **Outages are kept out, as live** (slice 20). `--no-exclusion` replays
//!   every probe, to compare false-positive numbers before and after on
//!   the same database. `--recoveries` adds how long the availability
//!   metrics' samples took to come back to normal after each recovery,
//!   which is what the settling period is measured from.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use beacon_core::replay::{
    AnalystReport, Fault, Injection, Recovery, ReplayEpisode, ReplayOptions, ReplayReport,
};

use crate::wiring::{load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};

/// A named synthetic fault.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectKind {
    /// Latency triples for 30 minutes.
    LatencyStep,
    /// TTFB ramps to double over an hour, then holds for 30 minutes.
    TtfbDrift,
}

/// `beacon replay`'s arguments.
#[derive(clap::Args, Debug, Clone)]
pub struct ReplayArgs {
    /// The BEACON database to replay. It is opened read-only.
    #[arg(long)]
    pub db: PathBuf,

    /// Only this target.
    #[arg(long)]
    pub target: Option<String>,

    /// Only analysts with this id.
    #[arg(long)]
    pub analyst: Option<String>,

    /// Also run a second pass with this synthetic fault.
    #[arg(long, value_enum)]
    pub inject: Option<InjectKind>,

    /// Replay every probe, outages included, as before slice 20.
    #[arg(long)]
    pub no_exclusion: bool,

    /// Also report how long samples took to come back to normal after each
    /// recovery (always in the JSON report).
    #[arg(long)]
    pub recoveries: bool,

    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
}

/// The injection a named fault stands for.
pub fn injection_for(kind: InjectKind) -> Injection {
    match kind {
        InjectKind::LatencyStep => Injection {
            sample: "latency_ms".into(),
            fault: Fault::Step {
                factor: 3.0,
                duration: Duration::from_secs(30 * 60),
            },
        },
        InjectKind::TtfbDrift => Injection {
            sample: "ttfb_ms".into(),
            fault: Fault::Drift {
                factor: 2.0,
                ramp: Duration::from_secs(60 * 60),
                hold: Duration::from_secs(30 * 60),
            },
        },
    }
}

/// A human-readable report: the database's schema version, then one block
/// per target, one line per analyst.
///
/// With `recoveries`, it ends with the median and maximum time the
/// availability metrics' samples took to come back to normal.
pub fn render_text(report: &ReplayReport, recoveries: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "database schema version {}", report.schema_version);
    for target in &report.targets {
        let _ = writeln!(out, "== {} ==", target.target);
        for analyst in &target.analysts {
            render_analyst(&mut out, analyst);
        }
    }
    if recoveries {
        render_recoveries(&mut out, &report.recoveries);
    }
    out
}

/// One line: how many recoveries, the median and maximum time back to
/// normal, and how many could not be measured.
fn render_recoveries(out: &mut String, recoveries: &[Recovery]) {
    let mut secs: Vec<f64> = recoveries
        .iter()
        .filter_map(|r| r.back_to_normal_after)
        .map(|d| d.as_secs_f64())
        .collect();
    secs.sort_by(f64::total_cmp);
    let unmeasured = recoveries.len() - secs.len();
    let n = secs.len();
    let median = match n {
        0 => None,
        _ if n % 2 == 1 => secs.get(n / 2).copied(),
        _ => match (secs.get(n / 2 - 1), secs.get(n / 2)) {
            (Some(a), Some(b)) => Some((a + b) / 2.0),
            _ => None,
        },
    };
    let back = match (median, secs.last()) {
        (Some(median), Some(max)) => {
            format!("back to normal after median {median:.0} s, maximum {max:.0} s")
        }
        _ => "none measured back to normal".to_string(),
    };
    let _ = writeln!(
        out,
        "{} recoveries: {back}; {unmeasured} never measured",
        recoveries.len()
    );
}

fn render_analyst(out: &mut String, a: &AnalystReport) {
    let name = format!("{}/{}", a.plugin, a.analyst);
    if !a.not_applicable.is_empty() {
        let _ = writeln!(
            out,
            "{name}: not applicable: needs {}",
            a.not_applicable.join(", ")
        );
        return;
    }
    let warm = match a.warm_up_ended {
        Some(at) => format!("warm-up ended {at}"),
        None => "still warming up".to_string(),
    };
    let span = match (a.span_start, a.span_end) {
        (Some(start), Some(end)) => format!(" from {start} to {end}"),
        _ => String::new(),
    };
    let _ = writeln!(
        out,
        "{name}: {} samples{span}, {warm}, {} episodes ({:.2} episodes/day), {} explained, {} false-positive candidate(s)",
        a.samples,
        a.episodes.len(),
        a.episodes_per_day,
        a.explained,
        a.false_positive_candidates.len(),
    );
    if !a.by_cause.is_empty() {
        let split: Vec<String> = a
            .by_cause
            .iter()
            .map(|(cause, n)| format!("{cause} {n}"))
            .collect();
        let _ = writeln!(out, "  episodes by cause: {}", split.join(", "));
    }
    for e in &a.false_positive_candidates {
        render_episode(out, e);
    }
    if let Some(inj) = &a.injection {
        let delay = match inj.median_delay_secs {
            Some(secs) => format!(", median delay {secs:.0} s"),
            None => String::new(),
        };
        let _ = writeln!(
            out,
            "  injected {} faults: {} detected ({:.0}%){delay}",
            inj.faults,
            inj.detected,
            inj.detection_rate * 100.0,
        );
    }
}

fn render_episode(out: &mut String, e: &ReplayEpisode) {
    let _ = writeln!(
        out,
        "    {} \u{2013} {} \u{d7}{} {}",
        e.first_at, e.last_at, e.count, e.summary
    );
    if let Some(detail) = &e.detail {
        let _ = writeln!(out, "      {detail}");
    }
}

/// The replay options `args` ask for: outages are excluded unless
/// `--no-exclusion` is passed, with the default settling period.
pub fn replay_options(args: &ReplayArgs) -> ReplayOptions {
    ReplayOptions {
        target: args.target.clone(),
        analyst: args.analyst.clone(),
        inject: args.inject.map(injection_for),
        exclusion: !args.no_exclusion,
        ..ReplayOptions::default()
    }
}

/// Run the replay and print its report to stdout.
///
/// Errors (an unreadable database, another schema version, an unknown
/// target or analyst) propagate, so `main` exits non-zero with the message
/// on stderr.
pub async fn run(args: ReplayArgs) -> anyhow::Result<()> {
    let plugins = load_plugins(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached())?;
    let options = replay_options(&args);
    let report = beacon_core::replay::replay(&args.db, &plugins, &options).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render_text(&report, args.recoveries));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use beacon_core::replay::{
        AnalystReport, Fault, Recovery, ReplayEpisode, ReplayReport, TargetReport,
    };
    use chrono::{TimeZone, Utc};
    use std::collections::BTreeMap;
    use std::time::Duration;

    #[test]
    fn the_named_faults_match_the_spec() {
        let s = injection_for(InjectKind::LatencyStep);
        assert_eq!(s.sample, "latency_ms");
        assert_eq!(
            s.fault,
            Fault::Step {
                factor: 3.0,
                duration: Duration::from_secs(1_800)
            }
        );
        let d = injection_for(InjectKind::TtfbDrift);
        assert_eq!(d.sample, "ttfb_ms");
        assert_eq!(
            d.fault,
            Fault::Drift {
                factor: 2.0,
                ramp: Duration::from_secs(3_600),
                hold: Duration::from_secs(1_800)
            }
        );
    }

    #[test]
    fn the_text_report_names_each_analyst_and_lists_false_positive_candidates() {
        let at = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
        let ep = ReplayEpisode {
            first_at: at,
            last_at: at,
            count: 1,
            severity: "info".into(),
            summary: "x=500".into(),
            detail: None,
        };
        let report = ReplayReport {
            schema_version: 4,
            targets: vec![TargetReport {
                target: "shop".into(),
                analysts: vec![AnalystReport {
                    plugin: "web-vitals".into(),
                    analyst: "baseline".into(),
                    not_applicable: vec![],
                    samples: 1_000,
                    span_start: Some(at),
                    span_end: Some(at),
                    warm_up_ended: Some(at),
                    episodes: vec![ep.clone()],
                    episodes_per_day: 1.5,
                    explained: 0,
                    false_positive_candidates: vec![ep],
                    by_cause: BTreeMap::new(),
                    injection: None,
                }],
            }],
            recoveries: vec![],
        };
        let text = render_text(&report, false);
        assert!(text.contains("shop"), "{text}");
        assert!(text.contains("web-vitals/baseline"), "{text}");
        assert!(text.contains("1000 samples"), "{text}");
        assert!(text.contains("1.50 episodes/day"), "{text}");
        assert!(text.contains("x=500"), "{text}");
    }

    /// Spec section 8 lists the time span in the real-history report, and
    /// episodes/day means nothing without it; the detail is what an
    /// operator judges a false-positive candidate by.
    #[test]
    fn the_text_report_shows_the_span_the_schema_and_each_candidates_detail() {
        let start = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
        let end = Utc.timestamp_opt(1_700_345_600, 0).unwrap();
        let ep = ReplayEpisode {
            first_at: start,
            last_at: start,
            count: 1,
            severity: "info".into(),
            summary: "x=500".into(),
            detail: Some("x 500 ms, expected ~10 ms".into()),
        };
        let report = ReplayReport {
            schema_version: 4,
            targets: vec![TargetReport {
                target: "shop".into(),
                analysts: vec![AnalystReport {
                    plugin: "web-vitals".into(),
                    analyst: "baseline".into(),
                    not_applicable: vec![],
                    samples: 1_000,
                    span_start: Some(start),
                    span_end: Some(end),
                    warm_up_ended: Some(start),
                    episodes: vec![ep.clone()],
                    episodes_per_day: 0.25,
                    explained: 0,
                    false_positive_candidates: vec![ep],
                    by_cause: BTreeMap::new(),
                    injection: None,
                }],
            }],
            recoveries: vec![],
        };
        let text = render_text(&report, false);
        assert!(text.contains("schema version 4"), "{text}");
        assert!(
            text.contains(&format!("1000 samples from {start} to {end}")),
            "{text}"
        );
        assert!(text.contains("x 500 ms, expected ~10 ms"), "{text}");
    }

    /// Slice 20: the operator reads the episodes split by the cause of the
    /// nearest diagnosed incident, so false-positive candidates beside a
    /// planned stop are told apart from those beside nothing. The line says
    /// "episodes by cause" because the split counts every episode, the
    /// explained ones too, not only the candidates printed above it.
    #[test]
    fn the_text_report_splits_episodes_by_cause() {
        let at = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
        let ep = ReplayEpisode {
            first_at: at,
            last_at: at,
            count: 1,
            severity: "info".into(),
            summary: "x=500".into(),
            detail: None,
        };
        let analyst = |by_cause: BTreeMap<String, u32>| AnalystReport {
            plugin: "web-vitals".into(),
            analyst: "baseline".into(),
            not_applicable: vec![],
            samples: 1_000,
            span_start: Some(at),
            span_end: Some(at),
            warm_up_ended: Some(at),
            episodes: vec![ep.clone(), ep.clone(), ep.clone()],
            episodes_per_day: 3.0,
            explained: 1,
            false_positive_candidates: vec![ep.clone(), ep.clone()],
            by_cause,
            injection: None,
        };
        let report = |by_cause| ReplayReport {
            schema_version: 10,
            targets: vec![TargetReport {
                target: "shop".into(),
                analysts: vec![analyst(by_cause)],
            }],
            recoveries: vec![],
        };
        let split: BTreeMap<String, u32> = [("clean_stop", 1), ("crash", 1), ("uncategorised", 1)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let text = render_text(&report(split), false);
        assert!(
            text.contains("  episodes by cause: clean_stop 1, crash 1, uncategorised 1"),
            "{text}"
        );
        let none = render_text(&report(BTreeMap::new()), false);
        assert!(!none.contains("by cause"), "{none}");
    }

    /// `--recoveries` is how the proof measures the settling period, so the
    /// text names how long the samples took to come back: the median and
    /// the longest, with the recoveries that never came back counted apart.
    #[test]
    fn the_text_report_shows_recoveries_only_when_asked() {
        let at = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
        let recovery = |secs: Option<u64>| Recovery {
            target: "shop".into(),
            plugin: "web-vitals".into(),
            metric: "uptime".into(),
            sample: "latency_ms".into(),
            recovered_at: at,
            back_to_normal_after: secs.map(Duration::from_secs),
        };
        let report = ReplayReport {
            schema_version: 10,
            targets: vec![],
            recoveries: vec![
                recovery(Some(60)),
                recovery(Some(30)),
                recovery(Some(240)),
                recovery(None),
            ],
        };
        let text = render_text(&report, true);
        assert!(
            text.contains(
                "4 recoveries: back to normal after median 60 s, maximum 240 s; 1 never measured"
            ),
            "{text}"
        );
        assert!(!render_text(&report, false).contains("recoveries"));
    }

    /// `beacon replay`'s arguments, parsed as `main` parses them.
    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        replay: ReplayArgs,
    }

    fn parsed(argv: &[&str]) -> ReplayOptions {
        use clap::Parser as _;
        let cli =
            Cli::try_parse_from(std::iter::once("replay").chain(argv.iter().copied())).unwrap();
        replay_options(&cli.replay)
    }

    /// Replay keeps outages out by default, as live does; `--no-exclusion`
    /// is the only way to replay every probe, for a before-and-after
    /// comparison on the same database.
    #[test]
    fn no_exclusion_turns_the_window_off_and_it_is_on_by_default() {
        let default = parsed(&["--db", "beacon.db"]);
        assert!(default.exclusion, "{default:?}");
        assert_eq!(default.settle, beacon_core::exclusion::SETTLE);

        let off = parsed(&["--db", "beacon.db", "--no-exclusion"]);
        assert!(!off.exclusion, "{off:?}");
        assert_eq!(off.settle, beacon_core::exclusion::SETTLE);
    }
}
