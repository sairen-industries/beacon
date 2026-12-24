//! C5: a typo'd plugin or metric id under `[target.settings]` must be
//! skipped with a clear, loud warning, never a silent drop.
//!
//! Rationale: this is the spec's mandatory test 2, but the only prior
//! coverage was `docs/plugin-template/tests/unknown_plugin_id_is_skipped_not_a_panic.rs`,
//! which exercises a *copy* of `plugin_for` inside the template crate --
//! never `beacon-core::plugin::validate_settings_keys` against the real
//! config path (`Config::into_targets`). This test goes through that real
//! path: a config file is parsed exactly as the daemon would parse it, and
//! the resulting `Target`s are checked against a registered plugin set with
//! the real function production code calls (`crates/beacon/src/main.rs` and
//! `crate::api::reload` both call exactly this).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::config::Config;
use beacon_core::plugin::{validate_settings_keys, Plugin};
use beacon_core::testing::StubPlugin;

fn write(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, contents).unwrap();
    (dir, path)
}

/// A minimal capturing `tracing::Subscriber`, installed once as the
/// process-wide global default and routing each event into a thread-local
/// buffer. See `config_rejects_malformed_input.rs`'s identical helper's doc
/// for the full explanation of why this must be a global-once subscriber
/// with per-thread buffers, not a per-test `tracing::subscriber::with_default`
/// scope: `tracing`'s callsite interest cache is process-global, and other
/// tests in this file call `into_targets`/`validate_settings_keys` without
/// installing any subscriber at all, which can otherwise race with and
/// silently disable a `with_default`-scoped subscriber on another thread —
/// reproduced here as a genuine, order-dependent intermittent failure under
/// cargo's parallel-by-default test threads, never reproducible with
/// `--test-threads=1`.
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

fn ensure_global_capture_installed() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        tracing::subscriber::set_global_default(CapturingSubscriber)
            .expect("no other global default subscriber must be set in this test binary");
    });
}

fn capture_warnings<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    ensure_global_capture_installed();
    CAPTURED.with(|c| c.borrow_mut().clear());
    let result = f();
    let messages = CAPTURED.with(|c| c.borrow().clone());
    (result, messages)
}

/// `StubPlugin` (from `beacon_core::testing`) registers only
/// `web-vitals`/`uptime` -- no `tls` -- which is exactly the shape needed to
/// reproduce the real bug: a `[target.settings.web-vitals.tsl]` block (`tls`
/// transposed) parses fine and is indistinguishable, to the config loader,
/// from a legitimately unregistered metric id.
#[test]
fn a_transposed_metric_id_under_settings_produces_a_warning_naming_it() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "api"
url = "https://example.com/health"

[target.settings.web-vitals.tsl]
critical_days = 5
"#,
    );

    let (targets, errors) = Config::load(&path).unwrap().into_targets();
    assert!(
        errors.is_empty(),
        "a typo'd settings key must not fail into_targets itself: {errors:?}"
    );
    assert_eq!(targets.len(), 1);

    // The bug's second half: the block still round-trips onto the Target
    // exactly as written -- into_targets does not (and must not) drop it,
    // since a plugin registered later could still make it valid.
    assert!(
        targets[0].metric_settings("web-vitals", "tsl").is_some(),
        "the mis-spelled block must still be present on the Target -- it is silently unread, not removed"
    );
    assert!(
        targets[0].metric_settings("web-vitals", "tls").is_none(),
        "and critically, it must NOT be readable under the correctly-spelled key either -- \
         proving TlsMetric::config_for would find nothing and silently fall back to defaults"
    );

    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(StubPlugin)];
    let (_, messages) = capture_warnings(|| validate_settings_keys(&targets, &plugins));

    let joined = messages.join(" | ");
    assert!(
        joined.contains("tsl"),
        "must warn naming the bad metric id \"tsl\"; captured messages: {messages:?}"
    );
    assert!(
        joined.contains("web-vitals"),
        "must name the plugin the typo'd key was under; captured messages: {messages:?}"
    );
}

/// An unregistered plugin id (not just an unregistered metric within a known
/// plugin) must also warn.
#[test]
fn an_unregistered_plugin_id_under_settings_produces_a_warning_naming_it() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "api"
url = "https://example.com/health"

[target.settings.wob-vitals.uptime]
connect_timeout = "9s"
"#,
    );

    let (targets, errors) = Config::load(&path).unwrap().into_targets();
    assert!(errors.is_empty());
    assert_eq!(targets.len(), 1);

    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(StubPlugin)];
    let (_, messages) = capture_warnings(|| validate_settings_keys(&targets, &plugins));

    let joined = messages.join(" | ");
    assert!(
        joined.contains("wob-vitals"),
        "must warn naming the unregistered plugin id \"wob-vitals\"; captured messages: {messages:?}"
    );
}

/// A correctly-spelled plugin and metric id must produce no warning at all
/// -- the negative case, proving this does not cry wolf on every reload.
#[test]
fn a_correctly_spelled_settings_key_produces_no_warning() {
    let (_dir, path) = write(
        r#"
[store]
path = "/tmp/beacon.db"

[[target]]
name = "api"
url = "https://example.com/health"

[target.settings.web-vitals.uptime]
connect_timeout = "9s"
"#,
    );

    let (targets, errors) = Config::load(&path).unwrap().into_targets();
    assert!(errors.is_empty());
    assert_eq!(targets.len(), 1);

    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(StubPlugin)];
    let (_, messages) = capture_warnings(|| validate_settings_keys(&targets, &plugins));

    assert!(
        messages.is_empty(),
        "a correctly-spelled settings key must not trigger any warning; captured: {messages:?}"
    );
}
