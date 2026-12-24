// @vitest-environment happy-dom
// Trace: the API reaches the Reports page.
//
// Rationale: reports.test.ts drives the Reports screen on its own, and the
// Rust trace checks that probes reach `/api/reports`. This test is the link
// between them: one mount of the real app (`renderApp`, the router, the
// sidebar, the shared status poll and the real `api.ts` client) at
// `#/reports`, against a stubbed `fetch` answering with the generated API
// shapes, must mark the sidebar's Reports link current, ask for the current
// local month, show each target's uptime and MTTR, and open the first
// target's per-metric rows, all asserted through the DOM only.
//
// The clock is pinned to 26 September 2026, 12:00 local, and the expected
// month bounds are built with `new Date(y, m, 1)` in the same zone, so the
// test reads the same in any time zone.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricStatus, ReportMetric, ReportResponse, TargetStatus } from "./api";
import { renderApp } from "./app";

/// 26 September 2026, 12:00 local.
const NOW = new Date(2026, 8, 26, 12, 0);

/// web-vitals/uptime, up for a day.
function uptime(): MetricStatus {
  return {
    plugin: "web-vitals",
    metric: "uptime",
    state: "up",
    since: new Date(NOW.getTime() - 86_400_000).toISOString(),
    last_probe_at: new Date(NOW.getTime() - 8_000).toISOString(),
    last_outcome: "up",
    last_latency_ms: 172,
    samples: {},
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }],
  };
}

/// A target named `name` whose one metric is uptime, up.
function target(name: string): TargetStatus {
  return {
    metrics: [uptime()],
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

const STATUS: TargetStatus[] = [target("shop"), target("blog")];

/// One metric's report line.
function metric(name: string, uptime_pct: number, mttr_secs: number | null): ReportMetric {
  return {
    plugin: "web-vitals",
    metric: name,
    uptime_pct,
    measured_secs: 2_246_400,
    down_secs: 1500,
    incidents: mttr_secs === null ? 0 : 2,
    down_incidents: mttr_secs === null ? 0 : 2,
    mttr_secs,
    longest_secs: mttr_secs,
  };
}

/// The report for `from`..`to`: shop with an outage over two metrics,
/// blog all clear.
function report(from: string, to: string): ReportResponse {
  return {
    from,
    to,
    targets: [
      {
        name: "shop",
        uptime_pct: 99.93,
        measured_secs: 2_246_400,
        down_secs: 1500,
        incidents: 3,
        down_incidents: 3,
        mttr_secs: 3900,
        longest_secs: 1500,
        metrics: [metric("uptime", 99.93, 3900), metric("content", 99.5, 45)],
      },
      {
        name: "blog",
        uptime_pct: 100,
        measured_secs: 2_246_400,
        down_secs: 0,
        incidents: 0,
        down_incidents: 0,
        mttr_secs: null,
        longest_secs: null,
        metrics: [{ ...metric("uptime", 100, null), down_secs: 0 }],
      },
    ],
  };
}

/// A fake BEACON API behind a stubbed global `fetch`, answering the status
/// poll and the reports request; while `down` is set every request fails
/// with a 500. Records every GET as path plus query.
function fakeApi() {
  const urls: string[] = [];
  const api = { urls, down: false };
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const url = new URL(input, "http://beacon.test");
    const path = url.pathname;
    if ((init?.method ?? "GET") === "GET") urls.push(path + url.search);
    if (api.down) return Promise.resolve(new Response("connection refused", { status: 500 }));
    if (path === "/api/status") return Promise.resolve(json(STATUS));
    if (path === "/api/reports") {
      const from = url.searchParams.get("from") ?? "";
      const to = url.searchParams.get("to") ?? "";
      return Promise.resolve(json(report(from, to)));
    }
    if (path === "/api/silences" || path === "/api/plugins") return Promise.resolve(json([]));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return api;
}

/// Let every pending fetch settle and the screen render, without moving
/// the clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// The disclosure button naming `name` in the report table.
function disclosure(name: string): HTMLButtonElement {
  const button = Array.from(document.querySelectorAll<HTMLButtonElement>("#screen button.disclosure")).find(
    (b) => b.textContent?.trim() === name,
  );
  expect(button, `a disclosure button for ${name}`).toBeDefined();
  return button!;
}

/// The text of every cell in `name`'s target row.
function targetCells(name: string): string[] {
  const row = disclosure(name).closest("tr");
  expect(row, `${name}'s button sits in a table row`).not.toBeNull();
  return Array.from(row!.cells).map((c) => c.textContent?.trim() ?? "");
}

let root: HTMLElement;
let teardown: (() => void) | undefined;

beforeEach(async () => {
  window.location.hash = "#/reports";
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

describe("a Reports page opened while BEACON is not answering (trace)", () => {
  it("the_report_is_read_again_once_beacon_answers", async () => {
    const api = fakeApi();
    api.down = true;
    teardown = renderApp(root);
    await flush();
    const failed = Array.from(document.querySelectorAll<HTMLElement>("#screen .banner")).filter((b) => !b.hidden);
    expect(failed.map((b) => b.textContent)).toEqual(["Could not load the report: connection refused. Retry"]);

    api.down = false;
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(Array.from(document.querySelectorAll<HTMLElement>("#screen .banner")).filter((b) => !b.hidden)).toEqual([]);
    expect(targetCells("shop")[1]).toBe("99.93 %");
    // One retry on recovery, then nothing more: no polling.
    const reads = api.urls.filter((u) => u.startsWith("/api/reports")).length;
    expect(reads).toBe(2);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(api.urls.filter((u) => u.startsWith("/api/reports"))).toHaveLength(2);
  });
});

describe("the API", () => {
  it("reaches the Reports page", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    // The sidebar's Reports link, and only it, is current.
    const current = Array.from(document.querySelectorAll<HTMLAnchorElement>("aside.sidebar a")).filter(
      (a) => a.getAttribute("aria-current") === "page",
    );
    expect(current.map((a) => a.getAttribute("href"))).toEqual(["#/reports"]);

    // One request, for the current local month.
    const from = new Date(2026, 8, 1).toISOString();
    const to = new Date(2026, 9, 1).toISOString();
    expect(api.urls.filter((u) => u.startsWith("/api/reports"))).toEqual([
      `/api/reports?from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`,
    ]);

    // Both targets' rows: Target, Uptime, Downtime, Incidents, MTTR, Longest.
    const shop = targetCells("shop");
    expect(shop[1]).toBe("99.93 %");
    expect(shop[4]).toBe("1 h 5 min");
    const blog = targetCells("blog");
    expect(blog[1]).toBe("100.00 %");
    expect(blog[4]).toBe("—");

    // Expanding shop shows its two metric rows.
    const toggle = disclosure("shop");
    toggle.click();
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    const body = document.getElementById(toggle.getAttribute("aria-controls") ?? "");
    expect(body, "the disclosure's metrics body").not.toBeNull();
    expect(body!.hidden).toBe(false);
    const labels = Array.from(body!.querySelectorAll("tr")).map((tr) => tr.cells[0].textContent?.trim());
    expect(labels).toEqual(["web-vitals / uptime", "web-vitals / content"]);
    const uptimeRow = Array.from(body!.querySelectorAll("tr"))[0];
    expect(uptimeRow.cells[1].textContent).toBe("99.93 %");
    expect(uptimeRow.cells[4].textContent).toBe("1 h 5 min");
  });
});
