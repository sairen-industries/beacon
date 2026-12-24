// @vitest-environment happy-dom
// Trace: every configured plugin's registered views reach the target page's
// cards and detail through the real registry, for every metric the
// configured plugins declare.
//
// Rationale: the views' own tests call each view directly, and the target
// page's tests check the page against whatever the registry holds. Neither
// sees the link between them: the key the page builds from an
// `/api/status` entry must find the registered view, for every metric in
// `generated/metrics.json`, or the page silently shows core's fallback card
// (a raw first sample, no detail) and still looks plausible. This test opens
// a real target page for a target with every declared metric measured and
// checks each card shows its own view's headline, not the fallback's, and
// that the perf and headers details appear under the chart when chosen.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricStatus, SeriesResponse, TargetStatus } from "./api";
import { renderApp } from "./app";
import declaredMetrics from "./generated/metrics.json";
import { fallbackCard } from "./lib/metric-card";
import { METRIC_VIEWS } from "./panels/registry";

const NOW = Date.parse("2026-09-24T12:00:00Z");

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// One measured probe's declared samples and values for each declared
/// metric, keyed "<plugin>/<metric>", chosen per the Task 7 table so every
/// view has what it reads. A metric added to `metrics.json` without a row
/// here fails the test, so the trace always covers every declared metric.
const MEASURED: Record<string, Pick<MetricStatus, "declared_samples" | "samples" | "last_latency_ms">> = {
  // Both the view and the fallback read the latency through formatValue
  // ("172 ms"); only the view adds how long it has been up.
  "web-vitals/uptime": { declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }], samples: { latency_ms: 172.4 }, last_latency_ms: 172.4 },
  "web-vitals/tls": { declared_samples: [{ name: "days_remaining", unit: "days", label: "Certificate expires in" }], samples: { days_remaining: 32.7 }, last_latency_ms: null },
  "web-vitals/perf": {
    declared_samples: [{ name: "ttfb_ms", unit: "ms", label: "First byte" }, { name: "dns_ms", unit: "ms", label: "DNS" }, { name: "connect_ms", unit: "ms", label: "Connect" }, { name: "tls_ms", unit: "ms", label: "TLS" }, { name: "transfer_ms", unit: "ms", label: "Transfer" }, { name: "total_ms", unit: "ms", label: "Total" }, { name: "bytes", unit: "bytes", label: "Page size" }, { name: "redirects", unit: "count", label: "Redirects" }],
    samples: { ttfb_ms: 65, dns_ms: 12, connect_ms: 20, tls_ms: 30, transfer_ms: 105, total_ms: 232, bytes: 512, redirects: 0 },
    last_latency_ms: 232,
  },
  "web-vitals/headers": {
    declared_samples: [{ name: "hsts", unit: "check", label: "Strict-Transport-Security" }, { name: "csp", unit: "check", label: "Content-Security-Policy" }, { name: "nosniff", unit: "check", label: "X-Content-Type-Options" }, { name: "referrer_policy", unit: "check", label: "Referrer-Policy" }, { name: "frame_options", unit: "check", label: "X-Frame-Options" }, { name: "secure_cookies", unit: "check", label: "Secure cookies" }, { name: "score", unit: "percent", label: "Score" }],
    samples: { hsts: 0, csp: 1, nosniff: 1, referrer_policy: 1, frame_options: 1, secure_cookies: 1, score: 83 },
    last_latency_ms: 150,
  },
  "web-vitals/dns": {
    declared_samples: [{ name: "resolve_ms", unit: "ms", label: "Lookup time" }, { name: "ttl_s", unit: "seconds", label: "TTL" }, { name: "address_count", unit: "count", label: "Addresses" }],
    samples: { resolve_ms: 28, ttl_s: 10, address_count: 4 },
    last_latency_ms: 28,
  },
  "web-vitals/content": { declared_samples: [{ name: "matched", unit: "check", label: "Content check" }, { name: "bytes", unit: "bytes", label: "Page size" }], samples: { matched: 1, bytes: 5120 }, last_latency_ms: null },
  "web-vitals/domain_expiry": {
    declared_samples: [{ name: "days_remaining", unit: "days", label: "Domain expires in" }],
    samples: { days_remaining: 200 },
    last_latency_ms: null,
  },
  "network/port": { declared_samples: [{ name: "connect_ms", unit: "ms", label: "Connect time" }], samples: { connect_ms: 12 }, last_latency_ms: 12 },
  "network/ping": {
    declared_samples: [{ name: "rtt_ms", unit: "ms", label: "Round trip" }, { name: "rtt_max_ms", unit: "ms", label: "Slowest round trip" }, { name: "loss_pct", unit: "percent", label: "Packet loss" }],
    samples: { rtt_ms: 18, rtt_max_ms: 25, loss_pct: 0 },
    last_latency_ms: 18,
  },
  "heartbeat/checkin": {
    declared_samples: [{ name: "since_checkin_seconds", unit: "seconds", label: "Since last check-in" }, { name: "period_seconds", unit: "seconds", label: "Expected every" }],
    samples: { since_checkin_seconds: 10800, period_seconds: 86400 },
    last_latency_ms: null,
  },
  "host/exporter": { declared_samples: [{ name: "scrape_ms", unit: "ms", label: "Scrape time" }, { name: "series", unit: "count", label: "Series" }], samples: { scrape_ms: 40.3, series: 1204 }, last_latency_ms: 40 },
  "host/cpu": { declared_samples: [{ name: "cpu_pct", unit: "percent", label: "CPU busy" }], samples: { cpu_pct: 43.2 }, last_latency_ms: null },
  "host/memory": {
    declared_samples: [{ name: "used_pct", unit: "percent", label: "Memory used" }, { name: "available_bytes", unit: "bytes", label: "Memory available" }],
    samples: { used_pct: 71.4, available_bytes: 1288490189 },
    last_latency_ms: null,
  },
  "host/disk_space": {
    declared_samples: [{ name: "used_pct", unit: "percent", label: "Disk used" }, { name: "free_bytes", unit: "bytes", label: "Disk free" }, { name: "hours_to_full", unit: "hours", label: "Full in" }],
    samples: { used_pct: 82.1, free_bytes: 9663676416, hours_to_full: 3.67 },
    last_latency_ms: null,
  },
  "host/disk_io": { declared_samples: [{ name: "busy_pct", unit: "percent", label: "Disk busy" }], samples: { busy_pct: 12.3 }, last_latency_ms: null },
  "host/service": { declared_samples: [{ name: "running", unit: "count", label: "Running" }, { name: "expected", unit: "count", label: "Expected" }], samples: { running: 3, expected: 3 }, last_latency_ms: null },
  "host/traffic": {
    declared_samples: [{ name: "requests_per_s", unit: "per_second", label: "Requests" }, { name: "error_pct", unit: "percent", label: "Errors" }],
    samples: { requests_per_s: 12.2, error_pct: 0.4 },
    last_latency_ms: null,
  },
};

