#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A scrape whose reply has lines the parser could not read says so in
//! BEACON's log, at debug, with how many (spec §3): the parser skips a
//! broken line so one odd series never costs the rest of the scrape, and
//! the count is how an operator learns why a series a check wanted is
//! missing.
//!
//! A hand-rolled subscriber, installed once as the global default, keeps
//! each event's fields per thread, as core's config tests do: no new
//! dependency. The test's runtime is single-threaded, so the scrape's
//! events land on its thread.

use std::cell::RefCell;
use std::time::Duration;

use beacon_core::domain::TargetId;
use beacon_plugin_host::scrape::Scraper;
use beacon_plugin_host::test_server::{prom, TestServer};

/// Every field of one event as `name=value`.
struct Fields(Vec<String>);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push(format!("{}={value:?}", field.name()));
    }
}

thread_local! {
    static EVENTS: RefCell<Vec<Vec<String>>> = const { RefCell::new(Vec::new()) };
}

struct Capture;

impl tracing::Subscriber for Capture {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields(Vec::new());
        event.record(&mut fields);
        EVENTS.with(|e| e.borrow_mut().push(fields.0));
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

/// Scrape `body` once and return the events logged on this thread.
async fn events_of(body: &str) -> Vec<Vec<String>> {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        tracing::subscriber::set_global_default(Capture).expect("the only global subscriber");
    });
    let reply = prom(body);
    let server = TestServer::start(move |_| reply.clone()).await;
    EVENTS.with(|e| e.borrow_mut().clear());
    Scraper::new()
        .scrape_fresh(
            &TargetId("db".into()),
            &server.url("/metrics"),
            Duration::from_secs(5),
        )
        .await
        .expect("the good lines scrape");
    EVENTS.with(|e| e.borrow().clone())
}

#[tokio::test]
async fn skipped_lines_are_logged_with_their_count() {
    let broken = "node_load1 0.5\n\
                  node_load5{unclosed=\"x\" 0.4\n\
                  node_load15 not-a-number\n";
    let events = events_of(broken).await;
    assert!(
        events
            .iter()
            .any(|fields| fields.contains(&"skipped=2".to_string())),
        "no event names the 2 skipped lines: {events:?}"
    );

    let clean = events_of("node_load1 0.5\n").await;
    assert!(
        !clean.iter().flatten().any(|f| f.starts_with("skipped=")),
        "a clean reply logs no skipped lines: {clean:?}"
    );
}
