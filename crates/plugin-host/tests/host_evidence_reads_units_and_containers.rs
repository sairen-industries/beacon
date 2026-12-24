#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `HostEvidence` reads a host target's units and containers from the
//! exporter BEACON already scrapes for it.
//!
//! Rationale: the cause verifier trusts a unit's raw systemd state and a
//! container's last run, as the Docker facts script wrote them, to say how
//! a thing ended, and a Docker stop request to say someone asked. A unit
//! that is `inactive` must come through as `inactive`, never `failed`,
//! since only `failed` is crash evidence. A host with no exporter, a failed
//! scrape, or a series that is not there must come back as an error naming
//! which, so the diagnosis records missing evidence and says `unknown`.
//! And reading evidence must reuse the host target's own scrape, so a
//! diagnosis never asks the exporter a second time in a tick.
//!
//! Every test runs against the crate's loopback `TestServer`, serving
//! node_exporter text with the script's textfile metrics appended.

use std::collections::BTreeMap;
use std::time::Duration;

use beacon_core::diagnosis::{ChangeAction, ChangeEvent, Fact, GuestKind, ScopeItem};
use beacon_core::domain::{Address, Target, TargetId};
use beacon_core::evidence::{ChangeSource, FactSource, SourceContext};
use beacon_core::plugin::Plugin;
use beacon_plugin_host::evidence::{HostEvidence, SOURCE_ID};
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, status, TestServer};
use beacon_plugin_host::HostPlugin;
use chrono::{DateTime, Utc};
use std::sync::Arc;

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn epoch(s: &str) -> i64 {
    t(s).timestamp()
}

/// A host target `db` whose exporter is `url`, or with no exporter at all.
fn host(url: Option<&str>) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.id = TargetId("db".into());
    t.name = "db".into();
    t.address = Address::Host {
        host: beacon_core::config::parse_host("db.internal").unwrap(),
        port: None,
    };
    t.timeout = Duration::from_secs(5);
    if let Some(url) = url {
        let mut tables = BTreeMap::new();
        tables.insert(
            "exporter".to_string(),
            toml::from_str(&format!("url = \"{url}\"")).unwrap(),
        );
        t.settings.insert("host".into(), tables);
    }
    t
}

fn unit(name: &str) -> ScopeItem {
    ScopeItem::Unit {
        exporter: TargetId("db".into()),
        name: name.into(),
    }
}

fn container(name: &str) -> ScopeItem {
    ScopeItem::Container {
        exporter: TargetId("db".into()),
        name: name.into(),
    }
}

fn ctx(target: Option<&Target>) -> SourceContext<'_> {
    SourceContext {
        exporter: target,
        now: Utc::now(),
    }
}

/// A systemd unit's five state series, with `current` at 1.
fn unit_series(name: &str, current: &str) -> String {
    ["activating", "active", "deactivating", "failed", "inactive"]
        .iter()
        .map(|s| {
            let v = u8::from(*s == current);
            format!(
                "node_systemd_unit_state{{name=\"{name}\",state=\"{s}\",type=\"simple\"}} {v}\n"
            )
        })
        .collect()
}

const WRITTEN: &str = "2026-11-03T07:13:10Z";
const STARTED: &str = "2026-11-03T06:00:00Z";
const REQUESTED: &str = "2026-11-03T07:12:50Z";
const FINISHED: &str = "2026-11-03T07:12:51Z";

/// What the Docker facts script writes for `media` (exited 143 after a
/// SIGTERM kill request) and `app02` (running, with a plain stop request).
fn docker_text() -> String {
    format!(
        "# HELP beacon_docker_facts_written_seconds When beacon-docker-facts last wrote this file.\n\
         # TYPE beacon_docker_facts_written_seconds gauge\n\
         beacon_docker_facts_written_seconds {written}\n\
         beacon_docker_container_running{{name=\"media\"}} 0\n\
         beacon_docker_container_running{{name=\"app02\"}} 1\n\
         beacon_docker_container_started_seconds{{name=\"media\"}} {started}\n\
         beacon_docker_container_started_seconds{{name=\"app02\"}} {started}\n\
         beacon_docker_container_finished_seconds{{name=\"media\"}} {finished}\n\
         beacon_docker_container_exit_code{{name=\"media\"}} 143\n\
         beacon_docker_container_exit_code{{name=\"app02\"}} 0\n\
         beacon_docker_container_oom_killed{{name=\"media\"}} 0\n\
         beacon_docker_container_oom_killed{{name=\"app02\"}} 0\n\
         beacon_docker_container_exit_seen{{name=\"media\"}} 1\n\
         beacon_docker_container_exit_seen{{name=\"app02\"}} 0\n\
         beacon_docker_stop_requested_seconds{{name=\"media\",signal=\"15\"}} {requested}\n\
         beacon_docker_stop_requested_seconds{{name=\"app02\",signal=\"\"}} {requested}\n",
        written = epoch(WRITTEN),
        started = epoch(STARTED),
        finished = epoch(FINISHED),
        requested = epoch(REQUESTED),
    )
}

