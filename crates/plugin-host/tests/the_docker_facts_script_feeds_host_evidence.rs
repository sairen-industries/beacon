#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Docker facts script's own output, served by an exporter, is read by
//! `HostEvidence` as the container's facts and its stop request.
//!
//! Rationale: the script and `HostEvidence` agree on metric names, label
//! names and units only through this test. It replays a real `docker stop`
//! through the script, in the order Docker 29.5.2 logs it (SIGTERM kill,
//! stop, die, with the stop 55 ms after the exit and in the next second),
//! serves the `.prom` file it wrote, checks what BEACON reads back, and
//! checks that the cause verifier calls it a clean stop. A stop whose kill
//! dockerd's event history lost is replayed too, and must read as unknown,
//! never as a crash. It also runs the script's own unittest file, so `cargo
//! test` covers the script. Python 3 is required: when `python3` is missing
//! the test fails, it never skips.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use beacon_core::cause::{classify, CauseRules};
use beacon_core::diagnosis::{
    Cause, ChangeAction, ChangeEvent, EvidenceBundle, Fact, IncidentRef, ScopeItem,
    StoredChangeEvent, Verdict,
};
use beacon_core::domain::{Address, Target, TargetId, TargetKey};
use beacon_core::evidence::{ChangeSource, FactSource, SourceContext, SourceError};
use beacon_plugin_host::evidence::HostEvidence;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, TestServer};
use chrono::{DateTime, Utc};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

/// A fresh, empty directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        // The tests run in parallel, and the clock alone does not tell
        // them apart (macOS gives whole microseconds): two replays sharing
        // a directory would delete each other's files. The counter makes
        // each name unique in this process, and `create_dir` refuses one
        // that already exists.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("beacon-{tag}-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run `python3 -I <args>` from the repository root; panics, never skips,
/// when python3 cannot be run or the command fails.
fn python(args: &[&str]) -> String {
    let out = Command::new("python3")
        .arg("-I")
        .args(args)
        .current_dir(repo_root())
        .output()
        .expect("python3 must be installed to test the Docker facts script");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "python3 {args:?} failed ({}):\n{stdout}\n{stderr}",
        out.status
    );
    stdout
}

/// A host target `app01` whose exporter is `url`.
fn host(url: &str) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.id = TargetId("app01".into());
    t.name = "app01".into();
    t.address = Address::Host {
        host: beacon_core::config::parse_host("app01.internal").unwrap(),
        port: None,
    };
    t.timeout = std::time::Duration::from_secs(5);
    let mut tables = std::collections::BTreeMap::new();
    tables.insert(
        "exporter".to_string(),
        toml::from_str(&format!("url = \"{url}\"")).unwrap(),
    );
    t.settings.insert("host".into(), tables);
    t
}

/// The cause verifier's verdict on media's evidence, for an incident that
/// began at 07:13:05 and was confirmed at 07:14:00.
fn verdict(events: Vec<ChangeEvent>, facts: Vec<Fact>) -> Verdict {
    verdict_missing(events, facts, Vec::new())
}

/// As [`verdict`], with `missing` recorded as the diagnosis host records a
/// source's error: as missing evidence.
fn verdict_missing(events: Vec<ChangeEvent>, facts: Vec<Fact>, missing: Vec<String>) -> Verdict {
    let bundle = EvidenceBundle {
        incident: IncidentRef {
            key: TargetKey {
                target: TargetId("media".into()),
                plugin: "http".into(),
                metric: "availability".into(),
            },
            started_at: t("2026-11-03T07:13:05Z"),
        },
        target_name: "media".into(),
        reason: None,
        opened_from_unknown: false,
        detected_at: t("2026-11-03T07:14:00Z"),
        scope: vec!["docker:app01/media".into()],
        changes: events
            .into_iter()
            .enumerate()
            .map(|(i, event)| StoredChangeEvent {
                id: i as i64 + 1,
                event,
            })
            .collect(),
        facts,
        co_failures: Vec::new(),
        target_silences: Vec::new(),
        missing,
        verdicts: Vec::new(),
    };
    classify(&bundle, &CauseRules::default())
}

/// Replay each of `runs` (directories under contrib/docker-facts/testdata)
/// through the script in turn, keeping its state between them, and return
/// the `.prom` file the last one wrote.
fn replay(runs: &[&str]) -> String {
    let out = TempDir::new("docker-facts");
    let textfile_dir = out.0.join("textfile");
    std::fs::create_dir_all(&textfile_dir).unwrap();
    let state = out.0.join("state.json");
    for run in runs {
        python(&[
            "contrib/docker-facts/beacon-docker-facts.py",
            "--replay",
            &format!("contrib/docker-facts/testdata/{run}"),
            "--textfile-dir",
            textfile_dir.to_str().unwrap(),
            "--state",
            state.to_str().unwrap(),
            "--container",
            "media",
            // 2026-11-03 07:13:10 UTC.
            "--now",
            "1793689990",
        ]);
    }
    let written = textfile_dir.join("beacon_docker_facts.prom");
    std::fs::read_to_string(&written)
        .unwrap_or_else(|e| panic!("the script wrote no {}: {e}", written.display()))
}