/// "<plugin>/<metric>", the key the registry and the target page use.
function keyOf(m: { plugin: string; metric: string }): string {
  return `${m.plugin}/${m.metric}`;
}

/// A measured, up `MetricStatus` for one declared metric, every field of
/// the generated type set.
function measured(d: { plugin: string; metric: string }): MetricStatus {
  const row = MEASURED[keyOf(d)];
  if (!row) throw new Error(`no measured sample row for declared metric ${keyOf(d)}`);
  return {
    plugin: d.plugin,
    metric: d.metric,
    state: "up",
    since: ago(21 * 60),
    last_probe_at: ago(8),
    last_outcome: "up",
    last_reason: null,
    beacon_fault_since: null,
    ...row,
  };
}

/// The target "shop" with one measured entry per metric in `metrics.json`,
/// in its order.
function shop(): TargetStatus {
  return {
    metrics: declaredMetrics.map(measured),
    name: "shop",
    address: "https://shop.example.com",
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

const SERIES: SeriesResponse = {
  range: "24h",
  bucket_secs: 300,
  points: [
    { at: ago(600), min: 60, avg: 65, max: 70, count: 10 },
    { at: ago(300), min: 61, avg: 66, max: 71, count: 10 },
  ],
};

/// A fake BEACON API behind a stubbed global `fetch`, answering every path
/// the target page calls with the real API's JSON shape.
function fakeApi(target: TargetStatus): void {
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    if (path === "/api/status") return Promise.resolve(json([target]));
    if (path === "/api/uptime" || path === "/api/plugins" || path === "/api/silences") return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/(signals|analysts|history)$/.test(path)) return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) return Promise.resolve(json(SERIES));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
}

