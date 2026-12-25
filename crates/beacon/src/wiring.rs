//! Plugin registry, metric and analyst factories, and supervisor assembly:
//! everything `main.rs` does between loading config and serving.
//!
//! Rationale: `main.rs` and the end-to-end tests in `tests/` build the
//! supervisor through the same functions here, so the tests exercise the
//! production wiring rather than a copy that can drift from it.
//!
//! Plugins are built from [`PluginDeps`], what the binary may hand a plugin
//! at construction. Today that is only the check-in seam the heartbeat
//! plugin reads: the running daemon passes one over its store, and callers
//! that never probe (replay, the generated-file check) pass
//! [`PluginDeps::detached`].
//!
//! The cause verifier is wired here too: [`evidence_sources`] builds the
//! evidence sources the configuration asks for (Proxmox from
//! `[evidence.proxmox]` and `BEACON_PROXMOX_TOKEN`, units and containers
//! from the host plugin the checks run), [`scope_warnings`] names the
//! scopes whose exporter cannot be read, and [`build_diagnosis`] starts the
//! diagnosis host whose feed [`build_supervisor`]'s supervisor offers to
//! through `with_diagnosis`. Nothing here is fatal: diagnosis is advisory.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use beacon_core::analyst_host::AnalystSlot;
use beacon_core::cause::CauseVerifier;
use beacon_core::checkins::{CheckIns, DetachedCheckIns};
use beacon_core::diagnosis::ScopeItem;
use beacon_core::diagnosis_host::{DiagnosisConfig, DiagnosisDeps, DiagnosisFeed, DiagnosisHost};
use beacon_core::domain::{Target, TargetId, TargetKey};
use beacon_core::evidence::EvidenceSources;
use beacon_core::notify::NotifierSet;
use beacon_core::plugin::{
    applicable, build_registry, missing_inputs, validate_inputs, Metric, Plugin,
};
use beacon_core::proxmox_telemetry::ProxmoxTelemetry;
use beacon_core::store::Store;
use beacon_core::supervisor::{AnalystFactory, MetricFactory, Supervisor};
use beacon_plugin_heartbeat::HeartbeatPlugin;
use beacon_plugin_host::metrics::common::exporter_url;
use beacon_plugin_host::HostPlugin;
use beacon_plugin_network::NetworkPlugin;
use beacon_plugin_web_vitals::WebVitalsPlugin;
use beacon_source_proxmox::{ProxmoxConfig, ProxmoxSource, ProxmoxToken};
use tokio_util::sync::CancellationToken;

/// The configured plugin ids. Fixed today — there is no config surface yet
/// for an operator to choose a subset — but every step after
/// [`load_plugins`] already treats this as "whatever the registry resolved."
/// web-vitals' metrics apply only to URL targets, network's only to host
/// targets and heartbeat's only to heartbeat targets. host's also apply
/// only to host targets, and only once a target opts in: its resource
/// checks run when `[target.settings.host.exporter] url` names the
/// exporter (`service` also needs `[target.settings.host.service] names`),
/// and `traffic` when `[target.settings.host.traffic] url` names a metrics
/// URL. A host target with neither runs network's checks alone.
pub const CONFIGURED_PLUGIN_IDS: &[&str] = &["web-vitals", "network", "heartbeat", "host"];

/// What a plugin may be handed at construction.
#[derive(Clone)]
pub struct PluginDeps {
    pub checkins: Arc<dyn CheckIns>,
    /// Shared Proxmox telemetry for host metrics on Proxmox-scoped targets.
    pub proxmox: Option<Arc<dyn ProxmoxTelemetry>>,
}

impl PluginDeps {
    /// For callers that never probe (replay, generated files): check-in
    /// reads fail, so a heartbeat would be Unmeasured, never Down.
    pub fn detached() -> Self {
        Self {
            checkins: Arc::new(DetachedCheckIns),
            proxmox: None,
        }
    }
}

