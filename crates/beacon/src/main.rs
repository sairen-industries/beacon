//! BEACON daemon entry point.
//!
//! Rationale: this module only wires concrete implementations together and runs
//! the scheduler. `main` returns `Result` so a fatal error exits non-zero —
//! Docker restart policies depend on it, and an earlier SAIREN daemon exited 0
//! on failure, which silently defeated them.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{bail, Context};
use beacon_core::api::ready::READY_BUDGET;
use beacon_core::api::{router, AppState};
use beacon_core::checkins::StoreCheckIns;
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::Config;
use beacon_core::notify;
use beacon_core::store::backup::{BackupError, DaemonLock};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::watch::{log_news, watch_writes, WATCH_EVERY};
use beacon_core::store::Store;
use beacon_daemon::backup_cli::{self, BackupArgs, RestoreArgs};
use beacon_daemon::replay_cli::{self, ReplayArgs};
use beacon_daemon::{listen, wiring};
use clap::{Parser, Subcommand};
use tokio::sync::RwLock;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "beacon", version = beacon_core::build::VERSION_LINE)]
struct Args {
    /// Path to the config file.
    #[arg(
        short,
        long,
        env = "BEACON_CONFIG",
        default_value = "/etc/beacon/beacon.toml"
    )]
    config: PathBuf,

    /// Bearer token required for every `/api/*` request except `/api/health`
    /// and `/api/ready`, which the container health check and orchestrators
    /// probe without credentials and which carry no detail.
    ///
    /// When absent, the API binds loopback-only rather than risking an
    /// unauthenticated config-write endpoint reachable from the network.
    /// An empty or blank value counts as unset.
    #[arg(long, env = "BEACON_API_TOKEN", hide_env_values = true)]
    api_token: Option<String>,

    /// Bearer token that unlocks `/metrics` only, for a scraper such as
    /// Prometheus. Without it, `/metrics` needs the API token. It does not
    /// allow a non-loopback listen address: only `--api-token` does. An
    /// empty value counts as unset.
    #[arg(long, env = "BEACON_METRICS_TOKEN", hide_env_values = true)]
    metrics_token: Option<String>,

    /// Read-only bearer token that unlocks the always-on display endpoints
    /// (`GET` on status, incidents, timeline, uptime, silences, and target
    /// series/uptime) for a wall screen or kiosk without exposing settings,
    /// target configs, `/metrics`, or any writes. It does not allow a
    /// non-loopback listen address: only `--api-token` does. An empty value
    /// counts as unset.
    #[arg(long, env = "BEACON_DISPLAY_TOKEN", hide_env_values = true)]
    display_token: Option<String>,

    /// A read-only Proxmox API token, `user@realm!tokenid=secret`, for the
    /// cause verifier's Proxmox evidence. It is used only together with
    /// `[evidence.proxmox]` in the config, which says where Proxmox is;
    /// either alone is warned about and leaves that evidence off. Never
    /// put it in the config file. An empty value counts as unset.
    #[arg(long, env = "BEACON_PROXMOX_TOKEN", hide_env_values = true)]
    proxmox_token: Option<String>,

    /// Address the API listens on, e.g. `127.0.0.1:9000` or `[::]:8080`.
    ///
    /// Defaults to `0.0.0.0:8080` with an API token and `127.0.0.1:8080`
    /// without. A non-loopback address without a token is refused.
    #[arg(long, env = "BEACON_LISTEN")]
    listen: Option<std::net::SocketAddr>,

    /// Check that a running daemon in this container is ready, then exit.
    ///
    /// This is the container HEALTHCHECK command. Distroless has no shell and
    /// no curl, so the binary itself GETs its own `/api/ready` endpoint:
    /// readiness, meaning the store can read and write and no probe task has
    /// died, not liveness. `/api/health` remains the always-ok liveness
    /// endpoint and is not what this asks. It always hits loopback, on the
    /// `--listen` port (8080 by default) and in its address family,
    /// regardless of `--api-token`, because this always runs inside the same
    /// container network namespace as the daemon it is checking. The
    /// container `HEALTHCHECK` sees only the environment, so it follows
    /// `BEACON_LISTEN`, not a `--listen` argument, and needs a wildcard or
    /// loopback address (see `listen::health_check_addr`).
    #[arg(long)]
    health_check: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Measure analysts against recorded history.
    Replay(ReplayArgs),
    /// Write a consistent copy of the database. Safe while BEACON runs.
    Backup(BackupArgs),
    /// Replace the database with a backup. BEACON must be stopped.
    Restore(RestoreArgs),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    // None of these start logging or the daemon.
    match args.command {
        Some(Command::Replay(a)) => return replay_cli::run(a).await,
        Some(Command::Backup(a)) => return backup_cli::run_backup(&args.config, a),
        Some(Command::Restore(a)) => return backup_cli::run_restore(&args.config, a),
        None => {}
    }

    if args.health_check {
        return run_health_check(args.listen).await;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    // Loopback by default: config-write access to `/api/*` must never be
    // reachable from the network unless an operator explicitly set a token.
    // Getting this backwards would expose unauthenticated target writes.
    // An explicit non-loopback `--listen` without a token is refused for the
    // same reason; see `listen::bind_addr`. Decided before anything starts:
    // a refused address must not open the store or spawn a probe first, or
    // every restart under a restart policy would probe and record again.
    // An empty `BEACON_API_TOKEN` is no token: see `listen::configured_token`.
    let api_token = listen::configured_token(args.api_token.clone());
    let bind_addr = listen::bind_addr(args.listen, api_token.is_some()).map_err(|refusal| {
        // "set BEACON_API_TOKEN" alone sends the operator to a variable
        // they already set. Say what is wrong with it.
        if args.api_token.is_some() {
            anyhow::anyhow!("{refusal}. BEACON_API_TOKEN is set but empty, which counts as unset")
        } else {
            anyhow::Error::msg(refusal)
        }
    })?;

    ensure_config_file(&args.config)?;
    let mut config = Config::load(&args.config)
        .with_context(|| format!("loading config from {}", args.config.display()))?;
    warn_if_config_dir_unwritable(&args.config);
    beacon_core::config::log_unknown_keys(&config.unknown_keys);
    config.apply_env();

    let store_path = config.store.path.clone();
    if let Some(parent) = store_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating data directory {}", parent.display()))?;
    }
    // Held until main returns: a second daemon on this database, or a
    // `beacon restore`, sees the lock and refuses.
    let _daemon_lock = DaemonLock::acquire(&store_path).map_err(|e| match e {
        BackupError::Locked(p) => anyhow::anyhow!("another BEACON is running on {}", p.display()),
        other => anyhow::Error::new(other).context("taking the daemon lock"),
    })?;
    let retention = config.store.retention;

    let notifier_section = config.notifier.clone();
    let evidence_section = config.evidence.clone();
    let (targets, target_errors) = config.into_targets();

    // Not "skipping": a `[target.scope]` mistake keeps the target
    // monitored, without a scope (`Config::into_targets`).
    for err in &target_errors {
        warn!(
            error = %err,
            "invalid target config: the target is skipped, unless only its [target.scope] is wrong, which leaves it monitored without a scope"
        );
    }

    // Zero targets is valid: a new instance boots into the dashboard's
    // empty-state onboarding screen instead of exiting.

    // A scope whose units or containers cannot be read is advisory: the
    // target is monitored, and its incidents are diagnosed unknown.
    for warning in wiring::scope_warnings(&targets) {
        warn!("{warning}");
    }

    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&store_path)?);

    // After the store: the heartbeat plugin reads check-ins through it.
    // Unknown ids are skipped with a warning; validation failures are fatal.
    // See `wiring::load_plugins`'s doc for why. `started` is this run's
    // start: a check-in sent while BEACON was down was never received, so
    // a heartbeat's missed deadline counts only from here.
    let started = chrono::Utc::now();
    let (proxmox_source, proxmox_warnings) =
        wiring::build_proxmox_source(&evidence_section, args.proxmox_token.as_deref());
    for warning in &proxmox_warnings {
        warn!("{warning}");
    }
    let deps = wiring::PluginDeps {
        checkins: Arc::new(StoreCheckIns::new(Arc::clone(&store), started)),
        proxmox: proxmox_source
            .clone()
            .map(|source| source as Arc<dyn beacon_core::proxmox_telemetry::ProxmoxTelemetry>),
    };
    let (plugins, host_plugin) =
        wiring::load_plugins_with_host(wiring::CONFIGURED_PLUGIN_IDS, &deps)?;

    // C5: a typo'd plugin or metric id under [target.settings] parses fine
    // and is otherwise silently ignored by whichever metric's config_for
    // never finds it — warn loudly, naming the target, the bad key and what
    // is actually registered, rather than letting an operator's setting
    // quietly never apply. See `validate_settings_keys`'s doc.
    beacon_core::plugin::validate_settings_keys(&targets, &plugins);

    // The same builder `api::reload` uses, so startup and every reload agree
    // on which sections become notifiers.
    let (notifiers, notifier_warnings) = notify::build(&notifier_section);
    for warning in &notifier_warnings {
        warn!("{warning}");
    }

    if notifiers.is_empty() {
        warn!("no notifiers configured; probes will be recorded but nothing will be alerted");
    }
    // One set for alerting and follow-ups: a reload's `replace` reaches both.
    let notifiers = notify::NotifierSet::new(notifiers);

    let cancel = CancellationToken::new();

    // The API replaces this list on reload, so the diagnosis host's exporter
    // and name lookups follow every edit.
    let shared_targets = Arc::new(RwLock::new(targets.clone()));

    // After the store, before the supervisor: the supervisor's probes offer
    // to the host's feed from their first Down.
    let (sources, evidence_warnings) = wiring::evidence_sources_with_proxmox(
        &evidence_section,
        proxmox_source,
        &plugins,
        host_plugin.as_deref(),
    );
    for warning in &evidence_warnings {
        warn!("{warning}");
    }
    let (diagnosis, diagnosis_feed) = wiring::build_diagnosis(
        Arc::clone(&store),
        notifiers.clone(),
        sources,
        Arc::clone(&shared_targets),
        &plugins,
        &cancel,
    );

    let supervisor = Arc::new(
        wiring::build_supervisor(
            Arc::clone(&store),
            notifiers,
            plugins.clone(),
            cancel.clone(),
        )
        .with_diagnosis(diagnosis_feed),
    );
    let configured_targets = targets.len();
    let report = supervisor.apply(targets).await;
    if configured_targets > 0 && report.added.is_empty() {
        bail!("no targets could be started");
    }
    info!(
        version = beacon_core::build::VERSION,
        commit = beacon_core::build::COMMIT,
        added = report.added.len(),
        failed = report.failed.len(),
        "beacon started"
    );

    if api_token.as_deref() == Some("change-me") && !bind_addr.ip().is_loopback() {
        warn!(
            "BEACON_API_TOKEN is set to the placeholder \"change-me\"; replace it with a long random value before exposing this instance"
        );
    }
    if api_token.is_none() {
        if args.api_token.is_some() {
            // Said apart from the unset case: in a container this is why a
            // published port suddenly reaches nothing.
            warn!(
                addr = %bind_addr,
                "BEACON_API_TOKEN is set but empty, which counts as unset; binding loopback only. Port-forwarded Docker containers will not be reachable from the host until BEACON_API_TOKEN is set"
            );
        } else {
            warn!(
                addr = %bind_addr,
                "no API token configured; binding loopback only. Port-forwarded Docker containers will not be reachable from the host until BEACON_API_TOKEN is set"
            );
        }
    }

    let display_token = listen::configured_token(args.display_token.clone());
    if display_token.is_some() {
        info!("read-only display token configured");
    }

    let state = AppState {
        store: Arc::clone(&store),
        targets: shared_targets,
        token: api_token,
        writer: Arc::new(ConfigWriter::new(args.config.clone())),
        supervisor: Arc::clone(&supervisor),
        config_path: args.config.clone(),
        plugins: Arc::new(plugins),
        metrics_token: args.metrics_token.clone(),
        display_token,
        retention,
    };

    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("binding API listener on {bind_addr}"))?;
    info!(addr = %bind_addr, "API listening");

    let mut tasks = JoinSet::new();
    let server_cancel = cancel.clone();
    tasks.spawn(async move {
        // Served with each connection's peer address, which the token
        // back-off counts by and logs. Without it every client would share
        // one count; `wrong_tokens_are_logged_by_address.rs` pins it.
        let app = router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
        if let Err(e) = axum::serve(listener, app)
            .with_graceful_shutdown(async move { server_cancel.cancelled().await })
            .await
        {
            error!(error = %e, "API server exited with an error");
        }
        "api-server".to_string()
    });

    let prune_store = Arc::clone(&store);
    let prune_cancel = cancel.clone();
    tasks.spawn(async move {
        run_prune_timer(prune_store, retention, prune_cancel).await;
        "prune-timer".to_string()
    });

    let watch_store = Arc::clone(&store);
    let watch_cancel = cancel.clone();
    tasks.spawn(async move {
        watch_writes(watch_store, WATCH_EVERY, watch_cancel, log_news).await;
        "store-watch".to_string()
    });

    shutdown_signal().await;
    info!("shutdown signal received; draining");
    // Cancel the root token first: this is the daemon-wide shutdown signal.
    // `Supervisor::shutdown` only cancels the individual tokens of targets it
    // is currently tracking — it never touches the root token it was built
    // with, so without this call a reload racing the signal could spawn a
    // target under a token that is not yet cancelled, and the API server's
    // graceful-shutdown future (which waits on this same root token) would
    // never resolve.
    cancel.cancel();
    supervisor.shutdown().await;
    // After the supervisor: no probe is left to offer it an event.
    diagnosis.stop().await;

    // Surface any task that panicked rather than letting it fail silently.
    while let Some(joined) = tasks.join_next().await {
        match joined {
            Ok(name) => info!(task = %name, "task stopped"),
            Err(e) => error!(error = %e, "task panicked"),
        }
    }

    info!("beacon stopped");
    Ok(())
}

