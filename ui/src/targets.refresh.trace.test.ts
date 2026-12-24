// @vitest-environment happy-dom
// Trace: a target's page follows its new probes, without polling a long
// series.
//
// Rationale: the page's cards repaint on every 5 s poll, but the chart and
// the history were read once, when a metric was selected. A new target's
// page therefore kept saying "no samples in this range" and "No probes
// recorded yet" after its first probe landed, while its card updated. This
// drives the real app with fake timers and a fake `fetch`: the first probe
// lands and both fill in; then each new probe re-reads only the history's
// first page, and the chart is read again only when a bucket's width has
// passed, so a long series is never fetched every few seconds. A failed
// refresh leaves what is on screen.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HistoryEntry, MetricStatus, SeriesResponse, TargetStatus } from "./api";
import { renderApp } from "./app";

const NOW = Date.parse("2026-09-27T12:00:00Z");
const TICK = 5000;

const iso = (offsetMs: number): string => new Date(NOW + offsetMs).toISOString();

/// Whether a probe records the charted sample at all (a check that never
/// does leaves the chart empty on every range).
let recordSample = true;

function metric(probeAt: string | null): MetricStatus {
  return {
    plugin: "web-vitals",
    metric: "uptime",
    state: probeAt === null ? "unknown" : "up",
    since: probeAt,
    last_probe_at: probeAt,
    last_outcome: probeAt === null ? null : "up",
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }],
    samples: probeAt === null || !recordSample ? {} : { latency_ms: 120 },
    last_latency_ms: probeAt === null ? null : 120,
  };
}

function shop(probeAt: string | null): TargetStatus {
  return {
    metrics: [metric(probeAt)],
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

function historyRow(offsetMs: number): HistoryEntry {
  return { at: iso(offsetMs), outcome: "up", status: 200, reason: null, latency_ms: 120, samples: { latency_ms: 120 } };
}

let status: TargetStatus;
let series: SeriesResponse;
let history: HistoryEntry[];
let historyFails = false;
/// When set, answers the nth `/series` call (1-based) instead of `series`.
let seriesAnswer: ((n: number) => Promise<Response>) | null = null;
let calls: { path: string; query: URLSearchParams }[];
let root: HTMLElement;
let teardown: (() => void) | null = null;

const seriesCalls = (): number => calls.filter((c) => c.path === "/api/targets/shop/series").length;
const historyCalls = (): typeof calls => calls.filter((c) => c.path === "/api/targets/shop/history");

function fakeApi(): void {
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", (input: string): Promise<Response> => {
    const url = new URL(input, "http://beacon.test");
    calls.push({ path: url.pathname, query: url.searchParams });
    switch (url.pathname) {
      case "/api/status":
        return Promise.resolve(json([status]));
      case "/api/targets/shop/series":
        return seriesAnswer ? seriesAnswer(seriesCalls()) : Promise.resolve(json(series));
      case "/api/targets/shop/history":
        return historyFails
          ? Promise.resolve(new Response("boom", { status: 500 }))
          : Promise.resolve(json(history));
      case "/api/targets/shop/uptime":
        return Promise.resolve(json({ windows: {} }));
      case "/api/plugins":
      case "/api/uptime":
      case "/api/silences":
      case "/api/targets/shop/signals":
      case "/api/targets/shop/analysts":
        return Promise.resolve(json([]));
      default:
        return Promise.resolve(new Response("not found", { status: 404 }));
    }
  });
}

/// One poll tick in which a new probe landed.
async function probeLands(n: number): Promise<void> {
  const at = iso(n * TICK);
  status = shop(at);
  history = [historyRow(n * TICK), ...history];
  await vi.advanceTimersByTimeAsync(TICK);
}

beforeEach(async () => {
  vi.spyOn(window.history, "replaceState").mockImplementation(() => {});
  localStorage.clear();
  window.location.hash = "#/targets/shop";
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  status = shop(null);
  series = { range: "24h", bucket_secs: 300, points: [] };
  history = [];
  historyFails = false;
  seriesAnswer = null;
  recordSample = true;
  calls = [];
  fakeApi();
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

describe("a target's page after its first probe", () => {
  it("fills the chart and the history, then re-reads only the history's first page, and the chart once a bucket has passed", async () => {
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);
    expect(document.querySelector(".chart-box")?.textContent).toContain("no samples in this range");
    expect(document.querySelector("main table.target-table")).toBeNull();
    expect(document.body.textContent).toContain("No probes recorded yet");
    expect(seriesCalls()).toBe(1);
    expect(historyCalls()).toHaveLength(1);

    // The first probe lands: the chart has a point and History a row.
    series = { range: "24h", bucket_secs: 300, points: [{ at: iso(TICK), min: 120, avg: 120, max: 120, count: 1 }] };
    await probeLands(1);
    expect(document.querySelector("main table.target-table")).not.toBeNull();
    expect(document.querySelectorAll("main table.target-table tbody tr")).toHaveLength(1);
    expect(document.querySelector(".chart-box svg")).not.toBeNull();
    expect(seriesCalls()).toBe(2);
    expect(historyCalls()).toHaveLength(2);

    // Ten more probes: the history is read each time, the chart is not.
    for (let n = 2; n <= 11; n++) await probeLands(n);
    expect(historyCalls()).toHaveLength(12);
    for (const c of historyCalls().slice(1)) expect(c.query.has("before"), "first page only").toBe(false);
    // The eleven identical probes are one run; open it, and a twelfth probe
    // joins it without closing it.
    const toggle = (): HTMLButtonElement => document.querySelector<HTMLButtonElement>("main button.history-run-toggle")!;
    expect(toggle().textContent).toMatch(/^×11 /);
    toggle().click();
    expect(document.querySelectorAll("main table.target-table tbody tr")).toHaveLength(12);
    await probeLands(12);
    expect(toggle().textContent).toMatch(/^×12 /);
    expect(toggle().getAttribute("aria-expanded")).toBe("true");
    expect(document.querySelectorAll("main table.target-table tbody tr")).toHaveLength(13);
    expect(historyCalls()).toHaveLength(13);
    expect(seriesCalls()).toBe(2);

    // Not until a bucket's width (300 s) has passed since the chart was read.
    for (let n = 13; n <= 60; n++) await probeLands(n);
    expect(seriesCalls()).toBe(2);
    await probeLands(61);
    expect(seriesCalls()).toBe(3);
  });

  it("keeps the rows on screen and shows no banner when a refresh fails", async () => {
    history = [historyRow(TICK)];
    status = shop(iso(TICK));
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);
    expect(document.querySelectorAll("main table.target-table tbody tr")).toHaveLength(1);

    historyFails = true;
    await probeLands(2);
    expect(historyCalls().length).toBeGreaterThan(1);
    expect(document.querySelectorAll("main table.target-table tbody tr")).toHaveLength(1);
    const shown = Array.from(document.querySelectorAll<HTMLElement>("main .banner")).filter((b) => !b.hidden);
    expect(shown.map((b) => b.textContent)).toEqual([]);
  });
});

