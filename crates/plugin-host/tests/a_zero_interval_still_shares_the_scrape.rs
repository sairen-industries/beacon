#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A reader whose `interval` is `"0s"` still reads the exporter's scrape
//! of its tick (spec §2). Core schedules a zero interval at the metric's
//! default, so the reuse window must be half that default too, not half
//! of zero, which would scrape the exporter again on every reader's tick.
//!
//! Runs the plugin's own metrics, which share one scraper, against the
//! crate's loopback `TestServer`, counting requests served.

use std::collections::BTreeMap;
use std::time::Duration;

use beacon_core::domain::{Address, Target, TargetId};
use beacon_core::plugin::Plugin;
use beacon_plugin_host::test_server::{prom, TestServer};
use beacon_plugin_host::HostPlugin;

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The host target `db` scraping `url`, with `metric`'s table `table`.
fn host(url: &str, metric: &str, table: &str) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.id = TargetId("db".into());
    t.name = "db".into();
    t.address = Address::Host {
        host: beacon_core::config::parse_host("db.internal").unwrap(),
        port: None,
    };
    t.timeout = Duration::from_secs(5);
    let mut tables = BTreeMap::new();
    tables.insert(
        "exporter".to_string(),
        toml::from_str(&format!("url = \"{url}\"")).unwrap(),
    );
    tables.insert(metric.to_string(), toml::from_str(table).unwrap());
    t.settings.insert("host".into(), tables);
    t
}

#[tokio::test]
async fn a_zero_interval_still_shares_the_exporters_scrape() {
    let body = fixture("node_linux_systemd.prom");
    let readers = [
        ("cpu", "interval = \"0s\""),
        ("memory", "interval = \"0s\""),
        ("disk_space", "interval = \"0s\""),
        ("disk_io", "interval = \"0s\""),
        ("service", "interval = \"0s\"\nnames = \"sshd\""),
    ];
    let mut served = Vec::new();
    for (id, table) in readers {
        let body = body.clone();
        let server = TestServer::start(move |_| prom(&body)).await;
        let plugin = HostPlugin::new();
        let metrics = plugin.metrics();
        let find = |want: &str| {
            metrics
                .iter()
                .find(|m| m.id() == want)
                .unwrap_or_else(|| panic!("no metric {want}"))
                .clone()
        };
        let target = host(server.url("/metrics").as_str(), id, table);
        let reader = find(id);
        assert!(reader.prepare(&target).is_ok(), "{id}: {table}");

        // The exporter scrapes afresh, then the reader probes.
        find("exporter").probe(&target).await;
        reader.probe(&target).await;
        served.push((id, server.requests()));
    }
    // One request each: the reader read the exporter's scrape.
    assert_eq!(
        served,
        readers.map(|(id, _)| (id, 1)).to_vec(),
        "requests served per reader with interval 0s"
    );
}
