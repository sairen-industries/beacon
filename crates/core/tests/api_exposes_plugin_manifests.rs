//! The dashboard shell learns what to render from the API, not from hardcoded
//! knowledge of any plugin.

#![allow(clippy::expect_used)]

use beacon_core::api;

#[tokio::test]
async fn the_manifest_endpoint_lists_each_plugin() {
    let app = api::test_router_with_plugins();
    let response = api::test_get(&app, "/api/plugins").await;

    assert_eq!(response.status(), 200);
    let body: serde_json::Value = response.json();
    let plugins = body.as_array().expect("an array of plugins");
    assert!(
        !plugins.is_empty(),
        "at least one plugin must be registered"
    );

    let first = &plugins[0];
    assert!(first.get("plugin_id").is_some());
    assert!(first.get("nav_label").is_some());
    assert!(first
        .get("settings_schema")
        .and_then(|s| s.as_array())
        .is_some());
}

/// Plugins contribute metric views on the target page, not dashboard
/// panels: the manifest carries no panel or route list.
#[tokio::test]
async fn a_manifest_has_no_panels_or_routes() {
    let app = api::test_router_with_plugins();
    let response = api::test_get(&app, "/api/plugins").await;

    assert_eq!(response.status(), 200);
    let body: serde_json::Value = response.json();
    let plugins = body.as_array().expect("an array of plugins");
    assert!(!plugins.is_empty(), "the check must not be vacuous");
    for plugin in plugins {
        let object = plugin.as_object().expect("a manifest object");
        assert!(!object.contains_key("panels"), "panels in {plugin}");
        assert!(!object.contains_key("routes"), "routes in {plugin}");
    }
}

/// The target form shows a plugin's settings only for the address kinds it
/// serves, so each manifest says which ones: web-vitals checks URLs only.
#[tokio::test]
async fn a_manifest_lists_the_target_kinds_it_serves() {
    let app = api::test_router_with_plugins();
    let response = api::test_get(&app, "/api/plugins").await;

    assert_eq!(response.status(), 200);
    let body: serde_json::Value = response.json();
    let plugins = body.as_array().expect("an array of plugins");
    let web_vitals = plugins
        .iter()
        .find(|p| p["plugin_id"] == "web-vitals")
        .expect("the web-vitals plugin is registered");
    assert_eq!(
        web_vitals["target_kinds"],
        serde_json::json!(["url"]),
        "in {web_vitals}"
    );
}
