//! A typo in the config must fail loudly. An earlier SAIREN daemon fell back to
//! defaults on any parse error, so a customer could believe they were monitored
//! when they were not.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use std::time::Duration;

use beacon_core::config::{Config, ConfigError};

fn write(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, contents).unwrap();
    (dir, path)
}

/// A minimal `tracing::Subscriber` that records every event's formatted
/// message into a *thread-local* buffer, so a test can assert a `warn!`
/// actually fired without pulling in `tracing-subscriber`'s `fmt` machinery
/// or a new dependency this crate does not otherwise need.
///
/// ## Why global-once, not per-test `with_default`
///
/// An earlier version of this helper installed a fresh `CapturingSubscriber`
/// per test via `tracing::subscriber::with_default`, which only scopes the
/// *active dispatcher* to the current thread — but `tracing`'s callsite
/// interest cache (whether a given `warn!` call site has any listener at
/// all) is process-global. Cargo's test harness runs every `#[test]` in
/// this binary concurrently on its own OS thread by default, and several
/// tests in this file call `Config::into_targets()` *without* installing
/// any subscriber at all (they don't care about warnings). Any one of
/// those threads hitting a `warn!` call site with no subscriber installed
/// caches that site as having no interest; a `with_default`-scoped
/// subscriber on another thread can then silently never see events from
/// that site, because the interest was decided by whichever thread got
/// there first, not by whether *that specific call* had a listener.
/// `tracing::callsite::rebuild_interest_cache()` re-evaluates interest, but
/// only against whatever is *currently* installed at the moment it runs —
/// so a concurrent no-subscriber thread calling `into_targets()` a moment
/// later can re-poison the same call site right back to "no interest"
/// before this test's `event()` call ever fires. This reproduced as a
/// genuine, order-dependent intermittent failure (varying from roughly
/// 1-in-5 to 1-in-30 runs) of exactly the tests asserting on a `warn!` call
/// site not otherwise exercised by an earlier test — never reproducible
/// with `--test-threads=1`, confirming it as a concurrency issue and not a
/// logic bug in `into_targets` itself.
///
/// The fix: install exactly one `CapturingSubscriber` as the *global*
/// default, once, via `std::sync::Once`, before any test runs. A global
/// subscriber is registered with `tracing` exactly once and is never absent
/// on any thread at any point during the test run, so no call site can ever
/// be cached as "no interest" by a thread that has no subscriber — there is
/// no such thread once the global default is set. Each event is then routed
/// into a *thread-local* `RefCell<Vec<String>>` rather than one shared
/// buffer, so concurrent tests never see each other's captured messages;
/// `capture_warnings` clears this thread's buffer before running `f` and
/// drains it afterward.
struct MessageVisitor(String);

impl tracing::field::Visit for MessageVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

thread_local! {
    static CAPTURED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct CapturingSubscriber;

impl tracing::Subscriber for CapturingSubscriber {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = MessageVisitor(String::new());
        event.record(&mut visitor);
        CAPTURED.with(|c| c.borrow_mut().push(visitor.0));
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

/// Install `CapturingSubscriber` as the process-wide global default exactly
/// once, idempotently, no matter how many tests call this. See the module
/// doc above for why a global default (not a per-test `with_default` scope)
/// is required to make this file's `warn!`-assertions reliable under
/// cargo's parallel-by-default test threads.
fn ensure_global_capture_installed() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        tracing::subscriber::set_global_default(CapturingSubscriber)
            .expect("no other global default subscriber must be set in this test binary");
    });
}

/// Run `f`, capturing every event's message emitted on *this thread* while
/// it runs, and return them alongside `f`'s result. Safe to call
/// concurrently from several tests: the global subscriber is installed once
/// and each thread's captured messages are isolated in its own
/// thread-local buffer.
fn capture_warnings<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    ensure_global_capture_installed();
    CAPTURED.with(|c| c.borrow_mut().clear());
    let result = f();
    let messages = CAPTURED.with(|c| c.borrow().clone());
    (result, messages)
}

#[test]
fn malformed_toml_is_fatal() {
    let (_dir, path) = write("this is not = = valid toml");
    assert!(
        Config::load(&path).is_err(),
        "a typo must not start the daemon"
    );
}

#[test]
fn missing_file_is_fatal() {
    let err = Config::load(std::path::Path::new("/nonexistent/beacon.toml"));
    assert!(
        err.is_err(),
        "a missing config is a deployment error, not a default"
    );
}

#[test]
fn a_single_bad_target_is_skipped_not_fatal() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "good"
url = "https://example.com/health"

[[target]]
name = "bad"
url = "not a url at all"
"#,
    );

    let config = Config::load(&path).expect("file itself is valid");
    let (targets, errors) = config.into_targets();

    assert_eq!(targets.len(), 1, "the good target survives");
    assert_eq!(targets[0].name, "good");
    assert_eq!(errors.len(), 1, "the bad one is reported, not fatal");
}

