//! The `(plugin, metric)` pairs every configured plugin declares, each with
//! its declared samples (`{name, unit, label}`), are written to
//! ui/src/generated/metrics.json, and the committed file is current.
//!
//! Every configured plugin's `UiManifest`, as `/api/plugins` serves it,
//! is written to ui/src/generated/manifests.json the same way, so the UI's
//! tests read the real settings schema and its defaults.
//!
//! Rationale (row 8.4): the old check parsed Rust source with a regex and
//! missed ids built any other way. The binary knows the plugin list, so it
//! writes the real ids, and the UI's tests check its metric view registry
//! against them.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_daemon::wiring::{load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};

const REGENERATE: &str =
    "BEACON_WRITE_GENERATED=1 cargo test -p beacon --test metric_ids_are_current";

/// Pretty JSON with a trailing newline, as the committed file is written.
fn render(values: &[serde_json::Value]) -> String {
    serde_json::to_string_pretty(values).unwrap() + "\n"
}

/// Writes `fresh` to ui/src/generated/`name` under BEACON_WRITE_GENERATED,
/// else fails when the committed file differs from it.
fn write_or_check(name: &str, fresh: &str) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../ui/src/generated")
        .join(name);
    if std::env::var_os("BEACON_WRITE_GENERATED").is_some() {
        std::fs::write(&path, fresh).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == fresh,
        "ui/src/generated/{name} is stale. Regenerate it:\n  {REGENERATE}"
    );
}

#[test]
fn metric_ids_are_current() {
    let plugins = load_plugins(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
    let metrics: Vec<serde_json::Value> = plugins
        .iter()
        .flat_map(|p| {
            let plugin = p.id().to_string();
            p.metrics().into_iter().map(move |m| {
                let samples: Vec<serde_json::Value> = m
                    .samples()
                    .iter()
                    .map(|s| serde_json::json!({"name": s.name, "unit": s.unit, "label": s.label}))
                    .collect();
                serde_json::json!({"plugin": plugin, "metric": m.id(), "samples": samples})
            })
        })
        .collect();
    write_or_check("metrics.json", &render(&metrics));
}

/// The manifests `/api/plugins` serves, in registration order: the UI's
/// form tests read the real fields and defaults from this file rather than
/// a hand-written copy that could drift.
#[test]
fn manifests_are_current() {
    let plugins = load_plugins(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
    let manifests: Vec<serde_json::Value> = plugins
        .iter()
        .map(|p| serde_json::to_value(p.ui()).unwrap())
        .collect();
    write_or_check("manifests.json", &render(&manifests));
}
