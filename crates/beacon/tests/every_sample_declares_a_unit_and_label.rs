//! Every real metric declares every sample's unit and a readable label.
//!
//! Rationale (rows 12.7, 12.8): the dashboard prints a value with its unit
//! and a name a person would use only when the plugin declared them. A
//! sample left as a bare count labelled by its stored name reads as
//! "available_bytes 1288490188.8", which is what this slice removes. The
//! table pins the approved labels, so a rename is a reviewed change.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use beacon_core::plugin::Unit;
use beacon_daemon::wiring::{load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};

/// `(plugin, metric, name, unit, label)` for every sample every configured
/// plugin declares, in registry order and each metric's declared order.
fn declared() -> Vec<(String, String, &'static str, Unit, &'static str)> {
    let plugins = load_plugins(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
    let mut out = Vec::new();
    for p in &plugins {
        for m in p.metrics() {
            for s in m.samples() {
                out.push((
                    p.id().to_string(),
                    m.id().to_string(),
                    s.name,
                    s.unit,
                    s.label,
                ));
            }
        }
    }
    out
}

#[test]
fn every_label_is_a_readable_name() {
    let plugins = load_plugins(CONFIGURED_PLUGIN_IDS, &PluginDeps::detached()).unwrap();
    for p in &plugins {
        for m in p.metrics() {
            let mut names = BTreeSet::new();
            for s in m.samples() {
                let at = format!("{}/{} sample {}", p.id(), m.id(), s.name);
                assert!(!s.label.trim().is_empty(), "{at} has an empty label");
                assert_ne!(s.label, s.name, "{at} is labelled by its own name");
                assert!(names.insert(s.name), "{at} is declared twice");
            }
        }
    }
}

#[test]
fn the_declarations_match_the_plan() {
    use Unit::*;
    let table: &[(&str, &str, &str, Unit, &str)] = &[
        ("web-vitals", "uptime", "latency_ms", Ms, "Response time"),
        ("web-vitals", "dns", "resolve_ms", Ms, "Lookup time"),
        ("web-vitals", "dns", "ttl_s", Seconds, "TTL"),
        ("web-vitals", "dns", "address_count", Count, "Addresses"),
        ("web-vitals", "perf", "ttfb_ms", Ms, "First byte"),
        ("web-vitals", "perf", "dns_ms", Ms, "DNS"),
        ("web-vitals", "perf", "connect_ms", Ms, "Connect"),
        ("web-vitals", "perf", "tls_ms", Ms, "TLS"),
        ("web-vitals", "perf", "transfer_ms", Ms, "Transfer"),
        ("web-vitals", "perf", "total_ms", Ms, "Total"),
        ("web-vitals", "perf", "bytes", Bytes, "Page size"),
        ("web-vitals", "perf", "redirects", Count, "Redirects"),
        (
            "web-vitals",
            "tls",
            "days_remaining",
            Days,
            "Certificate expires in",
        ),
        (
            "web-vitals",
            "domain_expiry",
            "days_remaining",
            Days,
            "Domain expires in",
        ),
        ("web-vitals", "content", "matched", Check, "Content check"),
        ("web-vitals", "content", "bytes", Bytes, "Page size"),
        (
            "web-vitals",
            "headers",
            "hsts",
            Check,
            "Strict-Transport-Security",
        ),
        (
            "web-vitals",
            "headers",
            "csp",
            Check,
            "Content-Security-Policy",
        ),
        (
            "web-vitals",
            "headers",
            "nosniff",
            Check,
            "X-Content-Type-Options",
        ),
        (
            "web-vitals",
            "headers",
            "referrer_policy",
            Check,
            "Referrer-Policy",
        ),
        (
            "web-vitals",
            "headers",
            "frame_options",
            Check,
            "X-Frame-Options",
        ),
        (
            "web-vitals",
            "headers",
            "secure_cookies",
            Check,
            "Secure cookies",
        ),
        ("web-vitals", "headers", "score", Percent, "Score"),
        ("network", "port", "connect_ms", Ms, "Connect time"),
        ("network", "ping", "rtt_ms", Ms, "Round trip"),
        ("network", "ping", "rtt_max_ms", Ms, "Slowest round trip"),
        ("network", "ping", "loss_pct", Percent, "Packet loss"),
        (
            "heartbeat",
            "checkin",
            "since_checkin_seconds",
            Seconds,
            "Since last check-in",
        ),
        (
            "heartbeat",
            "checkin",
            "period_seconds",
            Seconds,
            "Expected every",
        ),
        ("host", "exporter", "scrape_ms", Ms, "Scrape time"),
        ("host", "exporter", "series", Count, "Series"),
        ("host", "cpu", "cpu_pct", Percent, "CPU busy"),
        ("host", "memory", "used_pct", Percent, "Memory used"),
        (
            "host",
            "memory",
            "available_bytes",
            Bytes,
            "Memory available",
        ),
        ("host", "disk_space", "used_pct", Percent, "Disk used"),
        ("host", "disk_space", "free_bytes", Bytes, "Disk free"),
        ("host", "disk_space", "hours_to_full", Hours, "Full in"),
        ("host", "disk_io", "busy_pct", Percent, "Disk busy"),
        ("host", "service", "running", Count, "Running"),
        ("host", "service", "expected", Count, "Expected"),
        ("host", "traffic", "requests_per_s", PerSecond, "Requests"),
        ("host", "traffic", "error_pct", Percent, "Errors"),
    ];
    let mut expected: Vec<_> = table
        .iter()
        .map(|&(p, m, n, u, l)| (p.to_string(), m.to_string(), n, u, l))
        .collect();
    let mut actual = declared();
    // Metrics are compared as a set; samples within a metric keep their
    // declared order (the sort is stable and keys on the metric only).
    expected.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    actual.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    assert_eq!(actual, expected);
}
