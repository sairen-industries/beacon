//! The daemon's wiring registers the evidence sources the configuration
//! asks for, warns about the ones it cannot build, and runs the diagnosis
//! host over them.
//!
//! Rationale (cause verifier, plan Task 14): every source and the host are
//! tested on their own; these prove the wiring meets them. A Proxmox
//! section with its token registers the Proxmox source, and either one
//! alone warns and registers nothing (never a source with no credential,
//! and never the secret in a warning). The host plugin the supervisor runs
//! is the one whose evidence is registered, so a diagnosis reads the host
//! target's own scrape. A scope whose exporter names no host target is
//! warned about at startup, naming the target, and its incidents come out
//! `unknown` with a line saying what was missing, never a crash. Which
//! metrics are availability checks comes from the loaded plugins, so
//! another target's Down on one is seen as a co-failure and one on any
//! other metric is not.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use beacon_core::cause::CAUSE_VERIFIER_ID;
use beacon_core::config::Config;
use beacon_core::diagnosis::{Cause, IncidentRef, ScopeItem};
use beacon_core::diagnosis_host::DiagnosisEvent;
use beacon_core::domain::{DownReason, HealthState, RecordedChange, Target, TargetId, TargetKey};
use beacon_core::notify::NotifierSet;
use beacon_core::store::Store;
use beacon_core::testing::FakeStore;
use beacon_daemon::wiring::{
    build_diagnosis, evidence_sources, load_plugins_with_host, scope_warnings, PluginDeps,
    CONFIGURED_PLUGIN_IDS,
};
use beacon_plugin_host::HostPlugin;
use tokio_util::sync::CancellationToken;

/// A token of the right shape. Its secret must never reach a warning.
const TOKEN: &str = "beacon@pve!audit=4f0c2a9e-secret";
const SECRET: &str = "4f0c2a9e-secret";

fn config(toml: &str) -> Config {
    toml::from_str(toml).unwrap()
}

fn guest() -> ScopeItem {
    ScopeItem::parse_guest("pve1/ct/101").unwrap()
}

fn container(exporter: &str) -> ScopeItem {
    ScopeItem::Container {
        exporter: TargetId(exporter.into()),
        name: "media".into(),
    }
}

fn unit(exporter: &str) -> ScopeItem {
    ScopeItem::Unit {
        exporter: TargetId(exporter.into()),
        name: "media.service".into(),
    }
}

fn assert_no_secret(warnings: &[String]) {
    for w in warnings {
        assert!(!w.contains(SECRET), "a warning carries the token: {w}");
    }
}

#[test]
fn a_configured_proxmox_section_and_token_register_the_source() {
    let config = config(
        r#"
[[target]]
name = "app02"
url = "https://app02.example.com/"

[evidence.proxmox]
url = "https://pve1.example.com:8006"
timeout = "3s"
"#,
    );
    let (sources, warnings) = evidence_sources(&config.evidence, Some(TOKEN), &[], None);

    assert!(warnings.is_empty(), "{warnings:?}");
    let changes: Vec<&str> = sources.changes.iter().map(|s| s.id()).collect();
    let facts: Vec<&str> = sources.facts.iter().map(|s| s.id()).collect();
    assert_eq!(changes, vec!["proxmox"], "Proxmox tasks are change events");
    assert_eq!(facts, vec!["proxmox"], "a guest's status is a fact");
    assert!(sources.changes[0].covers(&guest()));
    assert!(sources.facts[0].covers(&guest()));
    assert!(
        !sources.facts[0].covers(&container("app01")),
        "Proxmox knows nothing inside a guest"
    );
}

#[test]
fn empty_proxmox_token_with_no_section_warns_nothing() {
    let (sources, warnings) = evidence_sources(&BTreeMap::new(), Some(""), &[], None);
    assert!(sources.changes.is_empty() && sources.facts.is_empty());
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn proxmox_without_a_token_warns_and_registers_nothing() {
    let section = config(
        r#"
[evidence.proxmox]
url = "https://pve1.example.com:8006"
"#,
    );

    // The section, with no token (or an empty one): off, and said why.
    for token in [None, Some(""), Some("  ")] {
        let (sources, warnings) = evidence_sources(&section.evidence, token, &[], None);
        assert!(
            sources.changes.is_empty() && sources.facts.is_empty(),
            "{token:?}: a Proxmox source with no token was registered"
        );
        assert_eq!(warnings.len(), 1, "{token:?}: {warnings:?}");
        assert!(
            warnings[0].contains("BEACON_PROXMOX_TOKEN"),
            "{token:?}: the warning names the missing token: {}",
            warnings[0]
        );
    }

    // A token, with no section to say where Proxmox is: off, and said why.
    let (sources, warnings) = evidence_sources(&BTreeMap::new(), Some(TOKEN), &[], None);
    assert!(sources.changes.is_empty() && sources.facts.is_empty());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("[evidence.proxmox]"),
        "the warning names the missing section: {}",
        warnings[0]
    );
    assert_no_secret(&warnings);

    // A token that is not user@realm!tokenid=secret: off, and the warning
    // does not repeat it.
    let (sources, warnings) = evidence_sources(
        &section.evidence,
        Some("not-a-token-4f0c2a9e-secret"),
        &[],
        None,
    );
    assert!(sources.changes.is_empty() && sources.facts.is_empty());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_no_secret(&warnings);

    // A section Proxmox cannot be read from: off, and said why.
    let broken = config(
        r#"
[evidence.proxmox]
url = "https://pve1.example.com:8006"
password = "hunter2"
"#,
    );
    let (sources, warnings) = evidence_sources(&broken.evidence, Some(TOKEN), &[], None);
    assert!(sources.changes.is_empty() && sources.facts.is_empty());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("[evidence.proxmox]"),
        "{}",
        warnings[0]
    );
    assert_no_secret(&warnings);
}