#[test]
fn defaults_apply_when_a_target_omits_them() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "api"
url = "https://example.com/health"
"#,
    );

    let (targets, _) = Config::load(&path).unwrap().into_targets();

    assert_eq!(targets[0].interval, std::time::Duration::from_secs(30));
    assert_eq!(targets[0].failure_threshold, 3);
    assert_eq!(targets[0].recovery_threshold, 2);
}

#[test]
fn durations_parse_from_human_strings() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[defaults]
interval = "5m"

[[target]]
name = "api"
url = "https://example.com/health"
"#,
    );

    let (targets, _) = Config::load(&path).unwrap().into_targets();
    assert_eq!(targets[0].interval, std::time::Duration::from_secs(300));
}

#[test]
fn duplicate_target_names_are_reported_and_the_first_is_kept() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "api"
url = "https://first.example.com/health"

[[target]]
name = "api"
url = "https://second.example.com/health"
"#,
    );

    let (targets, errors) = Config::load(&path).unwrap().into_targets();

    assert_eq!(targets.len(), 1, "the first occurrence is kept");
    assert_eq!(
        targets[0].url().unwrap().as_str(),
        "https://first.example.com/health"
    );
    assert_eq!(
        errors.len(),
        1,
        "the duplicate is reported, not silently merged"
    );
}

#[test]
fn an_empty_target_name_is_rejected() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "   "
url = "https://example.com/health"
"#,
    );

    let (targets, errors) = Config::load(&path).unwrap().into_targets();

    assert!(targets.is_empty());
    assert_eq!(errors.len(), 1);
}

#[test]
fn a_zero_interval_is_rejected_rather_than_hot_spinning_the_scheduler() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "api"
url = "https://example.com/health"
interval = "0s"
"#,
    );

    let (targets, errors) = Config::load(&path).unwrap().into_targets();

    assert!(
        targets.is_empty(),
        "a zero interval must not produce a runnable target"
    );
    assert_eq!(errors.len(), 1);
}

#[test]
fn per_metric_settings_are_parsed_and_addressable() {
    let toml = r#"
[[target]]
name = "example"
url = "https://example.com/health"
interval = "30s"

[target.settings.web-vitals.tls]
warn_days = 14

[target.settings.web-vitals.uptime]
expect_status = 200
"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, toml).unwrap();

    let config = beacon_core::config::Config::load(&path).unwrap();
    let (targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    assert_eq!(targets.len(), 1);

    let tls = targets[0]
        .metric_settings("web-vitals", "tls")
        .expect("tls settings present");
    assert_eq!(tls.get("warn_days").and_then(|v| v.as_integer()), Some(14));

    // A metric with no settings block is None, not an error: metrics must
    // supply their own defaults.
    assert!(targets[0]
        .metric_settings("web-vitals", "headers")
        .is_none());
}

/// C4: `beacon.example.toml` used to set `degraded_above` at the top level
/// of `[[target]]` and `connect_timeout` under `[defaults]` -- both fields
/// Task 3 moved into per-metric `[target.settings.web-vitals.uptime]`.
/// `TargetSection`/`DefaultsSection` still deserialise the legacy top-level
/// keys (so an old config is not a hard parse failure), but `into_targets`
/// never reads either back onto the resulting `Target`: they simply vanish.
/// This proves the actual customer-visible consequence directly against
/// `into_targets`'s output, not by scraping log text: a target configured
/// this way gets no `web-vitals.uptime` settings block at all, so
/// `UptimeMetric::config_for` falls back to its hardcoded defaults
/// (`connect_timeout` 5s, no `degraded_above` ceiling) regardless of what
/// the operator wrote.
#[test]
fn legacy_top_level_degraded_above_and_connect_timeout_have_no_effect_on_the_target() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[defaults]
connect_timeout = "9s"

[[target]]
name = "api"
url = "https://example.com/health"
degraded_above = "2s"
"#,
    );

    let (targets, errors) = Config::load(&path).unwrap().into_targets();

    assert!(
        errors.is_empty(),
        "a legacy-shaped config must still load the target, not fail it: {errors:?}"
    );
    assert_eq!(targets.len(), 1);

    // The bug: neither legacy field survives into the target's settings, so
    // UptimeMetric::config_for has nothing to read and silently uses its own
    // hardcoded defaults instead of the operator's values.
    assert!(
        targets[0].metric_settings("web-vitals", "uptime").is_none(),
        "a target configured only through the legacy top-level fields must not silently gain a \
         [target.settings.web-vitals.uptime] block from nowhere -- proving degraded_above and \
         connect_timeout are read from nowhere downstream, i.e. they have no effect"
    );
}

/// C4: a `[[target]]` carrying a legacy top-level `degraded_above` or
/// `expect_status` must produce a loud `warn!` naming the field and where it
/// moved, not just silently drop it (the previous test proves the drop;
/// this proves the operator is told about it).
#[test]
fn legacy_top_level_target_fields_produce_a_warning() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "api"
url = "https://example.com/health"
degraded_above = "2s"
expect_status = 200
"#,
    );

    let ((targets, errors), messages) =
        capture_warnings(|| Config::load(&path).unwrap().into_targets());

    assert!(errors.is_empty());
    assert_eq!(targets.len(), 1);

    let joined = messages.join(" | ");
    assert!(
        joined.contains("degraded_above"),
        "must warn about the legacy degraded_above field; captured messages: {messages:?}"
    );
    assert!(
        joined.contains("expect_status"),
        "must warn about the legacy expect_status field; captured messages: {messages:?}"
    );
}