/// Let every pending fetch settle and the app render, without moving the
/// clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// The target page's card for `key` ("web-vitals/perf"), found by its metric key.
function cardNamed(key: string): HTMLButtonElement {
  const found = Array.from(document.querySelectorAll<HTMLButtonElement>("main button.metric-card")).find(
    (c) => c.dataset.metricKey === key,
  );
  if (!found) throw new Error(`no metric card for ${key}`);
  return found;
}

/// The detail box under the big chart, asserting it sits after the chart.
function detailUnderChart(): HTMLElement {
  const chartBox = document.querySelector<HTMLElement>("main .chart-card .chart-box");
  const detail = document.querySelector<HTMLElement>("main .chart-card .detail-box");
  if (!chartBox || !detail) throw new Error("no chart or detail box on the target page");
  expect(chartBox.compareDocumentPosition(detail) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  return detail;
}

let root: HTMLElement;
let teardown: (() => void) | undefined;

beforeEach(async () => {
  window.location.hash = "#/targets/shop";
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  // Recorded, not applied: happy-dom dispatches a hashchange for it, which a
  // browser never does.
  vi.spyOn(window.history, "replaceState").mockImplementation(() => {});
  localStorage.clear();
  root = document.createElement("div");
  root.id = "app";
  document.body.appendChild(root);
});

afterEach(() => {
  teardown?.();
  teardown = undefined;
  root.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("the registered plugin views", () => {
  it("reach the target page's cards and detail through the real registry", async () => {
    expect(declaredMetrics.length).toBeGreaterThan(0);
    const target = shop();
    fakeApi(target);
    teardown = renderApp(root);
    await flush();

    // One card per declared metric, each with its registered view's
    // headline and sub, which together are never the fallback's. (A view
    // and the fallback format a sample with one formatValue, so a headline
    // alone may match: uptime's "172 ms".)
    expect(document.querySelectorAll("main button.metric-card").length).toBe(declaredMetrics.length);
    for (const entry of target.metrics) {
      const key = keyOf(entry);
      const view = METRIC_VIEWS[key];
      expect(view, `a registered view for ${key}`).toBeDefined();
      const expected = view().card(entry);
      expect(expected, key).not.toEqual(fallbackCard(entry));
      expect(cardNamed(key).querySelector(".metric-card-headline")?.textContent, key).toBe(expected.headline);
      expect(cardNamed(key).querySelector(".metric-card-sub")?.textContent, key).toBe(expected.sub ?? "");
    }

    // perf's detail is its phase bar, under the chart.
    cardNamed("web-vitals/perf").click();
    await flush();
    expect(cardNamed("web-vitals/perf").getAttribute("aria-pressed")).toBe("true");
    expect(detailUnderChart().querySelector(".phase-bar")).not.toBeNull();

    // headers' detail lists exactly its failing checks, under the chart.
    cardNamed("web-vitals/headers").click();
    await flush();
    expect(cardNamed("web-vitals/headers").getAttribute("aria-pressed")).toBe("true");
    const detail = detailUnderChart();
    expect(detail.querySelector(".phase-bar")).toBeNull();
    const failing = Array.from(detail.querySelectorAll(".failing-checks li")).map((li) => li.textContent);
    expect(failing).toEqual(["Strict-Transport-Security"]);
  });
});