/// Return the directory that holds `path`, or `None` when there is no
/// directory to create or probe.
///
/// `Path::new("beacon.toml").parent()` returns `Some("")`, and
/// `create_dir_all("")` fails with `NotFound`, so an empty parent must be
/// treated as absent rather than passed through.
fn config_parent_dir(path: &std::path::Path) -> Option<&std::path::Path> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Some(parent),
        _ => None,
    }
}

/// Create a minimal config file when none exists yet, so a fresh container
/// boots into the dashboard's empty-state onboarding screen.
fn ensure_config_file(path: &std::path::Path) -> anyhow::Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = config_parent_dir(path) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating config directory {}", parent.display()))?;
    }
    std::fs::write(path, "# BEACON configuration created on first start.\n")
        .with_context(|| format!("creating config file {}", path.display()))?;
    info!(path = %path.display(), "created minimal config file");
    Ok(())
}

/// Warn when the config directory is not writable by this user: GUI config
/// saves need a temp-file-then-rename in that directory.
fn warn_if_config_dir_unwritable(path: &std::path::Path) {
    let dir = config_parent_dir(path).unwrap_or(std::path::Path::new("."));
    let probe = dir.join(format!(".beacon-write-check-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
        }
        Err(e) => warn!(
            dir = %dir.display(),
            error = %e,
            "config directory is not writable by this user; GUI config saves will fail until permissions are fixed"
        ),
    }
}

