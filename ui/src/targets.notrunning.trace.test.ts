// @vitest-environment happy-dom
// Trace: a target BEACON could not start reaches its page as "not running",
// with the reason and a way to fix it.
//
// Rationale: `/api/status` lists a target whose plugin refused a setting as
// unknown, unmeasured and never probed, with the reason in `last_reason`.
// The unit tests cover the card, the notice's text and the helper each on
// their own; this follows the whole way: the app polls, routes to the page,
// and the card, the banner and the edit link appear, then vanish when a
// later poll lists the target running. Showing "not measured yet" here
// would have a person wait for a probe that never comes.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricStatus, TargetStatus } from "./api";
import { renderApp } from "./app";

const NOW = Date.parse("2026-09-27T12:00:00Z");
const REASON = "could not prepare network/ping for target Broken ping: invalid [target.settings.network.ping]: count must be 1 to 20, not 500";

function notRunning(metric: string): MetricStatus {
  return {
    plugin: "network",
    metric,
    state: "unknown",
    since: null,
    last_probe_at: null,
    last_outcome: "unmeasured",
    last_reason: `not running: ${REASON}`,
    beacon_fault_since: null,
    declared_samples: [],
    samples: {},
    last_latency_ms: null,
  };
}

function running(metric: string): MetricStatus {
  return {
    ...notRunning(metric),
    state: "up",
    since: new Date(NOW - 60000).toISOString(),
    last_probe_at: new Date(NOW - 2000).toISOString(),
    last_outcome: "up",
    last_reason: null,
  };
}

function target(metrics: MetricStatus[]): TargetStatus {
  return {
    metrics,
    name: "Broken ping",
    address: "10.0.0.9",
    kind: "host",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

let status: TargetStatus[] = [];
let root: HTMLElement;
let teardown: (() => void) | null = null;

function fakeApi(): void {
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", (input: string): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    if (path === "/api/status") return Promise.resolve(json(status));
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
  window.location.hash = "#/targets/Broken%20ping";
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

describe("a target that is not running, from /api/status to its page", () => {
  it("says not running with the reason and a link to fix it, then clears when it runs", async () => {
    status = [target([notRunning("ping"), notRunning("loss")])];
    fakeApi();
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);

    const cards = Array.from(document.querySelectorAll("main button.metric-card"));
    expect(cards).toHaveLength(2);
    for (const c of cards) {
      expect(c.querySelector(".metric-card-headline")?.textContent).toBe("not running");
      expect(c.querySelector(".metric-card-sub")?.textContent).toBe(REASON);
    }
    expect(document.body.textContent).not.toContain("not measured yet");

    const notice = document.querySelector<HTMLElement>('main [role="status"].not-running-notice');
    expect(notice, "the not-running notice").not.toBeNull();
    expect(notice!.hidden).toBe(false);
    expect(notice!.textContent?.startsWith("Nothing is checking this target.")).toBe(true);
    expect(notice!.textContent).toContain(REASON);
    expect(notice!.querySelector('a[href="#/targets/Broken%20ping/edit"]')).not.toBeNull();

    status = [target([running("ping"), running("loss")])];
    await vi.advanceTimersByTimeAsync(5000);
    expect(notice!.hidden).toBe(true);
  });
});

describe("the not-running notice across polls", () => {
  it("keeps the same link, and its focus, while the status is unchanged", async () => {
    status = [target([notRunning("ping"), notRunning("loss")])];
    fakeApi();
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);
    const link = document.querySelector<HTMLAnchorElement>('main [role="status"].not-running-notice a')!;
    link.focus();
    expect(document.activeElement).toBe(link);

    await vi.advanceTimersByTimeAsync(5000);
    expect(document.querySelector('main [role="status"].not-running-notice a')).toBe(link);
    expect(document.activeElement).toBe(link);
  });

  it("is hidden when the target leaves the list", async () => {
    status = [target([notRunning("ping")])];
    fakeApi();
    teardown = renderApp(root);
    await vi.advanceTimersByTimeAsync(0);
    const notice = document.querySelector<HTMLElement>('main [role="status"].not-running-notice')!;
    expect(notice.hidden).toBe(false);

    status = [];
    await vi.advanceTimersByTimeAsync(5000);
    expect(document.body.textContent).toContain('No target named "Broken ping"');
    expect(notice.hidden).toBe(true);
  });
});

