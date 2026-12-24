// @vitest-environment happy-dom
// Trace: the overview shows one real problem and warnings, and the target
// page opens on its worst card, from the real API's shapes.
//
// Rationale: status.test.ts, home.test.ts and targets.test.ts each check one
// rule of "signal over noise" on its own: a skipped probe is not "not
// measured", only Down or a real BEACON fault makes a card, Degraded checks
// are warnings, alerts with nowhere to go raise a banner, and the target
// page opens on its worst card with the target's own uptime in the header.
// None of them sees the rules together, through one mount of the real app
// (`renderApp`, the shared status poll, the real `api.ts` client) against a
// stubbed `fetch` answering with the demo's shapes. This test does, and
// asserts through the DOM only: one card (db server), two warnings, a
// summary that reads the waiting heartbeat as "not yet known", the banner,
// and then db server's page on its Down card with "Up 0.0% 24 h".

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  IncidentView,
  MetricStatus,
  SampleView,
  SeriesResponse,
  SettingsResponse,
  TargetStatus,
  TargetUptime,
  TimelineResponse,
} from "./api";
import { renderApp } from "./app";
import { navigate } from "./test-hashchange";

const NOW = Date.parse("2026-09-28T12:00:00Z");

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// One check as `/api/status` lists it: confirmed `state` since `sinceSecs`
/// ago, its latest probe `outcome` eight seconds ago.
function check(
  plugin: string,
  metric: string,
  state: string,
  outcome: string,
  sinceSecs: number | null,
  reason: string | null,
  declared: SampleView[],
  samples: Record<string, number>,
): MetricStatus {
  return {
    plugin,
    metric,
    state,
    since: sinceSecs === null ? null : ago(sinceSecs),
    last_probe_at: ago(8),
    last_outcome: outcome,
    last_latency_ms: null,
    samples,
    last_reason: reason,
    beacon_fault_since: null,
    declared_samples: declared,
  };
}