/// What `HostEvidence` reads about media from an exporter serving `body`:
/// its facts and its change events, each as the source returns it.
async fn read(
    body: String,
) -> (
    Result<Vec<Fact>, SourceError>,
    Result<Vec<ChangeEvent>, SourceError>,
) {
    let server = TestServer::start(move |_| prom(&body)).await;
    let target = host(server.url("/metrics").as_str());
    let ctx = SourceContext {
        exporter: Some(&target),
        now: Utc::now(),
    };
    let media = ScopeItem::Container {
        exporter: TargetId("app01".into()),
        name: "media".into(),
    };
    let evidence = HostEvidence::new(Arc::new(Scraper::new()));
    let facts = evidence.facts(&media, &ctx).await;
    let events = evidence
        .change_events(&media, &ctx, t("2026-11-03T07:00:00Z"))
        .await;
    (facts, events)
}

/// What `HostEvidence` reads about media from an exporter serving `body`,
/// which must be read without error.
async fn read_back(body: String) -> (Vec<Fact>, Vec<ChangeEvent>) {
    let (facts, events) = read(body).await;
    (
        facts.expect("the script's facts are read"),
        events.expect("the script's stop requests are read"),
    )
}

#[tokio::test]
async fn a_compose_down_replayed_reads_as_a_clean_stop() {
    // `docker compose down` stops media (kill, stop, die) and removes it
    // (destroy), so the second run's `docker inspect` finds nothing. The
    // script reports its last run from what it kept, and the cause
    // verifier calls it a clean stop (spec, Docker classification).
    let (facts, events) = read_back(replay(&["compose-down/1-up", "compose-down/2-down"])).await;
    assert_eq!(
        facts,
        vec![Fact::Container {
            scope: "docker:app01/media".into(),
            running: false,
            started_at: Some(t("2026-11-03T06:00:00Z")),
            finished_at: Some(t("2026-11-03T07:12:51Z")),
            exit_code: Some(0),
            oom_killed: false,
            written_at: t("2026-11-03T07:13:10Z"),
        }]
    );
    let actions: Vec<ChangeAction> = events.iter().map(|e| e.action.clone()).collect();
    // The stop is written at the time of the kill that began it.
    assert_eq!(
        actions,
        vec![
            ChangeAction::Stop,
            ChangeAction::Kill {
                signal: "15".into()
            }
        ]
    );
    assert!(events.iter().all(|e| e.at == t("2026-11-03T07:12:50Z")));
    let verdict = verdict(events, facts);
    assert_eq!(
        verdict.cause,
        Cause::CleanStop,
        "docker compose down is a clean stop: {:?}",
        verdict.evidence
    );
}

#[tokio::test]
async fn a_docker_stop_after_a_missed_start_replayed_reads_as_a_clean_stop() {
    // The first run sees media start at 06:00 and crash at 06:30 (exit
    // 1). It is started again at 06:56:40, but that start is not in the
    // events the second run reads (dockerd's history wrapped), and then
    // `docker stop`ped in Docker 29's order. The kill is still the
    // request: without it BEACON would call a clean stop a crash whose
    // exit it saw.
    let (facts, events) = read_back(replay(&["missed-start/1-crash", "missed-start/2-stop"])).await;
    assert_eq!(
        facts,
        vec![Fact::Container {
            scope: "docker:app01/media".into(),
            running: false,
            started_at: Some(t("2026-11-03T06:56:40Z")),
            finished_at: Some(t("2026-11-03T07:12:50Z")),
            exit_code: Some(143),
            oom_killed: false,
            written_at: t("2026-11-03T07:13:10Z"),
        }]
    );
    let actions: Vec<ChangeAction> = events.iter().map(|e| e.action.clone()).collect();
    assert_eq!(
        actions,
        vec![
            ChangeAction::Stop,
            ChangeAction::Kill {
                signal: "15".into()
            }
        ]
    );
    let verdict = verdict(events, facts);
    assert_eq!(
        verdict.cause,
        Cause::CleanStop,
        "a docker stop after a missed start is a clean stop: {:?}",
        verdict.evidence
    );
}

/// Replay `runs` and assert the cause verifier calls the outage unknown,
/// with both of the script's answers recorded as missing evidence.
async fn assert_unknown(runs: &[&str]) {
    let (facts, events) = read(replay(runs)).await;
    // As the diagnosis host records them: a source's error is missing
    // evidence, its answer is evidence.
    let errors = [
        ("facts", facts.as_ref().err().map(ToString::to_string)),
        (
            "change events",
            events.as_ref().err().map(ToString::to_string),
        ),
    ];
    let missing: Vec<String> = errors.iter().filter_map(|(_, e)| e.clone()).collect();
    let verdict = verdict_missing(
        events.unwrap_or_default(),
        facts.unwrap_or_default(),
        missing,
    );
    assert_eq!(
        verdict.cause,
        Cause::Unknown,
        "{runs:?}: a stop whose request was lost is unknown: {:?}",
        verdict.evidence
    );
    for (what, err) in errors {
        let err = err.unwrap_or_else(|| panic!("{runs:?}: {what}: expected missing evidence"));
        assert!(
            err.contains("saw no exit of container media"),
            "{runs:?}: {what}: {err}"
        );
    }
}