/// Construct a plugin by id. A match, not a registry framework: it is
/// compile-time checked, greppable, and one file.
pub fn plugin_for(id: &str, deps: &PluginDeps) -> Option<Arc<dyn Plugin>> {
    match id {
        "web-vitals" => Some(Arc::new(WebVitalsPlugin::new())),
        "network" => Some(Arc::new(NetworkPlugin::new())),
        "heartbeat" => Some(Arc::new(HeartbeatPlugin::new(Arc::clone(&deps.checkins)))),
        "host" => Some(Arc::new(HostPlugin::with_proxmox(deps.proxmox.clone()))),
        _ => None,
    }
}

/// Build each configured plugin, skip an unknown id with a warning (a
/// typo'd plugin id is a config problem, not grounds to abort every other
/// plugin), and validate every survivor.
///
/// Validation stays fatal, not a warning: an analyst declaring an input no
/// metric emits would otherwise sit there silently observing a channel that
/// never updates, which looks like a quiet model rather than a bug — a
/// renamed sample must be a loud startup error, and a mismatched input is a
/// build-time bug, not a runtime condition worth merely warning about.
pub fn load_plugins(ids: &[&str], deps: &PluginDeps) -> anyhow::Result<Vec<Arc<dyn Plugin>>> {
    load_plugins_with_host(ids, deps).map(|(plugins, _)| plugins)
}

/// The loaded plugins, and the host plugin among them, kept concrete.
pub type WithHost = (Vec<Arc<dyn Plugin>>, Option<Arc<HostPlugin>>);

/// [`load_plugins`], also keeping the concrete host plugin when `ids`
/// names it, so [`evidence_sources`] can register its unit and container
/// evidence. The kept plugin is the very instance in the list, so that
/// evidence reads the host target's own scrape slot rather than scraping
/// beside the host checks.
pub fn load_plugins_with_host(ids: &[&str], deps: &PluginDeps) -> anyhow::Result<WithHost> {
    let mut plugins: Vec<Arc<dyn Plugin>> = Vec::new();
    let mut host: Option<Arc<HostPlugin>> = None;
    for id in ids {
        let built = if *id == "host" {
            let concrete = Arc::new(HostPlugin::with_proxmox(deps.proxmox.clone()));
            host = Some(Arc::clone(&concrete));
            Some(concrete as Arc<dyn Plugin>)
        } else {
            plugin_for(id, deps)
        };
        match built {
            Some(plugin) => {
                if let Err(e) = validate_inputs(plugin.as_ref()) {
                    anyhow::bail!("plugin validation failed: {e}");
                }
                plugins.push(plugin);
            }
            None => tracing::warn!(plugin = %id, "skipping unknown plugin id"),
        }
    }
    if plugins.is_empty() {
        anyhow::bail!("no configured plugin could be built");
    }
    Ok((plugins, host))
}

/// The evidence sources the daemon diagnoses with, and a warning for each
/// one it was asked for and could not build.
///
/// - **Proxmox** needs both `[evidence.proxmox]` (where it is) and
///   `BEACON_PROXMOX_TOKEN` (`proxmox_token`). With either alone, a token
///   of the wrong shape, a table that does not parse or a `ca_file` that
///   cannot be read, it stays off and a warning says why. No warning ever
///   carries the token.
/// - **Host** evidence (systemd units and Docker containers) is `host`'s,
///   registered only when `host` is one of `plugins`: the evidence then
///   reads the scrape the host target's own checks keep. A host plugin
///   the supervisor does not run would scrape on its own, so it is refused.
/// - Any other `[evidence.<source>]` names no source and is warned about.
///
/// Every source is advisory: a missing one makes diagnoses `unknown`,
/// never a probe fail, so none of this is fatal.
pub fn evidence_sources(
    config: &BTreeMap<String, toml::Value>,
    proxmox_token: Option<&str>,
    plugins: &[Arc<dyn Plugin>],
    host: Option<&HostPlugin>,
) -> (EvidenceSources, Vec<String>) {
    let (proxmox, mut warnings) = build_proxmox_source(config, proxmox_token);
    let (sources, more) = evidence_sources_with_proxmox(config, proxmox, plugins, host);
    warnings.extend(more);
    (sources, warnings)
}