/// A server serving node_exporter's systemd fixture, plus `extra`.
async fn serving(extra: &str) -> TestServer {
    let body = format!("{}{extra}", fixture("node_linux_systemd.prom"));
    TestServer::start(move |_| prom(&body)).await
}

fn evidence() -> HostEvidence {
    HostEvidence::new(Arc::new(Scraper::new()))
}

#[tokio::test]
async fn a_failed_unit_is_reported_with_its_raw_state() {
    let server = serving("").await;
    let target = host(Some(server.url("/metrics").as_str()));
    let source = evidence();

    assert_eq!(FactSource::id(&source), SOURCE_ID);
    assert!(FactSource::covers(&source, &unit("postgresql")));
    assert!(FactSource::covers(&source, &container("media")));
    let guest = ScopeItem::Guest {
        node: "pve".into(),
        kind: GuestKind::Ct,
        vmid: 105,
    };
    assert!(!FactSource::covers(&source, &guest), "guests are Proxmox's");

    let facts = source
        .facts(&unit("postgresql"), &ctx(Some(&target)))
        .await
        .expect("a listed unit is read");
    assert_eq!(
        facts,
        vec![Fact::Unit {
            scope: "systemd:db/postgresql".into(),
            state: "failed".into(),
        }]
    );

    // A full unit name is read as given.
    let facts = source
        .facts(&unit("ssh.service"), &ctx(Some(&target)))
        .await
        .expect("a listed unit is read");
    assert_eq!(
        facts,
        vec![Fact::Unit {
            scope: "systemd:db/ssh.service".into(),
            state: "active".into(),
        }]
    );
}

#[tokio::test]
async fn an_inactive_unit_is_reported_as_inactive_not_failed() {
    let server = serving(&unit_series("redis.service", "inactive")).await;
    let target = host(Some(server.url("/metrics").as_str()));
    let facts = evidence()
        .facts(&unit("redis"), &ctx(Some(&target)))
        .await
        .expect("a listed unit is read");
    assert_eq!(
        facts,
        vec![Fact::Unit {
            scope: "systemd:db/redis".into(),
            state: "inactive".into(),
        }]
    );
}

#[tokio::test]
async fn container_facts_and_a_stop_request_are_read() {
    let server = serving(&docker_text()).await;
    let target = host(Some(server.url("/metrics").as_str()));
    let source = evidence();

    assert_eq!(ChangeSource::id(&source), SOURCE_ID);
    assert!(ChangeSource::covers(&source, &container("media")));
    assert!(
        !ChangeSource::covers(&source, &unit("postgresql")),
        "a unit has no change events: node_exporter says its state, not who asked"
    );

    let facts = source
        .facts(&container("media"), &ctx(Some(&target)))
        .await
        .expect("media's facts are read");
    assert_eq!(
        facts,
        vec![Fact::Container {
            scope: "docker:db/media".into(),
            running: false,
            started_at: Some(t(STARTED)),
            finished_at: Some(t(FINISHED)),
            exit_code: Some(143),
            oom_killed: false,
            written_at: t(WRITTEN),
        }]
    );
    let facts = source
        .facts(&container("app02"), &ctx(Some(&target)))
        .await
        .expect("app02's facts are read");
    assert_eq!(
        facts,
        vec![Fact::Container {
            scope: "docker:db/app02".into(),
            running: true,
            started_at: Some(t(STARTED)),
            finished_at: None,
            exit_code: Some(0),
            oom_killed: false,
            written_at: t(WRITTEN),
        }]
    );

    let since = t("2026-11-03T07:00:00Z");
    let events = source
        .change_events(&container("media"), &ctx(Some(&target)), since)
        .await
        .expect("media's request is read");
    assert_eq!(
        events,
        vec![ChangeEvent {
            at: t(REQUESTED),
            source: "docker".into(),
            action: ChangeAction::Kill {
                signal: "15".into()
            },
            actor: None,
            summary: "docker kill (signal 15) requested for media".into(),
            link: format!("docker:db/media@{}:15", epoch(REQUESTED)),
            scope: "docker:db/media".into(),
        }]
    );
    let events = source
        .change_events(&container("app02"), &ctx(Some(&target)), since)
        .await
        .expect("app02's request is read");
    assert_eq!(
        events,
        vec![ChangeEvent {
            at: t(REQUESTED),
            source: "docker".into(),
            action: ChangeAction::Stop,
            actor: None,
            summary: "docker stop requested for app02".into(),
            link: format!("docker:db/app02@{}:", epoch(REQUESTED)),
            scope: "docker:db/app02".into(),
        }]
    );

    // A container the script reports with no request since its last start
    // has no change events, and that is an answer, not missing evidence.
    let quiet = docker_text()
        .lines()
        .filter(|l| !l.starts_with("beacon_docker_stop_requested_seconds"))
        .map(|l| format!("{l}\n"))
        .collect::<String>();
    let server = serving(&quiet).await;
    let target = host(Some(server.url("/metrics").as_str()));
    let events = evidence()
        .change_events(&container("media"), &ctx(Some(&target)), since)
        .await
        .expect("no request is an answer");
    assert_eq!(events, Vec::new());
}