#[tokio::test]
async fn a_docker_stop_whose_kill_was_lost_replayed_is_unknown() {
    // The first run sees media start. Before the second run, dockerd's
    // 256-event history drops the kill that began a `docker stop` but
    // keeps the stop and the die, in Docker 29's order (stop, die) and in
    // older Docker's (die, stop). The stop, logged after the exit, is no
    // request, and the kill is gone: BEACON cannot tell whether a stop
    // was requested, so the cause is unknown, never a crash.
    for second in ["lost-kill/2-docker29", "lost-kill/2-older"] {
        assert_unknown(&["lost-kill/1-up", second]).await;
    }
}

#[tokio::test]
async fn a_docker_stop_lost_after_a_hup_or_from_a_full_history_replayed_is_unknown() {
    // The first run sees media start and a HUP sent to reload its config.
    // The stop's own kill (15) is lost: the HUP is no stop's kill, so the
    // request is not known.
    assert_unknown(&["lost-kill/1-hup", "lost-kill/2-docker29"]).await;
    // The second run reads a full history (255 health-check events of
    // another container, then media's die): Docker 29 logs kill, stop,
    // die, and the kill and the stop were lost with the events before.
    assert_unknown(&["lost-kill/1-up", "lost-kill/2-full-history"]).await;
}

#[tokio::test]
async fn a_docker_stop_with_its_own_stop_signal_replayed_reads_as_a_clean_stop() {
    // An httpd container (STOPSIGNAL SIGWINCH) is `docker stop`ped in
    // Docker 29's order: kill 28, stop, die, exit 0. The cause verifier does
    // not count signal 28 as stopping anything, and the stop is logged after
    // the exit. The script writes the stop at the time of the kill that
    // began it, so the cause verifier calls it a clean stop, never a crash.
    let (facts, events) = read_back(replay(&["stop-signal"])).await;
    assert_eq!(
        facts,
        vec![Fact::Container {
            scope: "docker:app01/media".into(),
            running: false,
            started_at: Some(t("2026-11-03T06:00:00Z")),
            finished_at: Some(t("2026-11-03T07:12:50Z")),
            exit_code: Some(0),
            oom_killed: false,
            written_at: t("2026-11-03T07:13:10Z"),
        }]
    );
    let actions: Vec<ChangeAction> = events.iter().map(|e| e.action.clone()).collect();
    assert_eq!(
        actions,
        vec![
            ChangeAction::Stop,
            ChangeAction::Kill {
                signal: "28".into()
            }
        ]
    );
    let verdict = verdict(events, facts);
    assert_eq!(
        verdict.cause,
        Cause::CleanStop,
        "a docker stop with STOPSIGNAL SIGWINCH is a clean stop: {:?}",
        verdict.evidence
    );
}

#[tokio::test]
async fn the_scripts_output_is_read_by_host_evidence() {
    let (facts, events) = read_back(replay(&["docker-stop"])).await;
    assert_eq!(
        facts,
        vec![Fact::Container {
            scope: "docker:app01/media".into(),
            running: false,
            started_at: Some(t("2026-11-03T06:00:00Z")),
            finished_at: Some(t("2026-11-03T07:12:50Z")),
            exit_code: Some(143),
            oom_killed: false,
            written_at: t("2026-11-03T07:13:10Z"),
        }]
    );
    // The stop event, logged after the exit, is written at the time of the
    // kill that began it.
    assert_eq!(
        events,
        vec![
            ChangeEvent {
                at: t("2026-11-03T07:12:50Z"),
                source: "docker".into(),
                action: ChangeAction::Stop,
                actor: None,
                summary: "docker stop requested for media".into(),
                link: "docker:app01/media@1793689970:".into(),
                scope: "docker:app01/media".into(),
            },
            ChangeEvent {
                at: t("2026-11-03T07:12:50Z"),
                source: "docker".into(),
                action: ChangeAction::Kill {
                    signal: "15".into()
                },
                actor: None,
                summary: "docker kill (signal 15) requested for media".into(),
                link: "docker:app01/media@1793689970:15".into(),
                scope: "docker:app01/media".into(),
            }
        ]
    );

    // The cause verifier calls it what it was: a clean stop, explained by
    // the latest request (the two share a time, so the later one listed).
    let verdict = verdict(events, facts);
    assert_eq!(
        verdict.cause,
        Cause::CleanStop,
        "a docker stop is a clean stop: {:?}",
        verdict.evidence
    );
    assert_eq!(verdict.explained_by, Some(2));

    // The script's own unittest file passes too.
    python(&[
        "-m",
        "unittest",
        "discover",
        "-s",
        "contrib/docker-facts",
        "-p",
        "test_*.py",
    ]);
}