/// A target of `kind` at `address` with `metrics`.
function target(name: string, kind: string, address: string, metrics: MetricStatus[]): TargetStatus {
  return {
    metrics,
    name,
    address,
    kind,
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

/// The demo: db server's service is down and its disk degraded;
/// example.com's headers are degraded; the weekly report job's heartbeat
/// has not checked in yet (skipped, state unknown); the nightly backup is up.
const STATUS: TargetStatus[] = [
  // disk_space is listed first, so the page opening on the Down card shows
  // it chose the worst card, not the first.
  target("db server", "host", "db.internal", [
    check("host", "disk_space", "degraded", "degraded", 3_600, "disk 91% used", [{ name: "used_pct", unit: "percent", label: "Disk used" }, { name: "free_bytes", unit: "bytes", label: "Disk free" }], {
      used_pct: 91.2,
      free_bytes: 4_294_967_296,
    }),
    check("host", "service", "down", "down", 600, "postgresql.service is inactive", [{ name: "active", unit: "count", label: "Active" }], { active: 0 }),
  ]),
  target("example.com", "url", "https://example.com/", [
    check("web-vitals", "headers", "degraded", "degraded", 7_200, "missing: hsts, csp", [{ name: "hsts", unit: "check", label: "Strict-Transport-Security" }, { name: "csp", unit: "check", label: "Content-Security-Policy" }, { name: "score", unit: "percent", label: "Score" }], {
      hsts: 0,
      csp: 0,
      score: 67,
    }),
  ]),
  target("weekly report job", "heartbeat", "heartbeat", [
    check(
      "heartbeat",
      "checkin",
      "unknown",
      "skipped",
      null,
      "no check-in yet",
      [{ name: "since_checkin_seconds", unit: "seconds", label: "Since last check-in" }, { name: "period_seconds", unit: "seconds", label: "Expected every" }],
      {},
    ),
  ]),
  target("nightly backup", "heartbeat", "heartbeat", [
    check("heartbeat", "checkin", "up", "up", 86_400, null, [{ name: "since_checkin_seconds", unit: "seconds", label: "Since last check-in" }, { name: "period_seconds", unit: "seconds", label: "Expected every" }], {
      since_checkin_seconds: 3_600,
      period_seconds: 86_400,
    }),
  ]),
];

/// Saved settings with no webhook and no email: alerts go nowhere.
const SETTINGS: SettingsResponse = {
  defaults: {
    interval: "30s",
    timeout: "10s",
    connect_timeout: "5s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  },
  notifiers: [],
  webhook_follow_ups: false,
  email: null,
};

/// db server's ongoing outage.
const INCIDENTS: IncidentView[] = [
  {
    kind: "incident",
    target: "db server",
    plugin: "host",
    metric: "service",
    started_at: ago(600),
    ended_at: null,
    worst: "down",
    reason: "postgresql.service is inactive",
    cause: null,
  },
];

/// db server's own uptime: nothing up in the last 24 h.
const DB_UPTIME: TargetUptime = {
  windows: {
    "24h": { pct: 0.0, measured_secs: 86_400, down_secs: 86_400 },
    "7d": { pct: 85.7, measured_secs: 604_800, down_secs: 86_400 },
    "30d": { pct: 96.7, measured_secs: 2_592_000, down_secs: 86_400 },
  },
};

/// The empty timeline and series, as the API answers with nothing stored.
const TIMELINE: TimelineResponse = { range: "24h", from: ago(86_400), to: ago(0), targets: [] };
const SERIES: SeriesResponse = { range: "24h", bucket_secs: 300, points: [] };

/// A fake BEACON API behind a stubbed global `fetch`, answering every path
/// the overview and the target page call with the fixtures above, and every
/// other list at its empty real shape.
function fakeApi(): void {
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    if (path === "/api/status") return Promise.resolve(json(STATUS));
    if (path === "/api/settings") return Promise.resolve(json(SETTINGS));
    if (path === "/api/incidents") return Promise.resolve(json(INCIDENTS));
    if (path === "/api/targets/db%20server/uptime") return Promise.resolve(json(DB_UPTIME));
    if (path === "/api/timeline") return Promise.resolve(json(TIMELINE));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) return Promise.resolve(json(SERIES));
    if (
      ["/api/silences", "/api/signals", "/api/uptime", "/api/plugins"].includes(path) ||
      /^\/api\/targets\/[^/]+\/(history|signals|analysts)$/.test(path)
    ) {
      return Promise.resolve(json([]));
    }
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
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

describe("the demo's shapes", () => {
  it("the overview shows one real problem and warnings, and the target page opens on its worst card", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    // Exactly one problem card: db server. The waiting heartbeat makes none.
    const cards = Array.from(section("problems").querySelectorAll<HTMLAnchorElement>("a.problem-card"));
    expect(cards.map((c) => c.querySelector(".problem-name")?.textContent)).toEqual(["db server"]);

    // Warnings lists both degraded checks, the longest-standing first.
    const warnings = section("warnings");
    expect(warnings.hidden).toBe(false);
    const rows = Array.from(warnings.querySelectorAll<HTMLElement>("li.warning-row")).map(
      (li) =>
        `${li.querySelector("a.warning-target")?.textContent} · ${li.querySelector("a.warning-metric")?.textContent}`,
    );
    expect(rows).toEqual(["example.com · web-vitals / headers", "db server · host / disk_space"]);

    // The summary: the skipped heartbeat is not yet known, not "not measured".
    expect(tileCount("total")).toBe("4");
    expect(tileCount("unmeasured")).toBe("0");
    expect(tileCount("unknown")).toBe("1");
    expect(tileCount("down")).toBe("1");
    expect(tileCount("degraded")).toBe("1");
    expect(tileCount("up")).toBe("1");

    // Alerts go nowhere: the banner is shown.
    const banner = document.querySelector<HTMLElement>("#screen .banner-warning");
    expect(banner?.hidden).toBe(false);
    expect(banner?.textContent).toContain("Alerts go nowhere");

    // db server's page opens on its Down card, with the target's uptime.
    navigate("#/targets/db%20server");
    await flush();

    const pressed = Array.from(document.querySelectorAll<HTMLButtonElement>("main button.metric-card")).filter(
      (b) => b.getAttribute("aria-pressed") === "true",
    );
    // The selected metric key and human-friendly card title.
    expect(pressed.map((b) => b.dataset.metricKey)).toEqual(["host/service"]);
    expect(pressed.map((b) => b.querySelector(".metric-card-name")?.textContent)).toEqual(["Service"]);
    const uptime = document.querySelector<HTMLElement>("main .page-header .page-uptime");
    expect(uptime?.hidden).toBe(false);
    expect(uptime?.textContent).toBe("Up 0.0% 24 h · 85.7% 7 d · 96.7% 30 d");
  });
});
