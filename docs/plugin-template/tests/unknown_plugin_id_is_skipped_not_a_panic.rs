//! Mandatory test 2: an unknown plugin or metric id is skipped with a clear
//! error, never a panic.
//!
//! Rationale: `crates/beacon/src/wiring.rs`'s real `plugin_for` is a `match`
//! on a fixed list of ids -- see `docs/adding-a-collector.md`'s "Registry: a
//! match, not a codegen system". A typo'd or removed plugin id in that match
//! must fall into the `None`/`else` arm and be warned about, not panic the
//! whole daemon over one bad id. This test pins that shape at the scale a
//! copied plugin actually owns: its own registry-style lookup function.

use std::sync::Arc;

use beacon_core::plugin::Plugin;
use beacon_plugin_template::TemplatePlugin;

/// Mirrors `plugin_for` in `crates/beacon/src/wiring.rs`: a `match`, not a
/// registry framework. Copy this shape (with your plugin's real id added
/// alongside `"template"`) into the real `plugin_for` when you wire your
/// plugin in -- do not invent a second lookup mechanism here.
fn plugin_for(id: &str) -> Option<Arc<dyn Plugin>> {
    match id {
        "template" => Some(Arc::new(TemplatePlugin::new())),
        _ => None,
    }
}

#[test]
fn a_known_plugin_id_resolves() {
    assert!(plugin_for("template").is_some());
}

#[test]
fn an_unknown_plugin_id_is_none_not_a_panic() {
    // The point of this test: calling `plugin_for` with a typo'd or removed
    // id must return `None` for the caller to warn-and-skip, not unwind.
    assert!(
        plugin_for("tempalte").is_none(),
        "a typo'd plugin id must not panic or silently match"
    );
    assert!(plugin_for("").is_none());
}

#[test]
fn an_unknown_metric_id_within_a_known_plugin_has_no_declared_metric() {
    // The parallel case one level down: a metric id that does not appear in
    // `Plugin::metrics()` (e.g. a stale `[target.settings.template.<typo>]`
    // block) must be something the caller can detect and warn about, not a
    // panic reachable from this crate. `TemplatePlugin` declares exactly
    // one metric id; anything else is "unknown" by construction.
    let plugin = TemplatePlugin::new();
    let metrics = plugin.metrics();
    let ids: Vec<&str> = metrics.iter().map(|m| m.id()).collect();

    assert!(ids.contains(&"example"));
    assert!(!ids.contains(&"nonexistent-metric"));
}