/// Build the one shared Proxmox source from `[evidence.proxmox]` and the token.
/// Returns warnings when it is off; never repeats the token.
pub fn build_proxmox_source(
    config: &BTreeMap<String, toml::Value>,
    proxmox_token: Option<&str>,
) -> (Option<Arc<ProxmoxSource>>, Vec<String>) {
    let token = proxmox_token.filter(|t| !t.trim().is_empty());
    match (config.get(PROXMOX), token) {
        (None, None) => (None, Vec::new()),
        (Some(_), None) => (
            None,
            vec![format!(
                "[evidence.{PROXMOX}] is set but BEACON_PROXMOX_TOKEN is not: \
                 the Proxmox evidence source is off"
            )],
        ),
        (None, Some(_)) => (
            None,
            vec![format!(
                "BEACON_PROXMOX_TOKEN is set but [evidence.{PROXMOX}] is not, so \
                 BEACON does not know where Proxmox is: the Proxmox evidence source is off"
            )],
        ),
        (Some(table), Some(token)) => match proxmox_source(table, token) {
            Ok((source, url)) => {
                tracing::info!(url = %url, "proxmox evidence source enabled");
                (Some(Arc::new(source)), Vec::new())
            }
            Err(why) => (
                None,
                vec![format!(
                    "[evidence.{PROXMOX}]: {why}: the Proxmox evidence source is off"
                )],
            ),
        },
    }
}

/// [`evidence_sources`] with an already-built shared Proxmox source, so the
/// cause verifier and host plugin use one client and one telemetry cache.
pub fn evidence_sources_with_proxmox(
    config: &BTreeMap<String, toml::Value>,
    proxmox: Option<Arc<ProxmoxSource>>,
    plugins: &[Arc<dyn Plugin>],
    host: Option<&HostPlugin>,
) -> (EvidenceSources, Vec<String>) {
    let mut sources = EvidenceSources::default();
    let mut warnings = Vec::new();

    if let Some(source) = proxmox {
        sources.changes.push(source.clone());
        sources.facts.push(source);
    }

    for name in config.keys().filter(|name| name.as_str() != PROXMOX) {
        warnings.push(format!(
            "[evidence.{name}] names no evidence source BEACON has (it has {PROXMOX}); ignored"
        ));
    }

    if let Some(host) = host {
        let runs = plugins
            .iter()
            .any(|p| std::ptr::addr_eq(Arc::as_ptr(p), host as *const HostPlugin));
        if runs {
            let evidence = host.evidence();
            sources.changes.push(evidence.clone());
            sources.facts.push(evidence);
        } else {
            warnings.push(
                "the host plugin given for unit and container evidence is not the one \
                 the checks run, so it would scrape exporters a second time: unit and \
                 container evidence is off"
                    .to_string(),
            );
        }
    }

    (sources, warnings)
}

/// The `[evidence.<source>]` key of the Proxmox source.
const PROXMOX: &str = beacon_source_proxmox::SOURCE_ID;

/// The Proxmox source from its table and token, along with its configured URL.
/// Err says what is wrong and never repeats the token.
fn proxmox_source(table: &toml::Value, token: &str) -> Result<(ProxmoxSource, String), String> {
    let config: ProxmoxConfig = table.clone().try_into().map_err(|e| e.to_string())?;
    let url = config.url.to_string();
    let token = ProxmoxToken::parse(token)?;
    Ok((ProxmoxSource::new(config, token)?, url))
}

