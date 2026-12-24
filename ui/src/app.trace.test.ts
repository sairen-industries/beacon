// @vitest-environment happy-dom
// Trace: the one status poll app.ts owns reaches both the sidebar and the
// target page's metric cards.
//
// Rationale: each task's own tests check the poller, the sidebar and the
// target page apart, often with the page's poll driven directly. This test
// is the link none of them can see: one `/api/status` answer, fetched by the
// real `api.status` client through the poller `renderApp` creates, must move
// the sidebar's icon (never its order, which is by name) and the topbar's
// worst state *and* the open target page's card (headline
// through the real web-vitals view in the registry, icon and highlight) on a
// plain timer tick, with no navigation and no second fetch of its own.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricStatus, SampleView, SeriesResponse, TargetStatus } from "./api";
import { renderApp } from "./app";

const NOW = Date.parse("2026-09-24T12:00:00Z");

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

const PERF_SAMPLES: SampleView[] = [{ name: "ttfb_ms", unit: "ms", label: "First byte" }, { name: "dns_ms", unit: "ms", label: "DNS" }, { name: "connect_ms", unit: "ms", label: "Connect" }, { name: "tls_ms", unit: "ms", label: "TLS" }, { name: "transfer_ms", unit: "ms", label: "Transfer" }, { name: "total_ms", unit: "ms", label: "Total" }, { name: "bytes", unit: "bytes", label: "Page size" }, { name: "redirects", unit: "count", label: "Redirects" }];

/// web-vitals/perf in `state`, with a TTFB of `ttfb` ms.
function perf(state: "up" | "degraded", ttfb: number): MetricStatus {
  return {
    plugin: "web-vitals",
    metric: "perf",
    state,
    since: ago(state === "up" ? 21 * 60 : 180),
    last_probe_at: ago(8),
    last_outcome: state,
    last_latency_ms: ttfb + 100,
    samples: { ttfb_ms: ttfb, dns_ms: 5, connect_ms: 10, tls_ms: 20, transfer_ms: 30, total_ms: ttfb + 65, bytes: 512, redirects: 0 },
    last_reason: state === "up" ? null : "slow first byte",
    beacon_fault_since: null,
    declared_samples: PERF_SAMPLES,
  };
}

/// A target named `name` with the one metric `m`.
function target(name: string, m: MetricStatus): TargetStatus {
  return {
    metrics: [m],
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

const SERIES: SeriesResponse = {
  range: "24h",
  bucket_secs: 300,
  points: [
    { at: ago(600), min: 60, avg: 65, max: 70, count: 10 },
    { at: ago(300), min: 61, avg: 66, max: 71, count: 10 },
  ],
};

/// A fake BEACON API behind a stubbed global `fetch`: `/api/status` answers
/// with `answers[n]` on its nth call (the last one repeats); every other
/// path the target page calls answers with the real API's JSON shape.
/// Records every path fetched.
function fakeApi(answers: TargetStatus[][]) {
  const paths: string[] = [];
  let statusCalls = 0;
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string): Promise<Response> => {
    const url = new URL(input, "http://beacon.test");
    const path = url.pathname;
    paths.push(path);
    if (path === "/api/status") {
      const body = answers[Math.min(statusCalls, answers.length - 1)];
      statusCalls += 1;
      return Promise.resolve(json(body));
    }
    if (path === "/api/uptime" || path === "/api/plugins" || path === "/api/silences") return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/(signals|analysts|history)$/.test(path)) return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) return Promise.resolve(json(SERIES));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return { statusFetches: () => paths.filter((p) => p === "/api/status").length };
}

/// Let every pending fetch settle and the app render, without moving the
/// clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// Each sidebar target as [name, icon label], top to bottom.
function sidebarRows(): [string, string | null][] {
  return Array.from(document.querySelectorAll<HTMLAnchorElement>("aside.sidebar a.sidebar-target")).map((a) => [
    a.querySelector(".sidebar-target-name")?.textContent ?? "",
    a.querySelector(".status-icon")?.getAttribute("aria-label") ?? null,
  ]);
}

/// The target page's web-vitals / perf card.
function perfCard(): HTMLButtonElement {
  const found = Array.from(document.querySelectorAll<HTMLButtonElement>("main button.metric-card")).find(
    (c) => c.dataset.metricKey === "web-vitals/perf",
  );
  if (!found) throw new Error("no metric card for web-vitals / perf");
  return found;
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

describe("the shared status poll", () => {
  it("reaches the sidebar and the open target page's cards on the same tick", async () => {
    // "alpha" sorts before "shop" by name, and stays there when shop is worse.
    const alpha = target("alpha", perf("up", 40));
    const api = fakeApi([
      [alpha, target("shop", perf("up", 65))],
      [alpha, target("shop", perf("degraded", 1800))],
    ]);
    teardown = renderApp(root);
    await flush();

    // Tick 1: shop is up.
    expect(sidebarRows()).toEqual([
      ["alpha", "up"],
      ["shop", "up"],
    ]);
    expect(perfCard().querySelector(".metric-card-headline")?.textContent).toBe("TTFB 65 ms");
    expect(perfCard().querySelector(".status-icon")?.getAttribute("aria-label")).toBe("up");
    expect(Array.from(perfCard().classList).some((c) => c.startsWith("card-highlight"))).toBe(false);
    expect(api.statusFetches()).toBe(1);

    // Tick 2, from the timer alone: shop's perf is degraded.
    await vi.advanceTimersByTimeAsync(5_000);

    expect(window.location.hash).toBe("#/targets/shop");
    // The sidebar is by name: a state change never moves a target.
    expect(sidebarRows()).toEqual([
      ["alpha", "up"],
      ["shop", "degraded"],
    ]);
    expect(document.querySelector(".topbar-state .status-icon")?.getAttribute("aria-label")).toBe("degraded");
    expect(perfCard().querySelector(".metric-card-headline")?.textContent).toBe("TTFB 1.8 s");
    expect(perfCard().querySelector(".status-icon")?.getAttribute("aria-label")).toBe("degraded");
    expect(perfCard().classList.contains("card-highlight-degraded")).toBe(true);
    // One poll feeds both: the page never fetched status on its own.
    expect(api.statusFetches()).toBe(2);
  });
});