/// Prune old `probe_results` and `signals` rows once an hour until cancelled.
///
/// Hourly, not on every probe: retention is measured in days, so pruning
/// more often than that buys nothing and just adds needless write load to a
/// database that is also being probed into continuously. `interval.tick()`
/// fires immediately on the first call, which would prune on every process
/// start (harmless, but wasted work against fresh data); the first tick is
/// consumed up front so the daemon's first prune happens after a full hour,
/// like every subsequent one.
///
/// Selects on `cancel.cancelled()` on every iteration, exactly like
/// `run_target` in `crates/core/src/scheduler.rs` and the API server's
/// graceful shutdown above: without that, shutdown would have to wait out
/// whichever is sooner of "the current hour-long sleep" or "the in-flight
/// prune," which for the sleep is effectively unbounded and would make this
/// timer the one task that turns `docker stop` into a `docker kill`.
async fn run_prune_timer(
    store: Arc<dyn Store>,
    retention: std::time::Duration,
    cancel: CancellationToken,
) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(3600));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await; // consume the immediate first tick; see doc above

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                info!("prune timer stopping");
                return;
            }
            _ = ticker.tick() => {
                match store.prune(retention).await {
                    Ok(removed) => info!(removed, "pruned old probe results and signals"),
                    Err(e) => error!(error = %e, "prune failed"),
                }
            }
        }
    }
}

