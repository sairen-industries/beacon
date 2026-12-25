//! A target's `[target.scope]` through the API: shown, set, replaced,
//! cleared, and refused when the daemon would report or ignore it.
//!
//! Rationale: the cause verifier can only say why a target went down when
//! the target says what stands behind it, and the dashboard's form is how
//! most operators will say so. A save must never write a scope the daemon
//! would then report (a guest of the wrong shape, units with no exporter)
//! or read as nothing (an exporter with nothing listed, or one naming no
//! target), and a save that does not mention the scope must leave the
//! operator's table exactly as written.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::Config;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::FakeStore;
use serde_json::{json, Value};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

/// A App02 in its own container, and Media in a container whose host
/// target carries the exporter. `nas` stands last with no scope, so a
/// `[target.scope]` written under the wrong `[[target]]` shows on it.
const CONFIG: &str = r#"[store]
path = "/tmp/beacon-scope.db"

[[target]]
name = "app02"
url = "https://app02.example.com/"

[target.scope]
# the App02's container
guest = "pve1/ct/101"

[[target]]
name = "media-ct"
host = "192.168.1.60"

[[target]]
name = "media"
url = "https://media.example.com/"

[target.scope]
guest = "pve1/ct/102"
exporter = "media-ct"
units = ["media.service"]  # started by systemd
containers = ["media"]

[[target]]
name = "nas"
host = "192.168.1.30"
"#;

fn state_with(config: &str) -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, config).unwrap();

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory: MetricFactory =
        beacon_core::testing::scripted_metric_factory(beacon_core::domain::Outcome::Up {
            status: 200,
        });
    let state = AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![])),
        token: None,
        writer: Arc::new(ConfigWriter::new(path.clone())),
        supervisor: Arc::new(Supervisor::new(
            store,
            vec![],
            factory,
            CancellationToken::new(),
        )),
        config_path: path,
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };
    (dir, state)
}

fn state() -> (tempfile::TempDir, AppState) {
    state_with(CONFIG)
}