/// `result`'s error text, which must contain every one of `needles`.
fn assert_err<T: std::fmt::Debug>(
    case: &str,
    result: Result<T, impl std::fmt::Display>,
    needles: &[&str],
) {
    let text = match result {
        Ok(v) => panic!("{case}: expected missing evidence, got Ok({v:?})"),
        Err(e) => e.to_string(),
    };
    for needle in needles {
        assert!(
            text.contains(needle),
            "{case}: the error names {needle:?}: {text}"
        );
    }
}

#[tokio::test]
async fn no_exporter_or_a_failed_scrape_is_missing_evidence() {
    let source = evidence();
    let since = t("2026-11-03T07:00:00Z");

    // The scope's exporter names no target.
    assert_err(
        "no host target, facts",
        source.facts(&unit("postgresql"), &ctx(None)).await,
        &["db", "no host target"],
    );
    assert_err(
        "no host target, change events",
        source
            .change_events(&container("media"), &ctx(None), since)
            .await,
        &["db", "no host target"],
    );

    // The host target has no exporter url.
    let bare = host(None);
    assert_err(
        "no exporter url",
        source.facts(&container("media"), &ctx(Some(&bare))).await,
        &["db", "exporter url"],
    );

    // The scrape fails.
    let broken = TestServer::start(|_| status(500)).await;
    let target = host(Some(broken.url("/metrics").as_str()));
    assert_err(
        "a failed scrape, facts",
        source.facts(&unit("postgresql"), &ctx(Some(&target))).await,
        &["could not scrape", "db", "500"],
    );
    assert_err(
        "a failed scrape, change events",
        source
            .change_events(&container("media"), &ctx(Some(&target)), since)
            .await,
        &["could not scrape", "db", "500"],
    );

    // The exporter answers, but without the series asked for.
    let plain = serving("").await;
    let target = host(Some(plain.url("/metrics").as_str()));
    let source = evidence();
    assert_err(
        "an unlisted unit",
        source.facts(&unit("media"), &ctx(Some(&target))).await,
        &["unit media", "db"],
    );
    assert_err(
        "no docker series, facts",
        source.facts(&container("media"), &ctx(Some(&target))).await,
        &["beacon_docker_container_running", "media", "db"],
    );
    assert_err(
        "no docker series, change events",
        source
            .change_events(&container("media"), &ctx(Some(&target)), since)
            .await,
        &["beacon_docker_container_running", "media", "db"],
    );

    // The script's series are there for another container only.
    let docker = serving(&docker_text()).await;
    let target = host(Some(docker.url("/metrics").as_str()));
    let source = evidence();
    assert_err(
        "an unreported container",
        source.facts(&container("plex"), &ctx(Some(&target))).await,
        &["beacon_docker_container_running", "plex"],
    );

    // A container's series without the time the script wrote them: their
    // age cannot be judged, so they are not evidence.
    let unstamped = docker_text()
        .lines()
        .filter(|l| !l.contains("beacon_docker_facts_written_seconds"))
        .map(|l| format!("{l}\n"))
        .collect::<String>();
    let server = serving(&unstamped).await;
    let target = host(Some(server.url("/metrics").as_str()));
    assert_err(
        "no written time",
        evidence()
            .facts(&container("media"), &ctx(Some(&target)))
            .await,
        &["beacon_docker_facts_written_seconds", "db"],
    );

    // A missing OOM flag must not read as "not OOM-killed".
    let no_oom = docker_text()
        .lines()
        .filter(|l| !l.contains("oom_killed{name=\"media\"}"))
        .map(|l| format!("{l}\n"))
        .collect::<String>();
    let server = serving(&no_oom).await;
    let target = host(Some(server.url("/metrics").as_str()));
    assert_err(
        "no OOM flag",
        evidence()
            .facts(&container("media"), &ctx(Some(&target)))
            .await,
        &["beacon_docker_container_oom_killed", "media"],
    );
}

