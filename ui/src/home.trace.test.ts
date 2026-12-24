// @vitest-environment happy-dom
// Trace: the API reaches every home section.
//
// Rationale: home.test.ts checks each section of the home page on its own,
// and the Rust traces check that probes reach `/api/incidents`,
// `/api/timeline` and `/api/signals`. This test is the link between them:
// one mount of the real app (`renderApp`, the shared status poll, the real
// `api.ts` client) against a stubbed `fetch` answering with the generated
// API shapes must fill the summary, a problem card with its sparkline, the
// timeline's down band, the ongoing incident and the signal, asserted
// through the DOM only, and must ask each endpoint for the range or limit
// its section shows.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  IncidentView,
  MetricStatus,
  SeriesResponse,
  SignalEntry,
  TargetStatus,
  TimelineResponse,
} from "./api";
import { renderApp } from "./app";

const NOW = Date.parse("2026-09-24T12:00:00Z");

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// web-vitals/uptime, up for a day or down for the last 15 minutes.
function uptime(state: "up" | "down"): MetricStatus {
  return {
    plugin: "web-vitals",
    metric: "uptime",
    state,
    since: ago(state === "up" ? 86_400 : 900),
    last_probe_at: ago(8),
    last_outcome: state,
    last_latency_ms: state === "up" ? 172 : null,
    samples: {},
    last_reason: state === "up" ? null : "connection refused",
    beacon_fault_since: null,
    declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }],
  };
}

