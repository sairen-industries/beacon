// @vitest-environment happy-dom
// Trace: a down website's page does not draw a green tick on the checks that
// could not measure.
//
// Rationale: when a site stops answering, `/api/status` lists its uptime
// down and its perf and headers checks skipped ("no response: connection
// timed out") with their confirmed state still up, which is right for
// alerting. Each card's icon came from `statusKind`, so a skipped check wore
// a green tick beside the words "no response". This opens the page as the
// app does, with the real web-vitals views, and reads the icons a person
// sees: grey and labelled for the skipped checks, red for the down one, and
// the confirmed state still in the text.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricStatus, TargetStatus } from "./api";
import { renderApp } from "./app";

const NOW = Date.parse("2026-09-27T12:00:00Z");

function metric(name: string, rest: Partial<MetricStatus>): MetricStatus {
  return {
    plugin: "web-vitals",
    metric: name,
    state: "up",
    since: new Date(NOW - 3600_000).toISOString(),
    last_probe_at: new Date(NOW - 4000).toISOString(),
    last_outcome: "skipped",
    last_reason: "no response: connection timed out",
    beacon_fault_since: null,
    declared_samples: [],
    samples: {},
    last_latency_ms: null,
    ...rest,
  };
}

const SITE: TargetStatus = {
  metrics: [
    metric("uptime", { state: "down", last_outcome: "down", last_reason: "connection timed out" }),
    metric("perf", {}),
    metric("headers", {}),
  ],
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

let root: HTMLElement;
let teardown: (() => void) | null = null;

function fakeApi(): void {
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", (input: string): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    if (path === "/api/status") return Promise.resolve(json([SITE]));
    if (path === "/api/plugins" || path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/(signals|analysts|history)$/.test(path)) return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path))
      return Promise.resolve(json({ range: "24h", bucket_secs: 300, points: [] }));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
}

beforeEach(async () => {
  vi.spyOn(window.history, "replaceState").mockImplementation(() => {});
  localStorage.clear();
  window.location.hash = "#/targets/shop";
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  root = document.createElement("div");
  document.body.appendChild(root);
});

afterEach(() => {
  teardown?.();
  teardown = null;
  root.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

/// The icon on the card for `key` ("web-vitals / perf").
function iconOf(key: string): Element {
  const metricKey = key.replace(" / ", "/");
  const card = Array.from(document.querySelectorAll<HTMLElement>("main button.metric-card")).find(
    (c) => c.dataset.metricKey === metricKey,
  );
  expect(card, `a card for ${key}`).toBeDefined();
  return card!.querySelector(".status-icon")!;
}

describe("a down website's page", () => {
  it("draws grey, labelled icons on the checks that could not measure, and keeps the confirmed state in the text", async () => {
    fakeApi();
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);

    for (const key of ["web-vitals / perf", "web-vitals / headers"]) {
      const icon = iconOf(key);
      expect(icon.className, key).toContain("status-unmeasured");
      expect(icon.getAttribute("aria-label"), key).toMatch(/^latest probe could not measure/);
    }
    expect(iconOf("web-vitals / uptime").className).toContain("status-down");
    expect(document.querySelectorAll("main button.metric-card .status-up")).toHaveLength(0);

    const perf = Array.from(document.querySelectorAll<HTMLElement>("main button.metric-card")).find(
      (c) => c.dataset.metricKey === "web-vitals/perf",
    )!;
    expect(perf.textContent).toContain("last confirmed: up");
  });
});