/// A warning for each target whose `[target.scope]` units or containers
/// cannot be read: its `exporter` names no target, or names one with no
/// valid `[target.settings.host.exporter] url` (not a host target, or one
/// that never opted in). The target is still monitored; its incidents'
/// unit and container evidence is missing, so they diagnose `unknown`.
pub fn scope_warnings(targets: &[Target]) -> Vec<String> {
    let mut warnings = Vec::new();
    for target in targets {
        let mut named: Vec<&TargetId> = Vec::new();
        for item in &target.scope.items {
            if let ScopeItem::Unit { exporter, .. } | ScopeItem::Container { exporter, .. } = item {
                if !named.contains(&exporter) {
                    named.push(exporter);
                }
            }
        }
        for exporter in named {
            match targets.iter().find(|t| &t.id == exporter) {
                None => warnings.push(format!(
                    "target {}: [target.scope] exporter {:?} names no target, so its units \
                     and containers have no evidence and its incidents will be diagnosed unknown",
                    target.name, exporter.0
                )),
                Some(host) if exporter_url(host).is_none() => warnings.push(format!(
                    "target {}: [target.scope] exporter {:?} names a target with no valid \
                     [target.settings.host.exporter] url, so its units and containers have no \
                     evidence and its incidents will be diagnosed unknown",
                    target.name, host.name
                )),
                Some(_) => {}
            }
        }
    }
    warnings
}

/// The diagnosis host's tuning as the daemon runs it. Its lookback and
/// evidence window must stay `diagnosis_host::LOOKBACK` and
/// `cause::EVIDENCE_WINDOW`: the incidents API lists an incident's change
/// events over those two, so a host that read a different span would show
/// a list that differs from the evidence its rules used.
pub fn diagnosis_config() -> DiagnosisConfig {
    DiagnosisConfig::default()
}

/// The diagnosis host as the daemon runs it, and the feed the supervisor
/// offers incidents through (`build_supervisor(..).with_diagnosis(feed)`).
///
/// One diagnoser, core's cause verifier, with the host's own rules.
/// `targets` is the list the API replaces on reload, so exporter and name
/// lookups follow edits; `notifiers` is the set alerting uses, so a
/// follow-up goes to the notifiers configured when it is sent. Whether an
/// incident's metric is an availability check comes from `plugins`
/// (`Metric::is_availability`), as the supervisor decides it. The host
/// stops with `cancel`, or with `DiagnosisHost::stop`.
pub fn build_diagnosis(
    store: Arc<dyn Store>,
    notifiers: NotifierSet,
    sources: EvidenceSources,
    targets: Arc<tokio::sync::RwLock<Vec<Target>>>,
    plugins: &[Arc<dyn Plugin>],
    cancel: &CancellationToken,
) -> (DiagnosisHost, DiagnosisFeed) {
    let config = diagnosis_config();
    let availability: BTreeSet<(String, String)> = plugins
        .iter()
        .flat_map(|plugin| {
            plugin
                .metrics()
                .into_iter()
                .filter(|metric| metric.is_availability())
                .map(|metric| (plugin.id().to_string(), metric.id().to_string()))
                .collect::<Vec<_>>()
        })
        .collect();
    let deps = DiagnosisDeps {
        store,
        notifiers,
        sources,
        diagnosers: vec![Arc::new(CauseVerifier {
            rules: config.rules,
        })],
        targets,
        availability: Arc::new(move |plugin: &str, metric: &str| {
            availability.contains(&(plugin.to_string(), metric.to_string()))
        }),
    };
    DiagnosisHost::spawn(deps, config, cancel)
}

/// The supervisor exactly as the daemon runs it: every registered plugin's
/// metrics fanned out per target, with every plugin's analysts attached.
///
/// One function so `main.rs` and the end-to-end tests cannot drift apart;
/// before it existed, dropping `.with_analyst_factory` from `main.rs` failed
/// no test while the whole intelligence layer went dark.
pub fn build_supervisor(
    store: Arc<dyn Store>,
    notifiers: impl Into<NotifierSet>,
    plugins: Vec<Arc<dyn Plugin>>,
    cancel: CancellationToken,
) -> Supervisor {
    Supervisor::new(
        store,
        notifiers,
        metric_factory_for(plugins.clone()),
        cancel,
    )
    // C1: without this, the supervisor defaults to `no_analysts()` and
    // the entire intelligence layer never runs in production -- see
    // `analyst_factory_for`'s doc below.
    .with_analyst_factory(analyst_factory_for(plugins))
}