const asJson = (body: unknown, status = 200): Response =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const POINT = { at: iso(TICK), min: 120, avg: 120, max: 120, count: 1 };
const chartBanner = (): HTMLElement | undefined =>
  Array.from(document.querySelectorAll<HTMLElement>("main .banner")).find(
    (b) => !b.hidden && (b.textContent ?? "").includes("Could not load chart"),
  );

describe("a target's page keeps focus through a refresh", () => {
  it("keeps the keyboard on a run's toggle when a new probe joins the run", async () => {
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);
    for (let n = 1; n <= 3; n++) await probeLands(n);
    const toggle = document.querySelector<HTMLButtonElement>("main button.history-run-toggle")!;
    expect(toggle.textContent).toMatch(/^×3 /);
    toggle.focus();
    expect(document.activeElement).toBe(toggle);

    await probeLands(4);
    const after = document.querySelector<HTMLButtonElement>("main button.history-run-toggle")!;
    expect(after.textContent).toMatch(/^×4 /);
    expect(document.activeElement).toBe(after);
  });
});

describe("a target's chart refresh and its first load", () => {
  it("a slow first load answering after a refresh does not overwrite the newer series", async () => {
    let release: (r: Response) => void = () => {};
    seriesAnswer = (n) =>
      n === 1
        ? new Promise<Response>((resolve) => (release = resolve))
        : Promise.resolve(
            asJson({ range: "24h", bucket_secs: 300, points: [POINT] }),
          );
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);
    await probeLands(1);
    expect(document.querySelector(".chart-box svg")).not.toBeNull();

    release(asJson({ range: "24h", bucket_secs: 300, points: [] }));
    await vi.advanceTimersByTimeAsync(0);
    expect(document.querySelector(".chart-box svg")).not.toBeNull();
    expect(document.querySelector(".chart-box")?.textContent).not.toContain("no samples in this range");
  });

  it("a slow first load failing after a refresh puts no banner over the good chart", async () => {
    let release: (r: Response) => void = () => {};
    seriesAnswer = (n) =>
      n === 1
        ? new Promise<Response>((resolve) => (release = resolve))
        : Promise.resolve(
            asJson({ range: "24h", bucket_secs: 300, points: [POINT] }),
          );
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);
    await probeLands(1);
    release(new Response("boom", { status: 500 }));
    await vi.advanceTimersByTimeAsync(0);
    expect(document.querySelector(".chart-box svg")).not.toBeNull();
    expect(chartBanner()).toBeUndefined();
  });

  it("a refresh that succeeds clears the banner a failed first load left", async () => {
    seriesAnswer = (n) =>
      Promise.resolve(
        n === 1
          ? new Response("boom", { status: 500 })
          : asJson({ range: "24h", bucket_secs: 300, points: [POINT] }),
      );
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);
    expect(chartBanner()).toBeDefined();
    await probeLands(1);
    expect(document.querySelector(".chart-box svg")).not.toBeNull();
    expect(chartBanner()).toBeUndefined();
  });

  it("an empty chart for a sample no probe records is read once a bucket, not on every probe", async () => {
    recordSample = false;
    series = { range: "30d", bucket_secs: 14400, points: [] };
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);
    const thirtyDays = Array.from(document.querySelectorAll<HTMLButtonElement>("main .range-buttons button")).find(
      (b) => b.textContent === "30 d",
    )!;
    thirtyDays.click();
    await vi.advanceTimersByTimeAsync(0);
    const afterFirst = seriesCalls();

    // A probe every 10 s for two minutes.
    for (let n = 1; n <= 12; n++) {
      status = shop(iso(n * 2 * TICK));
      await vi.advanceTimersByTimeAsync(2 * TICK);
    }
    expect(seriesCalls() - afterFirst).toBeLessThanOrEqual(1);
  });
});