/// C4: a `[defaults]` block carrying the legacy `connect_timeout` must also
/// warn, even though it applies to every target rather than one specific
/// `[[target]]` section.
#[test]
fn legacy_defaults_connect_timeout_produces_a_warning() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[defaults]
connect_timeout = "9s"

[[target]]
name = "api"
url = "https://example.com/health"
"#,
    );

    let ((targets, errors), messages) =
        capture_warnings(|| Config::load(&path).unwrap().into_targets());

    assert!(errors.is_empty());
    assert_eq!(targets.len(), 1);

    let joined = messages.join(" | ");
    assert!(
        joined.contains("connect_timeout"),
        "must warn about the legacy [defaults].connect_timeout field; captured messages: {messages:?}"
    );
}

/// A config that never used the legacy fields at all must stay silent —
/// warning on every load regardless of content would train operators to
/// ignore the warning.
#[test]
fn a_config_with_no_legacy_fields_produces_no_warning() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "api"
url = "https://example.com/health"

[target.settings.web-vitals.uptime]
degraded_above = "2s"
"#,
    );

    let ((targets, errors), messages) =
        capture_warnings(|| Config::load(&path).unwrap().into_targets());

    assert!(errors.is_empty());
    assert_eq!(targets.len(), 1);
    assert!(
        messages
            .iter()
            .all(|m| !m.contains("degraded_above") && !m.contains("connect_timeout")),
        "a config using only the new per-metric settings shape must not trigger the legacy-field \
         warning; captured messages: {messages:?}"
    );
}

/// The fix's operator-facing half: `[target.settings.web-vitals.uptime]` is
/// the only shape that actually reaches `UptimeMetric::config_for`.
#[test]
fn the_new_per_metric_settings_shape_does_reach_the_target() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "api"
url = "https://example.com/health"

[target.settings.web-vitals.uptime]
degraded_above = "2s"
connect_timeout = "9s"
"#,
    );

    let (targets, errors) = Config::load(&path).unwrap().into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(targets.len(), 1);

    let uptime = targets[0]
        .metric_settings("web-vitals", "uptime")
        .expect("the new-shaped settings block must survive into_targets");
    assert_eq!(
        uptime.get("degraded_above").and_then(|v| v.as_str()),
        Some("2s")
    );
    assert_eq!(
        uptime.get("connect_timeout").and_then(|v| v.as_str()),
        Some("9s")
    );
}

#[test]
fn a_zero_failure_threshold_is_rejected() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "api"
url = "https://example.com/health"
failure_threshold = 0
"#,
    );

    let (targets, errors) = Config::load(&path).unwrap().into_targets();

    assert!(targets.is_empty());
    assert_eq!(errors.len(), 1);
}

/// A valid file with `[store] retention = "<value>"`.
fn with_retention(value: &str) -> String {
    format!(
        "[store]\npath = \"/tmp/beacon.db\"\nretention = \"{value}\"\n\n\
         [[target]]\nname = \"api\"\nurl = \"https://example.com/health\"\n"
    )
}

/// `"0s"` read as "keep forever" would delete every probe, change and
/// signal at the next hourly prune.
#[test]
fn a_zero_retention_is_refused_with_what_it_would_do() {
    let (_dir, path) = write(&with_retention("0s"));
    let err = Config::load(&path).expect_err("a zero retention must not load");
    assert!(matches!(err, ConfigError::Parse(..)), "{err:?}");
    assert!(
        err.to_string()
            .contains(r#"[store] retention = "0s" would delete all history"#),
        "{err}"
    );
}

/// `"90m"` for `"90d"`: a unit typo that destroys history as surely as zero.
#[test]
fn a_retention_under_one_day_is_refused() {
    let (_dir, path) = write(&with_retention("90m"));
    let err = Config::load(&path).expect_err("a 90-minute retention must not load");
    assert!(matches!(err, ConfigError::Parse(..)), "{err:?}");
    let text = err.to_string();
    assert!(text.contains("is under one day"), "{text}");
    assert!(text.contains(r#""1d""#), "{text}");
}

/// Control: one day, and the default when the key is left out, both load.
#[test]
fn one_day_and_the_default_are_accepted() {
    let (_dir, path) = write(&with_retention("1d"));
    let config = Config::load(&path).expect("one day loads");
    assert_eq!(config.store.retention, Duration::from_secs(86_400));

    let (_dir, path) = write(
        "[store]\npath = \"/tmp/beacon.db\"\n\n\
         [[target]]\nname = \"api\"\nurl = \"https://example.com/health\"\n",
    );
    let config = Config::load(&path).expect("no retention loads");
    assert_eq!(config.store.retention, Duration::from_secs(90 * 86_400));
}