/// Build the `MetricFactory` that schedules every applicable metric of every
/// registered plugin for each target, one task per (target, metric).
///
/// Every applicable metric is prepared before its target is scheduled; a
/// failure fails the whole target as one `ApplyFailure::MetricBuild`, never a
/// partial fan-out (see `MetricFactory`'s doc). A failed build forgets the
/// target on the metrics this call prepared (`Metric::forget`), so a target
/// that never starts leaves nothing cached. Metrics are built once, up
/// front, and shared by every target: see `MetricRegistry`.
///
/// Each pair's interval is the metric's own default, overridden per target
/// by `[target.settings.<plugin>.<metric>].interval`; `run_target` ticks on
/// exactly that, never on `target.interval`.
pub fn metric_factory_for(plugins: Vec<Arc<dyn Plugin>>) -> MetricFactory {
    let registry = build_registry(&plugins);
    Arc::new(move |target: &Target| {
        let mut pairs: Vec<(TargetKey, Arc<dyn Metric>, std::time::Duration)> = Vec::new();
        for (plugin_id, metric) in applicable(&registry, target) {
            if let Err(e) = metric.prepare(target) {
                // The build fails as a whole, so a target that was not
                // already running never enters the supervisor and is never
                // forgotten there: drop what this call's prepares cached.
                // Harmless for a running target whose edit failed: its
                // metrics rebuild a forgotten client or fetch slot on the
                // next probe.
                for (_, prepared, _) in &pairs {
                    prepared.forget(&target.id);
                }
                metric.forget(&target.id);
                return Err(format!(
                    "could not prepare {plugin_id}/{} for target {}: {e}",
                    metric.id(),
                    target.name
                ));
            }
            let key = TargetKey::new(target.id.clone(), plugin_id.clone(), metric.id());
            let interval =
                target.resolve_metric_interval(&plugin_id, metric.id(), metric.interval());
            pairs.push((key, metric, interval));
        }
        Ok(pairs)
    })
}