#[test]
fn the_host_plugin_registers_unit_and_container_evidence() {
    let (plugins, host) =
        load_plugins_with_host(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
    let host = host.expect("the configured plugins include host, kept concrete");
    assert!(
        plugins
            .iter()
            .any(|p| std::ptr::addr_eq(Arc::as_ptr(p), Arc::as_ptr(&host))),
        "the concrete host plugin is the one the supervisor runs"
    );

    let (sources, warnings) =
        evidence_sources(&BTreeMap::new(), None, &plugins, Some(host.as_ref()));
    assert!(warnings.is_empty(), "{warnings:?}");
    let changes: Vec<&str> = sources.changes.iter().map(|s| s.id()).collect();
    let facts: Vec<&str> = sources.facts.iter().map(|s| s.id()).collect();
    assert_eq!(
        changes,
        vec!["host"],
        "Docker stop requests are change events"
    );
    assert_eq!(facts, vec!["host"], "units and containers are facts");
    assert!(sources.changes[0].covers(&container("app01")));
    assert!(sources.facts[0].covers(&container("app01")));
    assert!(sources.facts[0].covers(&unit("app01")));
    assert!(!sources.facts[0].covers(&guest()));

    // A host plugin the supervisor does not run would scrape on its own,
    // beside the host target's checks: it is refused, and said why.
    let stray = HostPlugin::new();
    let (sources, warnings) = evidence_sources(&BTreeMap::new(), None, &plugins, Some(&stray));
    assert!(sources.changes.is_empty() && sources.facts.is_empty());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

/// Poll `check` every 10 ms for up to 5 s; true once it holds.
async fn eventually<F, Fut>(mut check: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[tokio::test]
async fn a_scope_naming_no_host_target_warns_and_diagnoses_unknown() {
    let config = config(
        r#"
# Its exporter names no target at all.
[[target]]
name = "media"
url = "https://media.example.com/"

[target.scope]
exporter = "app01"
containers = ["media"]

# Its exporter names a host target with no exporter url.
[[target]]
name = "nas"
url = "https://nas.home/"

[target.scope]
exporter = "plain"
units = ["smbd.service"]

[[target]]
name = "plain"
host = "plain.home"

# Its exporter names a host target that has one: no warning.
[[target]]
name = "shop"
url = "https://shop.home/"

[target.scope]
exporter = "db"
units = ["postgresql.service"]

[[target]]
name = "db"
host = "db.home"

[target.settings.host.exporter]
url = "http://db.home:9100/metrics"
"#,
    );
    let (targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "{errors:?}");

    let warnings = scope_warnings(&targets);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    let media = warnings
        .iter()
        .find(|w| w.contains("media"))
        .unwrap_or_else(|| panic!("no warning names media: {warnings:?}"));
    assert!(media.contains("app01"), "{media}");
    let nas = warnings
        .iter()
        .find(|w| w.contains("nas"))
        .unwrap_or_else(|| panic!("no warning names nas: {warnings:?}"));
    assert!(nas.contains("plain"), "{nas}");

    // The target is still monitored and diagnosed: unknown, saying what
    // was missing.
    let (plugins, host) =
        load_plugins_with_host(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
    let (sources, warnings) = evidence_sources(&BTreeMap::new(), None, &plugins, host.as_deref());
    assert!(warnings.is_empty(), "{warnings:?}");

    let media: Target = targets.iter().find(|t| t.name == "media").cloned().unwrap();
    let store = Arc::new(FakeStore::new());
    let cancel = CancellationToken::new();
    let (diagnosis, feed) = build_diagnosis(
        store.clone() as Arc<dyn Store>,
        NotifierSet::new(Vec::new()),
        sources,
        Arc::new(tokio::sync::RwLock::new(targets.clone())),
        &plugins,
        &cancel,
    );

    let started: chrono::DateTime<chrono::Utc> = "2026-11-03T09:00:00Z".parse().unwrap();
    let incident = IncidentRef {
        key: TargetKey::new(media.id.clone(), "web-vitals", "uptime"),
        started_at: started,
    };
    feed.offer(DiagnosisEvent::Opened {
        incident: incident.clone(),
        target: media.clone(),
        reason: Some("connection refused".into()),
        opened_from_unknown: false,
        detected_at: started + chrono::TimeDelta::seconds(90),
    });

    assert!(
        eventually(|| async {
            store
                .diagnosis(&incident, CAUSE_VERIFIER_ID)
                .await
                .unwrap()
                .is_some_and(|row| !row.pending)
        })
        .await,
        "the diagnosis never finished"
    );
    let verdict = store
        .diagnosis(&incident, CAUSE_VERIFIER_ID)
        .await
        .unwrap()
        .unwrap()
        .verdict
        .unwrap();
    assert_eq!(verdict.cause, Cause::Unknown, "{verdict:?}");
    // The line is the host source's own, so the wiring handed the host
    // plugin's evidence to the diagnosis host: with no source wired, the
    // host would instead say that nothing covers the container.
    assert!(
        verdict.evidence.iter().any(|line| line.starts_with("host:")
            && line.contains("docker:app01/media")
            && line.contains("no host target app01")),
        "no host line says the container's exporter names no target: {:?}",
        verdict.evidence
    );
    assert!(
        !verdict
            .evidence
            .iter()
            .any(|line| line.contains("no evidence source covers it")),
        "the host source was not wired to the diagnosis: {:?}",
        verdict.evidence
    );

    diagnosis.stop().await;
}

/// Record a change of `key` from Up to Down at `at`.
async fn record_down(store: &FakeStore, key: &TargetKey, at: chrono::DateTime<chrono::Utc>) {
    store
        .record_change(
            key,
            &RecordedChange::State {
                from: HealthState::Up,
                to: HealthState::Down,
                reason: Some(DownReason::ConnectRefused),
                at,
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn other_targets_down_on_availability_checks_are_co_failures() {
    // build_diagnosis decides which (plugin, metric) pairs are availability
    // checks from the loaded plugins. web-vitals/uptime and network/ping
    // are; web-vitals/perf is not.
    let config = config(
        r#"
[[target]]
name = "app02"
url = "https://app02.example.com/"

[[target]]
name = "shop"
url = "https://shop.home/"

[[target]]
name = "nas"
url = "https://nas.home/"

[[target]]
name = "blog"
url = "https://blog.home/"
"#,
    );
    let (targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    let id = |name: &str| targets.iter().find(|t| t.name == name).unwrap().id.clone();
    let app02: Target = targets.iter().find(|t| t.name == "app02").cloned().unwrap();

    let (plugins, host) =
        load_plugins_with_host(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
    let (sources, _) = evidence_sources(&BTreeMap::new(), None, &plugins, host.as_deref());
    let store = Arc::new(FakeStore::new());
    let started: chrono::DateTime<chrono::Utc> = "2026-11-03T09:00:00Z".parse().unwrap();
    let incident = IncidentRef {
        key: TargetKey::new(app02.id.clone(), "web-vitals", "uptime"),
        started_at: started,
    };
    record_down(&store, &incident.key, started).await;
    // All inside the co-failure window around 09:00:00.
    let secs = chrono::TimeDelta::seconds;
    record_down(
        &store,
        &TargetKey::new(id("shop"), "web-vitals", "uptime"),
        started + secs(30),
    )
    .await;
    record_down(
        &store,
        &TargetKey::new(id("nas"), "network", "ping"),
        started + secs(20),
    )
    .await;
    // Not an availability check: a slow page is not a co-failure.
    record_down(
        &store,
        &TargetKey::new(id("blog"), "web-vitals", "perf"),
        started + secs(10),
    )
    .await;

    let cancel = CancellationToken::new();
    let (diagnosis, feed) = build_diagnosis(
        store.clone() as Arc<dyn Store>,
        NotifierSet::new(Vec::new()),
        sources,
        Arc::new(tokio::sync::RwLock::new(targets.clone())),
        &plugins,
        &cancel,
    );
    feed.offer(DiagnosisEvent::Opened {
        incident: incident.clone(),
        target: app02.clone(),
        reason: Some("connection refused".into()),
        opened_from_unknown: false,
        detected_at: started + secs(90),
    });

    assert!(
        eventually(|| async {
            store
                .diagnosis(&incident, CAUSE_VERIFIER_ID)
                .await
                .unwrap()
                .is_some_and(|row| !row.pending)
        })
        .await,
        "the diagnosis never finished"
    );
    let verdict = store
        .diagnosis(&incident, CAUSE_VERIFIER_ID)
        .await
        .unwrap()
        .unwrap()
        .verdict
        .unwrap();
    let shared: Vec<&str> = verdict
        .shared_with
        .iter()
        .map(|c| c.target_name.as_str())
        .collect();
    assert_eq!(
        shared,
        vec!["nas", "shop"],
        "only other targets down on availability checks, oldest first: {verdict:?}"
    );

    diagnosis.stop().await;
}