#[tokio::test]
async fn a_stopped_container_whose_exit_the_script_did_not_see_is_missing_evidence() {
    // dockerd restarted and lost its event history, the history wrapped
    // between the script's runs, or the script's state was lost: the script
    // read no die for media since its last start. Its having no request
    // would then say nothing, and reading it as "no stop requested" would
    // report BEACON's own blind spot as the customer's crash.
    let since = t("2026-11-03T07:00:00Z");
    let unseen =
        docker_text().replace("exit_seen{name=\"media\"} 1", "exit_seen{name=\"media\"} 0");
    let server = serving(&unseen).await;
    let target = host(Some(server.url("/metrics").as_str()));
    let source = evidence();
    assert_err(
        "exit not seen, facts",
        source.facts(&container("media"), &ctx(Some(&target))).await,
        &["db", "media", "saw no exit"],
    );
    assert_err(
        "exit not seen, change events",
        source
            .change_events(&container("media"), &ctx(Some(&target)), since)
            .await,
        &["db", "media", "saw no exit"],
    );

    // A script that does not say is no better.
    let unsaid = docker_text()
        .lines()
        .filter(|l| !l.contains("exit_seen{name=\"media\"}"))
        .map(|l| format!("{l}\n"))
        .collect::<String>();
    let server = serving(&unsaid).await;
    let target = host(Some(server.url("/metrics").as_str()));
    let source = evidence();
    assert_err(
        "no exit-seen flag, facts",
        source.facts(&container("media"), &ctx(Some(&target))).await,
        &["beacon_docker_container_exit_seen", "media"],
    );
    assert_err(
        "no exit-seen flag, change events",
        source
            .change_events(&container("media"), &ctx(Some(&target)), since)
            .await,
        &["beacon_docker_container_exit_seen", "media"],
    );

    // A running container has no exit to see: app02 is read either way.
    let app02_unsaid = docker_text()
        .lines()
        .filter(|l| !l.contains("exit_seen{name=\"app02\"}"))
        .map(|l| format!("{l}\n"))
        .collect::<String>();
    for body in [docker_text(), app02_unsaid] {
        let server = serving(&body).await;
        let target = host(Some(server.url("/metrics").as_str()));
        let source = evidence();
        source
            .facts(&container("app02"), &ctx(Some(&target)))
            .await
            .expect("a running container's facts are read");
        source
            .change_events(&container("app02"), &ctx(Some(&target)), since)
            .await
            .expect("a running container's request is read");
    }
}

#[tokio::test]
async fn reading_evidence_reuses_the_host_targets_scrape() {
    let server = serving(&docker_text()).await;
    let target = host(Some(server.url("/metrics").as_str()));
    let plugin = HostPlugin::new();
    let exporter = plugin
        .metrics()
        .into_iter()
        .find(|m| m.id() == "exporter")
        .expect("the host plugin has an exporter metric");

    // The host target's own check scrapes, as it does every tick.
    exporter.probe(&target).await;
    assert_eq!(server.requests(), 1);

    // A diagnosis within 60 s reads that scrape, not a new one.
    let evidence = plugin.evidence();
    let facts = evidence
        .facts(&unit("postgresql"), &ctx(Some(&target)))
        .await
        .expect("the unit is read from the shared scrape");
    assert_eq!(facts.len(), 1);
    evidence
        .facts(&container("media"), &ctx(Some(&target)))
        .await
        .expect("the container is read from the shared scrape");
    evidence
        .change_events(&container("media"), &ctx(Some(&target)), t(STARTED))
        .await
        .expect("the request is read from the shared scrape");
    assert_eq!(
        server.requests(),
        1,
        "evidence reuses the host target's scrape"
    );
}