/// Build an `AnalystFactory` that gives every target its own set of advisory
/// analysts, one instance per target, for every installed plugin, and says
/// which of them do not apply to it.
///
/// This is C1's fix: without this function (and the `.with_analyst_factory`
/// call on `Supervisor` in [`build_supervisor`] above), `Supervisor::with_analyst_factory`
/// is never called in production, so the supervisor silently falls back to
/// `no_analysts()` (see `crates/core/src/supervisor.rs`) and the entire
/// intelligence layer -- `SampleBus`, `AnalystRunner`, `record_signal`, the
/// `signals` table, `WebVitalsPlugin::intelligence()`'s `BaselineAnalyst` --
/// never runs, despite being fully built, tested, and advertised in
/// docs/intelligence.md.
///
/// One factory call per target *host*, not per metric task: the supervisor
/// calls it when it starts a target's `AnalystHost`, and again when an edit
/// replaces the target's metric tasks (the host keeps any analyst it is
/// already running). `Plugin::intelligence()` is called inside the closure,
/// once per call, not once up front like `Plugin::metrics()`: it returns
/// owned `Box<dyn Analyst>`s with no `Clone` bound, so building fresh ones
/// is the only way to hand every target its own instance.
///
/// Applicability: each analyst's declared inputs are checked with
/// `missing_inputs` against the samples emitted by the metrics of its own
/// plugin that apply to this target (`applicable`, the same predicate the
/// metric factory schedules from). An analyst with any input missing
/// becomes `AnalystSlot::NotApplicable` naming them, rather than a runner
/// whose bus never fills. The registry is built once, up front, as in
/// `metric_factory_for`.
pub fn analyst_factory_for(plugins: Vec<Arc<dyn Plugin>>) -> AnalystFactory {
    let registry = build_registry(&plugins);
    Arc::new(move |target: &Target| {
        let metrics = applicable(&registry, target);
        let mut slots: Vec<AnalystSlot> = Vec::new();
        for plugin in &plugins {
            let plugin_id = plugin.id();
            let emitted: Vec<&str> = metrics
                .iter()
                .filter(|(id, _)| id == plugin_id)
                .flat_map(|(_, metric)| metric.samples().iter().map(|s| s.name))
                .collect();
            for analyst in plugin.intelligence() {
                let missing = missing_inputs(analyst.inputs(), &emitted);
                if missing.is_empty() {
                    slots.push(AnalystSlot::Run {
                        plugin_id: plugin_id.to_string(),
                        analyst,
                    });
                } else {
                    slots.push(AnalystSlot::NotApplicable {
                        plugin_id: plugin_id.to_string(),
                        analyst_id: analyst.id().to_string(),
                        missing,
                    });
                }
            }
        }
        slots
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use beacon_core::domain::TargetId;
    use beacon_core::intelligence::AnalystRunner;
    use beacon_core::plugin::Analyst;
    use beacon_core::testing::FakeStore;
    use std::collections::BTreeMap;

    /// The analysts of every `Run` slot; any other slot fails the test.
    fn run_analysts(slots: Vec<AnalystSlot>) -> Vec<Box<dyn Analyst>> {
        slots
            .into_iter()
            .map(|slot| match slot {
                AnalystSlot::Run { analyst, .. } => analyst,
                AnalystSlot::NotApplicable {
                    analyst_id,
                    missing,
                    ..
                } => panic!("{analyst_id} is not applicable: missing {missing:?}"),
            })
            .collect()
    }

    fn sample_target(name: &str) -> Target {
        Target {
            id: TargetId(name.into()),
            name: name.into(),
            address: beacon_core::domain::Address::Url("https://example.com".parse().unwrap()),
            interval: std::time::Duration::from_secs(30),
            timeout: std::time::Duration::from_secs(10),
            failure_threshold: 3,
            recovery_threshold: 2,
            degraded_threshold: 2,
            alert_cooldown: std::time::Duration::from_secs(300),
            remind_every: None,
            settings: BTreeMap::new(),
            scope: Default::default(),
        }
    }

    /// The incidents API lists an incident's change events over `LOOKBACK`
    /// and `EVIDENCE_WINDOW`; a host run with other values would show a list
    /// that differs from the evidence its rules used (Task 15 review round 1).
    #[test]
    fn the_daemons_diagnosis_windows_are_the_ones_the_incidents_api_reads() {
        let config = diagnosis_config();
        assert_eq!(config.lookback, beacon_core::diagnosis_host::LOOKBACK);
        assert_eq!(
            config.rules.evidence_window,
            beacon_core::cause::EVIDENCE_WINDOW
        );
    }

    /// The binary loads the network plugin, with both of its metrics, from
    /// the configured list: without it a host target runs no check at all.
    #[test]
    fn the_network_plugin_is_loaded() {
        let plugins = load_plugins(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
        let network = plugins
            .iter()
            .find(|p| p.id() == "network")
            .expect("the configured plugins must include network");
        let ids: Vec<String> = network.metrics().iter().map(|m| m.id().into()).collect();
        assert_eq!(ids, vec!["port", "ping"]);
    }

    /// The binary loads the heartbeat plugin, with its `checkin` metric,
    /// from the configured list: without it a heartbeat target runs no
    /// check at all, and every missed backup goes unnoticed.
    #[test]
    fn the_heartbeat_plugin_is_loaded() {
        let plugins = load_plugins(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
        let heartbeat = plugins
            .iter()
            .find(|p| p.id() == "heartbeat")
            .expect("the configured plugins must include heartbeat");
        let ids: Vec<String> = heartbeat.metrics().iter().map(|m| m.id().into()).collect();
        assert_eq!(ids, vec!["checkin"]);
    }

    /// The binary loads the host plugin, with all seven of its metrics,
    /// from the configured list: without it a target that names its
    /// exporter runs no resource check at all.
    #[test]
    fn the_host_plugin_is_loaded_with_seven_metrics() {
        let plugins = load_plugins(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
        let host = plugins
            .iter()
            .find(|p| p.id() == "host")
            .expect("the configured plugins must include host");
        let ids: Vec<String> = host.metrics().iter().map(|m| m.id().into()).collect();
        assert_eq!(
            ids,
            vec![
                "exporter",
                "cpu",
                "memory",
                "disk_space",
                "disk_io",
                "service",
                "traffic"
            ]
        );
    }

    /// C1: `analyst_factory_for` must actually build a plugin's declared
    /// analysts, not return an empty `Vec` -- the exact shape the bug this
    /// task fixes took: `Supervisor` silently defaulting to `no_analysts()`
    /// because nothing in `main` ever called `.with_analyst_factory`. This
    /// proves the factory itself is wired to `WebVitalsPlugin::intelligence()`
    /// and that the analyst it builds actually observes and produces a
    /// signal when driven through the real `AnalystRunner` -- the same path
    /// `AnalystHost` (`crates/core/src/analyst_host.rs::run_host`) drives it
    /// through in production.
    #[tokio::test]
    async fn analyst_factory_builds_the_plugins_declared_analysts_and_they_observe() {
        let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebVitalsPlugin::new())];
        let factory = analyst_factory_for(plugins);

        let target = sample_target("t");
        let analysts = run_analysts(factory(&target));

        // `sample_target()` is https, so every declared analyst applies.
        // `run_analysts` panics on any `NotApplicable` slot.
        let ids: Vec<&str> = analysts.iter().map(|a| a.id()).collect();
        assert_eq!(
            ids,
            vec!["baseline"],
            "web-vitals declares one analyst (baseline); the factory must build it as a Run slot"
        );

        // Drive it through the real AnalystRunner, exactly like
        // `analyst_host::run_host` does, and confirm it actually reaches
        // `Store::record_signal` -- proof this is a live, wired path, not
        // just a non-empty Vec that is still never fed anything.
        let store: Arc<dyn beacon_core::store::Store> = Arc::new(FakeStore::new());
        let mut runners: Vec<AnalystRunner> = analysts
            .into_iter()
            .map(|a| {
                AnalystRunner::new(
                    "test",
                    target.id.clone(),
                    a,
                    Arc::clone(&store),
                    beacon_core::status_board::AnalystStatusBoard::default(),
                )
            })
            .collect();

        // Warm up past the baseline analyst's warmup window with a stable
        // latency, then feed one wildly extreme value, twice: a signal
        // needs two in a row.
        for _ in 0..60 {
            let result = beacon_core::domain::ProbeResult {
                key: beacon_core::domain::TargetKey::new(target.id.clone(), "web-vitals", "uptime"),
                at: chrono::Utc::now(),
                outcome: beacon_core::domain::Outcome::Up { status: 200 },
                latency: Some(std::time::Duration::from_millis(100)),
                samples: vec![("latency_ms".into(), 100.0)],
            };
            for runner in runners.iter_mut() {
                runner.feed(&result).await;
            }
        }
        let extreme = beacon_core::domain::ProbeResult {
            key: beacon_core::domain::TargetKey::new(target.id.clone(), "web-vitals", "uptime"),
            at: chrono::Utc::now(),
            outcome: beacon_core::domain::Outcome::Up { status: 200 },
            latency: Some(std::time::Duration::from_secs(100)),
            samples: vec![("latency_ms".into(), 100_000.0)],
        };
        for _ in 0..2 {
            for runner in runners.iter_mut() {
                runner.feed(&extreme).await;
            }
        }

        let signals = store.signals(&target.id, 10).await.unwrap();
        assert!(
            !signals.is_empty(),
            "the baseline analyst built by analyst_factory_for must actually run and record a signal \
             for an extreme value, proving the factory wires a live analyst, not a decorative one"
        );
    }

    /// Each target passed to the factory's closure must get its own analyst
    /// instance, keyed by that call -- proof the factory does not
    /// accidentally share one `BaselineAnalyst` `Box` across targets (it
    /// cannot: `Box<dyn Analyst>` is not `Clone`), matching I10's "one
    /// instance per target" requirement.
    #[test]
    fn each_target_gets_its_own_independently_built_analyst_set() {
        let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebVitalsPlugin::new())];
        let factory = analyst_factory_for(plugins);

        let a = run_analysts(factory(&sample_target("a")));
        let b = run_analysts(factory(&sample_target("b")));

        // baseline, `Run` for an https target.
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        // Distinct heap allocations: two independent calls to
        // Plugin::intelligence(), not one shared instance handed out twice.
        assert!(
            !std::ptr::eq(
                a[0].as_ref() as *const dyn Analyst as *const (),
                b[0].as_ref() as *const dyn Analyst as *const ()
            ),
            "each target must get its own freshly-built analyst instance"
        );
    }

    /// C2/C3: `metric_factory_for` must resolve each pair's own interval
    /// from the metric, not from `target.interval` -- proof at the real
    /// production wiring's own level, not just `beacon-core`'s generic
    /// `Supervisor`/`run_target` plumbing (see
    /// `crates/core/tests/run_target_ticks_on_its_own_metric_interval.rs`
    /// for that). `WebVitalsPlugin`'s `TlsMetric` defaults to an hourly
    /// cadence specifically because "a handshake per 30s against a
    /// customer's site is rude" (see `TlsConfig`'s doc) -- before this fix,
    /// the target's own `interval` (here, 30s, matching
    /// `beacon.example.toml`'s default) was what actually drove every
    /// metric's ticker, so a target configured for the documented 30s
    /// uptime cadence silently probed TLS 120x more often than intended.
    #[test]
    fn tls_resolves_to_its_own_hourly_default_not_the_targets_30s_interval() {
        let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebVitalsPlugin::new())];
        let factory = metric_factory_for(plugins);

        let mut target = sample_target("t");
        target.interval = std::time::Duration::from_secs(30); // matches beacon.example.toml

        let pairs = factory(&target).unwrap();
        let (_, _, tls_interval) = pairs
            .iter()
            .find(|(key, _, _)| key.metric == "tls")
            .expect("web-vitals must schedule a tls pair");

        assert_eq!(
            *tls_interval,
            std::time::Duration::from_secs(3600),
            "tls must resolve to its own hourly default, not the target's 30s interval: got {tls_interval:?}"
        );

        let (_, _, uptime_interval) = pairs
            .iter()
            .find(|(key, _, _)| key.metric == "uptime")
            .expect("web-vitals must schedule an uptime pair");
        assert_eq!(
            *uptime_interval,
            std::time::Duration::from_secs(30),
            "uptime's own default (30s) happens to match target.interval here, but must come from \
             the metric, not from target.interval directly: got {uptime_interval:?}"
        );
    }

    /// A per-target `[target.settings.web-vitals.tls].interval` override
    /// must take priority over `TlsMetric`'s own default -- the operator-
    /// facing half of C2/C3 (C3): before this fix nothing read this key at
    /// all, so setting it had no effect on probing cadence whatsoever.
    #[test]
    fn a_per_target_tls_interval_override_takes_priority_over_the_metrics_default() {
        let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(WebVitalsPlugin::new())];
        let factory = metric_factory_for(plugins);

        let mut target = sample_target("t");
        let mut metric_settings = BTreeMap::new();
        metric_settings.insert(
            "tls".to_string(),
            toml::Value::try_from(BTreeMap::from([("interval".to_string(), "5m".to_string())]))
                .unwrap(),
        );
        target
            .settings
            .insert("web-vitals".to_string(), metric_settings);

        let pairs = factory(&target).unwrap();
        let (_, _, tls_interval) = pairs
            .iter()
            .find(|(key, _, _)| key.metric == "tls")
            .expect("web-vitals must schedule a tls pair");

        assert_eq!(
            *tls_interval,
            std::time::Duration::from_secs(300),
            "an operator-configured [target.settings.web-vitals.tls].interval must override the default: \
             got {tls_interval:?}"
        );
    }
}