/// A target named `name` whose one metric is uptime in `state`.
function target(name: string, state: "up" | "down"): TargetStatus {
  return {
    metrics: [uptime(state)],
    name,
    address: `https://${name}.example.com`,
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

/// shop is down, blog is up.
const STATUS: TargetStatus[] = [target("blog", "up"), target("shop", "down")];

/// shop's ongoing outage.
const INCIDENTS: IncidentView[] = [
  {
    kind: "incident",
    target: "shop",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: ago(900),
    ended_at: null,
    worst: "down",
    reason: "connection refused",
    cause: null,
  },
];

/// The last 24 h: blog up throughout, shop up then down for 15 minutes.
const TIMELINE: TimelineResponse = {
  range: "24h",
  from: ago(86_400),
  to: ago(0),
  targets: [
    {
      name: "blog",
      metrics: [
        { plugin: "web-vitals", metric: "uptime", segments: [{ from: ago(86_400), to: ago(0), state: "up" }], faults: [], incidents: [] },
      ],
    },
    {
      name: "shop",
      metrics: [
        {
          plugin: "web-vitals",
          metric: "uptime",
          segments: [
            { from: ago(86_400), to: ago(900), state: "up" },
            { from: ago(900), to: ago(0), state: "down" },
          ],
          faults: [],
          incidents: [{ started_at: ago(900), cause: null }],
        },
      ],
    },
  ],
};

/// One analyst signal about blog.
const SIGNALS: SignalEntry[] = [
  {
    target: "blog",
    first_at: ago(1_200),
    last_at: ago(600),
    count: 2,
    plugin: "web-vitals",
    analyst: "latency-drift",
    severity: "warning",
    summary: "Latency has been rising for an hour",
    detail: null,
  },
];

/// Two buckets, so the sparkline has a line to draw.
const SERIES: SeriesResponse = {
  range: "24h",
  bucket_secs: 300,
  points: [
    { at: ago(7_200), min: 60, avg: 65, max: 70, count: 10 },
    { at: ago(3_600), min: 80, avg: 95, max: 120, count: 10 },
  ],
};

/// A fake BEACON API behind a stubbed global `fetch`, answering every path
/// the home page calls with the fixtures above and no silences. Records
/// every GET as path plus query.
function fakeApi() {
  const urls: string[] = [];
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const url = new URL(input, "http://beacon.test");
    const path = url.pathname;
    if ((init?.method ?? "GET") === "GET") urls.push(path + url.search);
    if (path === "/api/status") return Promise.resolve(json(STATUS));
    if (path === "/api/silences") return Promise.resolve(json([]));
    if (path === "/api/incidents") return Promise.resolve(json(INCIDENTS));
    if (path === "/api/timeline") return Promise.resolve(json(TIMELINE));
    if (path === "/api/signals") return Promise.resolve(json(SIGNALS));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) return Promise.resolve(json(SERIES));
    if (path === "/api/uptime" || path === "/api/plugins") return Promise.resolve(json([]));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return { urls };
}

/// Let every pending fetch settle and the screen render, without moving
/// the clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// The home section with class `name`.
function section(name: string): HTMLElement {
  const el = document.querySelector<HTMLElement>(`#screen section.${name}`);
  if (el === null) throw new Error(`no ${name} section`);
  return el;
}

/// The count on the summary tile for `kind`.
function tileCount(kind: string): string | null {
  return section("summary").querySelector(`.summary-${kind} .summary-count`)?.textContent ?? null;
}

let root: HTMLElement;
let teardown: (() => void) | undefined;

beforeEach(async () => {
  window.location.hash = "#/";
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  localStorage.clear();
  root = document.createElement("div");
  root.id = "app";
  document.body.appendChild(root);
});

afterEach(() => {
  teardown?.();
  teardown = undefined;
  root.remove();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("the API", () => {
  it("reaches every home section", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    // The summary: one down, one up, of two.
    expect(section("summary").hidden).toBe(false);
    expect(tileCount("total")).toBe("2");
    expect(tileCount("down")).toBe("1");
    expect(tileCount("up")).toBe("1");

    // One problem card, for shop, with a sparkline.
    const cards = Array.from(section("problems").querySelectorAll<HTMLAnchorElement>("a.problem-card"));
    expect(cards.map((c) => c.querySelector(".problem-name")?.textContent)).toEqual(["shop"]);
    expect(cards[0].querySelector("svg.sparkline polyline")).not.toBeNull();

    // shop's timeline bar has a down band; blog's has none.
    const rows = Array.from(section("timeline").querySelectorAll<HTMLElement>(".timeline-row"));
    const bar = (name: string): Element | null | undefined =>
      rows.find((r) => r.querySelector(".timeline-name")?.textContent === name)?.querySelector(".timeline-bar");
    // Each bar must exist first: a missing row would make `?.` yield
    // undefined, which `not.toBeNull()` and `toBeNull()` cannot tell apart
    // from the band being there or not.
    const shopBar = bar("shop");
    const blogBar = bar("blog");
    expect(shopBar).toBeInstanceOf(Element);
    expect(blogBar).toBeInstanceOf(Element);
    expect(shopBar?.querySelector(".band-down")).not.toBeNull();
    expect(blogBar?.querySelector(".band-down")).toBeNull();

    // One ongoing incident row naming shop.
    const incidents = Array.from(section("incidents").querySelectorAll<HTMLElement>("li.incident-row"));
    expect(incidents).toHaveLength(1);
    expect(incidents[0].classList.contains("incident-ongoing")).toBe(true);
    expect(incidents[0].querySelector("a.incident-title")?.textContent).toContain("shop");

    // The signal's summary.
    const signals = Array.from(section("signals").querySelectorAll("li.signal-row .signal-summary"));
    expect(signals.map((s) => s.textContent)).toEqual(["Latency has been rising for an hour"]);

    // Each section asked for the range or limit it shows.
    expect(api.urls.filter((u) => u.startsWith("/api/incidents"))).toEqual(["/api/incidents?range=7d"]);
    expect(api.urls.filter((u) => u.startsWith("/api/timeline"))).toEqual(["/api/timeline?range=24h"]);
    expect(api.urls.filter((u) => u.startsWith("/api/signals"))).toEqual(["/api/signals?limit=20"]);
  });
});