/// How long `--health-check` waits for `/api/ready`.
///
/// Above `READY_BUDGET`, so an answer that uses the server's whole budget (a
/// slow reload's 200, a stuck store's 503 "timed out") still arrives and
/// decides the check, instead of losing to a transport timeout of our own.
/// Under the Dockerfile `HEALTHCHECK`'s 3 s `--timeout`, so docker records
/// our one-line verdict rather than killing the check.
const HEALTH_CHECK_TIMEOUT: std::time::Duration =
    READY_BUDGET.saturating_add(std::time::Duration::from_millis(500));

/// GET the local `/api/ready` endpoint and translate the result into a
/// process exit code, without starting the daemon.
///
/// Readiness, not liveness: a 2xx means the store can read and write and no
/// probe task has died. Anything else fails the check, and the readiness
/// body (fixed strings and counts, such as `"store":"write failed"`) goes to
/// stderr so the operator sees which half failed. `/api/health` remains the
/// always-ok liveness endpoint.
///
/// This is the container HEALTHCHECK command (see the Dockerfile). It does
/// not log through `tracing_subscriber` because that init is skipped for this
/// path — a health check runs every 30s and a request-scoped structured log
/// line for each one would swamp the daemon's own logs for no operator
/// benefit. It prints one line to stderr on failure instead, which `docker
/// inspect`'s health log still captures.
async fn run_health_check(listen: Option<std::net::SocketAddr>) -> anyhow::Result<()> {
    let client = reqwest::Client::builder()
        .timeout(HEALTH_CHECK_TIMEOUT)
        .build()
        .context("building health-check HTTP client")?;

    let url = format!("http://{}/api/ready", listen::health_check_addr(listen));
    let result = client.get(url).send().await;
    match result {
        Ok(resp) if resp.status().is_success() => Ok(()),
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            eprintln!("health check failed: {} {}", status, body);
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("health check failed: {e}");
            std::process::exit(1);
        }
    }
}

/// Resolve on SIGTERM or SIGINT.
///
/// Docker sends SIGTERM; handling only ctrl-c would make every container stop a
/// ten-second kill.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(e) => {
                error!(error = %e, "could not install SIGTERM handler");
                return;
            }
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn config_parent_dir_treats_empty_parent_as_none() {
        assert_eq!(config_parent_dir(std::path::Path::new("beacon.toml")), None);
        assert_eq!(config_parent_dir(std::path::Path::new("")), None);
        assert_eq!(config_parent_dir(std::path::Path::new("/")), None);
        assert_eq!(
            config_parent_dir(std::path::Path::new("/etc/beacon/beacon.toml")),
            Some(std::path::Path::new("/etc/beacon"))
        );
    }

    #[test]
    fn ensure_config_file_creates_missing_nested_parent_and_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested").join("dir").join("beacon.toml");

        ensure_config_file(&path).unwrap();

        assert!(path.exists());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# BEACON configuration created on first start.\n"
        );
    }

    #[test]
    fn ensure_config_file_leaves_existing_file_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("beacon.toml");
        std::fs::write(&path, "existing = true\n").unwrap();

        ensure_config_file(&path).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "existing = true\n");
    }
}