async fn send(method: &str, path: &str, body: Option<&str>, state: &AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let mut req = axum::http::Request::builder().method(method).uri(path);
    let body = match body {
        Some(body) => {
            req = req.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let res = router(state.clone())
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn file(state: &AppState) -> String {
    std::fs::read_to_string(&state.config_path).unwrap()
}

/// The `scope` table of the `[[target]]` named `name`, as the file has it.
fn scope_on_disk(state: &AppState, name: &str) -> Option<toml::Value> {
    let doc: toml::Table = toml::from_str(&file(state)).unwrap();
    let table = doc["target"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(toml::Value::as_table)
        .find(|t| t.get("name").and_then(toml::Value::as_str) == Some(name))
        .unwrap_or_else(|| panic!("no target {name} in the file"))
        .clone();
    table.get("scope").cloned()
}

/// The file's text from `name`'s `[target.scope]` header to the next
/// `[[target]]` (or the end), comments and spacing included.
fn scope_text(state: &AppState, name: &str) -> Option<String> {
    let text = file(state);
    let own = text.split("[[target]]").find(|section| {
        section
            .lines()
            .any(|line| line.trim() == format!("name = \"{name}\""))
    })?;
    let at = own.find("[target.scope]")?;
    Some(own[at..].to_string())
}

/// Each target's scope keys as the daemon loads them, and that the file
/// loads with nothing to report.
fn loaded_scope_keys(state: &AppState, name: &str) -> Vec<String> {
    let (targets, errors) = Config::load(&state.config_path).unwrap().into_targets();
    assert!(
        errors.is_empty(),
        "the written file loads clean: {errors:?}"
    );
    targets
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("{name} does not run"))
        .scope
        .keys()
}

async fn view(state: &AppState, name: &str) -> Value {
    let (code, body) = send("GET", &format!("/api/targets/{name}/config"), None, state).await;
    assert_eq!(code, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

async fn put(state: &AppState, name: &str, body: &Value) -> (u16, String) {
    send(
        "PUT",
        &format!("/api/targets/{name}"),
        Some(&body.to_string()),
        state,
    )
    .await
}

#[tokio::test]
async fn the_config_view_shows_the_scope_as_written() {
    let (_dir, state) = state();
    let media = view(&state, "media").await;
    assert_eq!(
        media["scope"],
        json!({
            "guest": "pve1/ct/102",
            "node": null,
            "exporter": "media-ct",
            "units": ["media.service"],
            "containers": ["media"],
        })
    );

    let nas = view(&state, "nas").await;
    assert!(
        nas.as_object().unwrap().contains_key("scope"),
        "scope is always in the view: {nas}"
    );
    assert_eq!(nas["scope"], Value::Null);
}

#[tokio::test]
async fn a_save_sets_a_scope_on_the_right_target() {
    let (_dir, state) = state();
    let (code, body) = put(
        &state,
        "media-ct",
        &json!({
            "name": "media-ct",
            "scope": {"guest": "pve1/ct/102", "node": null, "exporter": null, "units": [], "containers": []},
        }),
    )
    .await;
    assert_eq!(code, 200, "{body}");

    // In TOML text a `[target.scope]` belongs to the last `[[target]]`
    // above it: written in the wrong place it would show on another target.
    assert_eq!(
        loaded_scope_keys(&state, "media-ct"),
        ["proxmox:pve1/ct/102"],
        "{}",
        file(&state)
    );
    assert_eq!(
        loaded_scope_keys(&state, "media"),
        [
            "proxmox:pve1/ct/102",
            "systemd:media-ct/media.service",
            "docker:media-ct/media",
        ]
    );
    assert_eq!(loaded_scope_keys(&state, "app02"), ["proxmox:pve1/ct/101"]);
    assert!(
        loaded_scope_keys(&state, "nas").is_empty(),
        "{}",
        file(&state)
    );

    // The running list is what the diagnosis host reads.
    let running = state.targets.read().await;
    let media_ct = running.iter().find(|t| t.name == "media-ct").unwrap();
    assert_eq!(media_ct.scope.keys(), ["proxmox:pve1/ct/102"]);
}

#[tokio::test]
async fn a_created_target_keeps_its_scope() {
    let (_dir, state) = state();
    let scope = json!({
        "guest": "pve/vm/200",
        "node": null,
        "exporter": "media-ct",
        "units": ["go2rtc.service"],
        "containers": [],
    });
    let (code, body) = send(
        "POST",
        "/api/targets",
        Some(&json!({"name": "cam", "host": "192.168.1.70", "scope": scope}).to_string()),
        &state,
    )
    .await;
    assert_eq!(code, 200, "{body}");

    assert_eq!(
        loaded_scope_keys(&state, "cam"),
        ["proxmox:pve/vm/200", "systemd:media-ct/go2rtc.service"],
        "{}",
        file(&state)
    );
    assert!(loaded_scope_keys(&state, "nas").is_empty());
    assert_eq!(view(&state, "cam").await["scope"], scope);
}

#[tokio::test]
async fn an_edit_that_omits_scope_keeps_it_and_null_or_all_blank_removes_it() {
    let (_dir, state) = state();
    let before = scope_text(&state, "app02").unwrap();
    assert!(before.contains("# the App02's container"), "{before}");

    // Positive control: a save that does not mention the scope leaves its
    // table as written, byte for byte.
    let (code, body) = put(
        &state,
        "app02",
        &json!({"name": "app02", "failure_threshold": 4}),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        scope_text(&state, "app02").as_deref(),
        Some(before.as_str())
    );

    let (code, body) = put(&state, "app02", &json!({"name": "app02", "scope": null})).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(scope_on_disk(&state, "app02"), None, "{}", file(&state));
    assert!(loaded_scope_keys(&state, "app02").is_empty());
    assert_eq!(view(&state, "app02").await["scope"], Value::Null);

    let (code, body) = put(
        &state,
        "app02",
        &json!({"name": "app02", "scope": {"guest": "pve1/ct/101"}}),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(loaded_scope_keys(&state, "app02"), ["proxmox:pve1/ct/101"]);

    // A scope that names nothing is no scope.
    let (code, body) = put(
        &state,
        "app02",
        &json!({
            "name": "app02",
            "scope": {"guest": "  ", "exporter": "", "units": [" "], "containers": []},
        }),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(scope_on_disk(&state, "app02"), None, "{}", file(&state));
    assert!(!file(&state).contains("scope = {"), "{}", file(&state));
}

#[tokio::test]
async fn an_edit_replaces_the_whole_scope_and_keeps_unchanged_lines() {
    let (_dir, state) = state();
    let (code, body) = put(
        &state,
        "media",
        &json!({
            "name": "media",
            "scope": {
                "exporter": " media-ct ",
                "units": ["media.service"],
                "containers": ["media", "go2rtc"],
            },
        }),
    )
    .await;
    assert_eq!(code, 200, "{body}");

    let scope = scope_on_disk(&state, "media").unwrap();
    assert_eq!(scope.get("guest"), None, "the guest is gone: {scope}");
    assert_eq!(scope["exporter"].as_str(), Some("media-ct"));
    assert_eq!(
        loaded_scope_keys(&state, "media"),
        [
            "systemd:media-ct/media.service",
            "docker:media-ct/media",
            "docker:media-ct/go2rtc",
        ]
    );
    let text = scope_text(&state, "media").unwrap();
    assert!(
        text.contains("units = [\"media.service\"]  # started by systemd"),
        "the unchanged line keeps its comment: {text}"
    );
}

#[tokio::test]
async fn a_scope_the_daemon_would_report_or_ignore_is_refused() {
    let (_dir, state) = state();
    let before = file(&state);
    // The four messages are the ones in docs/api.md. The form
    // (ui/src/lib/target-form.ts, `scopeRefusal`) finds `[target.scope] `
    // in them and shows what follows under the field.
    for (scope, message) in [
        (
            json!({"guest": "pve/105"}),
            r#"target 'app02' is invalid: [target.scope] guest "pve/105" is not <node>/<ct|vm>/<vmid>, as in "pve1/ct/101""#,
        ),
        (
            json!({"node": "pve/1"}),
            r#"target 'app02' is invalid: [target.scope] node "pve/1" is not a Proxmox node name without '/'"#,
        ),
        (
            json!({"guest": "pve1/ct/101", "node": "pve1"}),
            "target 'app02' is invalid: [target.scope] sets both guest and node; set only one of them",
        ),
        (
            json!({"units": ["app02.service"]}),
            "target 'app02' is invalid: [target.scope] lists units or containers but names no \
             exporter (the host target whose exporter reports them)",
        ),
        (
            json!({"guest": "pve1/ct/101", "exporter": "media-ct"}),
            "target 'app02' is invalid: [target.scope] names an exporter but lists no units or \
             containers",
        ),
        (
            json!({"exporter": "app01", "containers": ["app02"]}),
            r#"target 'app02' is invalid: [target.scope] exporter "app01" is not a running target"#,
        ),
    ] {
        let (code, text) = put(&state, "app02", &json!({"name": "app02", "scope": scope})).await;
        assert_eq!(code, 400, "{scope}: {text}");
        assert_eq!(text, message, "{scope}");
        assert_eq!(
            file(&state),
            before,
            "{scope}: a refused save leaves the file alone"
        );
    }

    // A create is judged the same way.
    let (code, text) = send(
        "POST",
        "/api/targets",
        Some(r#"{"name":"cam","host":"192.168.1.70","scope":{"exporter":"app01","units":["x.service"]}}"#),
        &state,
    )
    .await;
    assert_eq!(code, 400, "{text}");
    assert!(text.contains("[target.scope]"), "{text}");
    assert!(text.contains("cam"), "{text}");
    assert_eq!(file(&state), before);
}

#[tokio::test]
async fn a_node_scope_is_saved_and_shown() {
    let (_dir, state) = state();
    let scope =
        json!({"guest": null, "node": "pve1", "exporter": null, "units": [], "containers": []});
    let (code, body) = put(&state, "app02", &json!({"name": "app02", "scope": scope})).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(loaded_scope_keys(&state, "app02"), ["proxmox:node/pve1"]);
    assert_eq!(view(&state, "app02").await["scope"], scope);
}

#[tokio::test]
async fn an_unknown_scope_key_is_refused() {
    let (_dir, state) = state();
    let before = file(&state);
    // `unit` for `units`: accepted, it would leave the target unscoped in
    // silence. The config file refuses it too.
    let (code, text) = put(
        &state,
        "app02",
        &json!({"name": "app02", "scope": {"unit": ["x"]}}),
    )
    .await;
    assert_eq!(code, 422, "{text}");
    assert_eq!(file(&state), before);
}

#[tokio::test]
async fn a_hand_written_scope_mistake_can_be_fixed_by_a_save() {
    let (_dir, state) = state_with(
        r#"[store]
path = "/tmp/beacon-scope.db"

[[target]]
name = "media-ct"
host = "192.168.1.60"

[[target]]
name = "media"
url = "https://media.example.com/"

[target.scope]
units = ["media.service"]
"#,
    );

    // Positive control: the mistake already refuses a save that keeps it.
    let (code, text) = put(
        &state,
        "media",
        &json!({"name": "media", "failure_threshold": 4}),
    )
    .await;
    assert_eq!(code, 400, "{text}");
    assert!(text.contains("[target.scope]"), "{text}");

    let (code, text) = put(
        &state,
        "media",
        &json!({
            "name": "media",
            "scope": {"exporter": "media-ct", "units": ["media.service"]},
        }),
    )
    .await;
    assert_eq!(code, 200, "{text}");
    assert_eq!(
        loaded_scope_keys(&state, "media"),
        ["systemd:media-ct/media.service"]
    );
}

/// The two mistakes only a save refuses (loading accepts both), written by
/// hand: the save of an unrelated field says what is wrong with the scope
/// and leaves the file alone, and a save that corrects the scope goes
/// through, so the refusal is never a dead end.
#[tokio::test]
async fn a_hand_written_scope_only_a_save_refuses_stops_an_unrelated_save_until_fixed() {
    for (scope, message) in [
        (
            "guest = \"pve1/ct/102\"\nexporter = \"media-ct\"  # units to follow",
            "target 'media' is invalid: [target.scope] names an exporter but lists no units \
             or containers",
        ),
        (
            "exporter = \"app01\"\nunits = [\"media.service\"]",
            r#"target 'media' is invalid: [target.scope] exporter "app01" is not a running target"#,
        ),
    ] {
        let (_dir, state) = state_with(&format!(
            r#"[store]
path = "/tmp/beacon-scope.db"

[[target]]
name = "media-ct"
host = "192.168.1.60"

[[target]]
name = "media"
url = "https://media.example.com/"

[target.scope]
{scope}
"#
        ));
        let before = file(&state);

        let (code, text) = put(
            &state,
            "media",
            &json!({"name": "media", "failure_threshold": 4}),
        )
        .await;
        assert_eq!(code, 400, "{scope}: {text}");
        assert_eq!(text, message, "{scope}");
        assert_eq!(
            file(&state),
            before,
            "{scope}: the refused save leaves the file byte for byte"
        );

        // Another target's save is not held up by it.
        let (code, text) = put(
            &state,
            "media-ct",
            &json!({"name": "media-ct", "failure_threshold": 4}),
        )
        .await;
        assert_eq!(code, 200, "{scope}: {text}");

        // The same unrelated change goes through once the scope is right.
        let (code, text) = put(
            &state,
            "media",
            &json!({
                "name": "media",
                "failure_threshold": 4,
                "scope": {"exporter": "media-ct", "units": ["media.service"]},
            }),
        )
        .await;
        assert_eq!(code, 200, "{scope}: {text}");
        assert_eq!(
            loaded_scope_keys(&state, "media"),
            ["systemd:media-ct/media.service"]
        );
    }
}

#[tokio::test]
async fn renaming_an_exporter_target_carries_the_scopes_that_name_it() {
    let (_dir, state) = state();
    let (code, body) = put(&state, "media-ct", &json!({"name": "media-host"})).await;
    assert_eq!(code, 200, "{body}");

    let scope = scope_on_disk(&state, "media").unwrap();
    assert_eq!(scope["exporter"].as_str(), Some("media-host"), "{scope}");
    assert_eq!(
        loaded_scope_keys(&state, "media"),
        [
            "proxmox:pve1/ct/102",
            "systemd:media-host/media.service",
            "docker:media-host/media",
        ]
    );
    // Only the exporter's value changed: the operator's comment stays.
    let text = scope_text(&state, "media").unwrap();
    assert!(
        text.contains("units = [\"media.service\"]  # started by systemd"),
        "{text}"
    );
    // A scope that does not name the renamed target is left as written.
    assert_eq!(
        scope_text(&state, "app02").as_deref(),
        Some("[target.scope]\n# the App02's container\nguest = \"pve1/ct/101\"\n\n")
    );
}

#[tokio::test]
async fn a_renamed_target_that_names_itself_still_does() {
    let (_dir, state) = state();
    let (code, body) = put(
        &state,
        "media-ct",
        &json!({
            "name": "media-ct",
            "scope": {"exporter": "media-ct", "units": ["docker.service"]},
        }),
    )
    .await;
    assert_eq!(code, 200, "{body}");

    let (code, body) = put(&state, "media-ct", &json!({"name": "media-host"})).await;
    assert_eq!(code, 200, "{body}");
    let scope = scope_on_disk(&state, "media-host").unwrap();
    assert_eq!(scope["exporter"].as_str(), Some("media-host"), "{scope}");
    assert_eq!(
        loaded_scope_keys(&state, "media-host"),
        ["systemd:media-host/docker.service"]
    );
}

/// The decision, pinned: a delete does not unhook the scopes naming the
/// deleted target (the units and containers are the operator's knowledge),
/// and the next save of such a target says which field to fix.
#[tokio::test]
async fn deleting_an_exporter_target_leaves_the_scopes_that_name_it() {
    let (_dir, state) = state();
    let before = scope_text(&state, "media").unwrap();
    let (code, body) = send("DELETE", "/api/targets/media-ct", None, &state).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        scope_text(&state, "media").as_deref(),
        Some(before.as_str())
    );

    let (code, text) = put(
        &state,
        "media",
        &json!({"name": "media", "failure_threshold": 4}),
    )
    .await;
    assert_eq!(code, 400, "{text}");
    assert!(
        text.contains(r#"exporter "media-ct" is not a running target"#),
        "{text}"
    );
}

/// The server half of the form's trace. The UI half,
/// ui/src/targets.scope.trace.test.ts, clicks through the real form and
/// reads the one PUT that leaves it (`BODY` there) and shows a refusal
/// under the field it names (`REFUSAL` there). This test sends that exact
/// body to the real API and gets that exact refusal, so the two halves
/// meet on the same two strings.
#[tokio::test]
async fn the_forms_body_is_saved_and_its_refusal_reads_as_the_form_expects() {
    // `BODY` in ui/src/targets.scope.trace.test.ts.
    const BODY: &str = r#"{"name":"app02","scope":{"guest":"pve1/ct/101","node":null,"exporter":"media-ct","units":["media.service"],"containers":[]}}"#;
    // `REFUSAL` in ui/src/targets.scope.trace.test.ts. The form
    // (ui/src/lib/target-form.ts, `scopeRefusal`) shows what follows
    // `[target.scope] ` under the exporter field.
    const REFUSAL: &str =
        r#"target 'app02' is invalid: [target.scope] exporter "media-ct" is not a running target"#;

    // No target is named media-ct: the save is refused in those words.
    let (_dir, alone) = state_with(
        r#"[store]
path = "/tmp/beacon-scope.db"

[[target]]
name = "app02"
url = "https://app02.example.com/"

[target.scope]
guest = "pve1/ct/101"
"#,
    );
    let before = file(&alone);
    let (code, text) = send("PUT", "/api/targets/app02", Some(BODY), &alone).await;
    assert_eq!(code, 400, "{text}");
    assert_eq!(text, REFUSAL);
    assert_eq!(file(&alone), before);

    // With media-ct there, the same body is saved as sent.
    let (_dir, state) = state();
    let (code, text) = send("PUT", "/api/targets/app02", Some(BODY), &state).await;
    assert_eq!(code, 200, "{text}");
    let sent: Value = serde_json::from_str(BODY).unwrap();
    assert_eq!(view(&state, "app02").await["scope"], sent["scope"]);
    assert_eq!(
        loaded_scope_keys(&state, "app02"),
        ["proxmox:pve1/ct/101", "systemd:media-ct/media.service"]
    );
}

/// A heartbeat target is never diagnosed and its form has no scope group,
/// so a scope it carries (kept when a website became a heartbeat, or
/// written by hand) cannot be put right from the dashboard. The two
/// save-only refusals would turn every later save of it into a dead end.
/// They do not apply to it: the save goes through and the scope stays as
/// written.
#[tokio::test]
async fn a_heartbeat_targets_saves_are_not_held_up_by_a_scope_it_cannot_edit() {
    for scope in [
        "guest = \"pve1/ct/102\"\nexporter = \"media-ct\"  # units to follow",
        "exporter = \"app01\"\nunits = [\"media.service\"]",
    ] {
        let (_dir, state) = state_with(&format!(
            r#"[store]
path = "/tmp/beacon-scope.db"

[[target]]
name = "media-ct"
host = "192.168.1.60"

[[target]]
name = "backup"
heartbeat = "q3M1x0y7Vb2dQeFhK9sTzA"

[target.scope]
{scope}
"#
        ));
        let before = scope_text(&state, "backup");
        assert!(before.is_some(), "{scope}: the file starts with the scope");

        let (code, text) = put(
            &state,
            "backup",
            &json!({"name": "backup", "failure_threshold": 4}),
        )
        .await;
        assert_eq!(
            code, 200,
            "{scope}: a heartbeat's unrelated save must go through: {text}"
        );
        assert_eq!(
            scope_text(&state, "backup"),
            before,
            "{scope}: the scope stays as written"
        );
    }
}
