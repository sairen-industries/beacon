#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The parser reads what real exporters print: every fixture in
//! `tests/fixtures/` imitates one exporter's output (named in its
//! `# fixture:` header), and each must parse with no line skipped, except
//! `edge_cases.prom`, which carries exactly two malformed lines. The
//! platform prefixes the host metrics detect by are checked here too.

use beacon_plugin_host::parse::Families;

const FIXTURES: &[&str] = &[
    "node_linux.prom",
    "node_linux_systemd.prom",
    "node_darwin.prom",
    "windows_v031.prom",
    "windows_v028.prom",
    "nginx_stub.prom",
    "promhttp_app.prom",
    "otel_app.prom",
    "edge_cases.prom",
];

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn parsed(name: &str) -> Families {
    Families::parse(&fixture(name))
}

#[test]
fn every_fixture_parses_and_only_the_edge_cases_skip_lines() {
    for name in FIXTURES {
        let f = parsed(name);
        let expected_skips = if *name == "edge_cases.prom" { 2 } else { 0 };
        assert_eq!(f.skipped, expected_skips, "{name}: skipped lines");
        assert!(f.sample_count() > 0, "{name}: no samples parsed");
    }
}

#[test]
fn every_sample_line_of_a_real_exporter_becomes_a_sample() {
    // A line that is neither blank nor a comment is a sample line; every
    // one of them must be counted, so nothing is silently dropped.
    for name in FIXTURES.iter().filter(|n| **n != "edge_cases.prom") {
        let text = fixture(name);
        let lines = text
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
            .count();
        assert_eq!(parsed(name).sample_count(), lines, "{name}");
    }
}

#[test]
fn node_linux_has_16_cpu_samples() {
    let f = parsed("node_linux.prom");
    let cpu = f.get("node_cpu_seconds_total");
    assert_eq!(cpu.len(), 16);
    let idle0 = cpu
        .iter()
        .find(|s| s.labels["cpu"] == "0" && s.labels["mode"] == "idle")
        .unwrap();
    assert_eq!(idle0.value, 81234.56);
    assert_eq!(
        f.get("node_memory_MemTotal_bytes")[0].value,
        8.0 * 1024.0 * 1024.0 * 1024.0
    );
}

#[test]
fn windows_service_states_keep_their_spaces() {
    let f = parsed("windows_v031.prom");
    let states = f.get("windows_service_state");
    assert_eq!(states.len(), 14);
    let stop_pending: Vec<&str> = states
        .iter()
        .filter(|s| s.labels["state"] == "stop pending")
        .map(|s| s.labels["name"].as_str())
        .collect();
    assert_eq!(stop_pending, vec!["postgresql", "Spooler"]);
    let running = states
        .iter()
        .find(|s| s.labels["name"] == "postgresql" && s.value == 1.0)
        .unwrap();
    assert_eq!(running.labels["state"], "running");
    // A real Windows path survives its escapes.
    let info = f.get("windows_service_info");
    assert_eq!(
        info[0].labels["path_name"],
        r#""C:\Program Files\PostgreSQL\16\bin\pg_ctl.exe" runservice -N "postgresql""#
    );
}

#[test]
fn prefixes_detect_each_platform() {
    for name in [
        "node_linux.prom",
        "node_linux_systemd.prom",
        "node_darwin.prom",
    ] {
        let f = parsed(name);
        assert!(f.has_prefix("node_"), "{name}");
        assert!(!f.has_prefix("windows_"), "{name}");
    }
    for name in ["windows_v031.prom", "windows_v028.prom"] {
        let f = parsed(name);
        assert!(f.has_prefix("windows_"), "{name}");
        assert!(!f.has_prefix("node_"), "{name}");
    }
    for name in ["nginx_stub.prom", "promhttp_app.prom", "otel_app.prom"] {
        let f = parsed(name);
        assert!(!f.has_prefix("node_"), "{name}");
        assert!(!f.has_prefix("windows_"), "{name}");
    }
}

#[test]
fn the_edge_cases_read_as_written() {
    let f = parsed("edge_cases.prom");
    let escaped = &f.get("edge_escaped")[0];
    assert_eq!(escaped.labels["path"], r"C:\Program Files\App");
    assert_eq!(escaped.labels["quote"], r#"say "hi""#);
    assert_eq!(escaped.labels["text"], "line one\nline two");
    assert_eq!(f.get("edge_trailing_comma")[0].labels["mode"], "idle");
    let special = f.get("edge_special");
    assert!(special[0].value.is_nan());
    assert_eq!(special[1].value, f64::INFINITY);
    assert_eq!(special[2].value, f64::NEG_INFINITY);
    assert_eq!(f.get("edge_timestamped")[0].value, 42.0);
    assert!(!f.has("edge_unclosed"));
    assert!(!f.has("edge_no_value"));
    assert_eq!(f.get("edge_after_errors")[0].value, 5.0);
}
