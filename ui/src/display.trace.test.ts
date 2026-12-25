// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { IncidentView, MetricStatus, SeriesResponse, TargetStatus, TimelineResponse, UptimeEntry } from "./api";
import { renderApp } from "./app";
import { navigate } from "./test-hashchange";

function mkMetric(overrides: Partial<MetricStatus> = {}): MetricStatus {
  return {
    plugin: "web-vitals",
    metric: "uptime",
    state: "up",
    since: "2026-12-24T00:00:00Z",
    last_probe_at: "2026-12-24T12:00:00Z",
    last_outcome: "up",
    last_latency_ms: 42,
    samples: { latency_ms: 42 },
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [{ name: "latency_ms", unit: "ms", label: "Latency" }],
    ...overrides,
  };
}

function mkTarget(name: string, metrics: MetricStatus[], kind: "url" | "host" | "heartbeat" = "url"): TargetStatus {
  return {
    name,
    address: kind === "host" ? "10.10.20.14:6379" : `https://${name}`,
    kind,
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
    metrics,
  };
}

const FAULT_TARGETS: TargetStatus[] = [
  mkTarget(
    "redis-cache",
    [
      mkMetric({
        plugin: "network",
        metric: "tcp",
        state: "down",
        last_outcome: "down",
        since: "2026-12-24T11:42:00Z",
        last_latency_ms: null,
        samples: {},
        last_reason: "connection refused on 10.10.20.14:6379",
      }),
    ],
    "host",
  ),
  mkTarget(
    "nas-backup",
    [
      mkMetric({
        plugin: "host",
        metric: "disk_space",
        state: "degraded",
        last_outcome: "degraded",
        since: "2026-12-24T10:00:00Z",
        samples: { used_pct: 86, hours_to_full: 14 },
        last_reason: "/mnt/backups is 86% full",
      }),
      mkMetric({ plugin: "host", metric: "cpu", samples: { cpu_pct: 34.2 } }),
      mkMetric({ plugin: "host", metric: "memory", samples: { used_pct: 68.4 } }),
      mkMetric({ plugin: "host", metric: "service", samples: { running: 4, expected: 4 } }),
    ],
    "host",
  ),
];

const HEALTHY_TARGETS: TargetStatus[] = [
  mkTarget("api.example.com", [
    mkMetric({ last_latency_ms: 42 }),
    mkMetric({
      plugin: "web-vitals",
      metric: "perf",
      samples: { dns_ms: 4, connect_ms: 9, tls_ms: 14, ttfb_ms: 38, transfer_ms: 7, total_ms: 72 },
    }),
    mkMetric({ plugin: "web-vitals", metric: "tls", samples: { days_remaining: 64 } }),
  ]),
  mkTarget(
    "nas-backup",
    [
      mkMetric({ plugin: "host", metric: "disk_space", samples: { used_pct: 58 } }),
      mkMetric({ plugin: "host", metric: "cpu", samples: { cpu_pct: 22 } }),
      mkMetric({ plugin: "host", metric: "memory", samples: { used_pct: 51, available_bytes: 5_476_083_302 } }),
      mkMetric({ plugin: "host", metric: "service", samples: { running: 4, expected: 4 } }),
    ],
    "host",
  ),
  mkTarget(
    "nightly-backup",
    [
      mkMetric({
        plugin: "heartbeat",
        metric: "check_in",
        last_latency_ms: null,
        samples: { age_secs: 7200 },
        declared_samples: [{ name: "age_secs", unit: "seconds", label: "Time since check-in" }],
      }),
    ],
    "heartbeat",
  ),
];

const INCIDENTS: IncidentView[] = [
  {
    kind: "incident",
    target: "redis-cache",
    plugin: "network",
    metric: "tcp",
    started_at: "2026-12-24T11:42:00Z",
    ended_at: null,
    worst: "down",
    reason: "connection refused on 10.10.20.14:6379",
    cause: {
      cause: "crash",
      pending: false,
      evidence: ["systemd: redis.service OOMKilled (exit code 137)"],
      changes: [],
      also_down: [],
      answer: null,
    },
  },
  {
    kind: "incident",
    target: "api.example.com",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: "2026-12-24T09:00:00Z",
    ended_at: "2026-12-24T09:07:00Z",
    worst: "down",
    reason: "HTTP 502",
    cause: {
      cause: "planned",
      pending: false,
      evidence: ["docker: api-gateway restarted"],
      changes: [{ at: "2026-12-24T09:00:00Z", source: "docker", action: "stop", actor: "deploy", summary: "api-gateway restarted" }],
      also_down: [],
      answer: null,
    },
  },
];

const TIMELINE: TimelineResponse = {
  range: "24h",
  from: "2026-12-23T12:00:00Z",
  to: "2026-12-24T12:00:00Z",
  targets: [],
};

const UPTIME: UptimeEntry[] = [
  {
    target: "redis-cache",
    plugin: "network",
    metric: "tcp",
    windows: {
      "24h": { up: 2844, counted: 2880, pct: 98.75 },
      "7d": { up: 20124, counted: 20160, pct: 99.82 },
      "30d": { up: 86364, counted: 86400, pct: 99.96 },
    },
  },
  {
    target: "nas-backup",
    plugin: "host",
    metric: "disk_space",
    windows: {
      "24h": { up: 2880, counted: 2880, pct: 100 },
      "7d": { up: 20160, counted: 20160, pct: 100 },
      "30d": { up: 86400, counted: 86400, pct: 100 },
    },
  },
  {
    target: "api.example.com",
    plugin: "web-vitals",
    metric: "uptime",
    windows: {
      "24h": { up: 2880, counted: 2880, pct: 100 },
      "7d": { up: 20160, counted: 20160, pct: 100 },
      "30d": { up: 86400, counted: 86400, pct: 100 },
    },
  },
];

const SERIES: SeriesResponse = {
  range: "24h",
  bucket_secs: 1800,
  points: [
    { at: "2026-12-23T12:00:00Z", min: 62, avg: 64, max: 66, count: 10 },
    { at: "2026-12-24T12:00:00Z", min: 84, avg: 86, max: 88, count: 10 },
  ],
};

let root: HTMLElement;
let teardown: (() => void) | undefined;

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-12-24T12:00:00Z"));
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

async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

function stubApi(getTargets: () => TargetStatus[], requestedPaths: string[]): void {
  const json = (body: unknown) =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string) => {
    const path = input.split("?")[0];
    requestedPaths.push(path);
    if (path === "/api/ready") {
      return Promise.resolve(json({ status: "ready", store: "ok", tasks: { running: 4, stopped: 0 }, targets_not_running: 0 }));
    }
    if (path === "/api/status") return Promise.resolve(json(getTargets()));
    if (path === "/api/incidents") return Promise.resolve(json(INCIDENTS));
    if (path === "/api/timeline") return Promise.resolve(json(TIMELINE));
    if (path === "/api/uptime") return Promise.resolve(json(UPTIME));
    if (path === "/api/silences" || path === "/api/signals") return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) return Promise.resolve(json(SERIES));
    return Promise.resolve(new Response("unauthorized", { status: 401 }));
  });
}

describe("display mode (#/display and #/wall) — Obsidian Pitwall", () => {
  it("renders Pitwall fault & healthy states, enforces read-only allowlist, and cleans up on exit", async () => {
    let currentTargets = FAULT_TARGETS;
    const requestedPaths: string[] = [];
    stubApi(() => currentTargets, requestedPaths);

    window.location.hash = "#/display";
    teardown = renderApp(root);
    await flush();

    // Full-viewport display class active on .app-shell
    const shell = root.querySelector(".app-shell");
    expect(shell?.classList.contains("app-shell--display")).toBe(true);

    // Fault mode: 3-column Pitwall, Cause Verifier forensic timeline, disk exhaustion scope, 44-slot matrix
    const body = root.querySelector<HTMLElement>(".disp-body");
    expect(body?.dataset.mode).toBe("fault");
    expect(root.querySelector(".disp-pitwall")).not.toBeNull();
    expect(root.querySelector(".disp-pitwall--no-hosts")).toBeNull();
    expect(root.querySelectorAll(".disp-ring-svg").length).toBe(1);
    expect(root.querySelector(".disp-scope-svg")).not.toBeNull();
    expect(root.querySelectorAll(".disp-heat-row .disp-slot").length).toBe(88);
    expect(root.textContent).toContain("1 DOWN");
    expect(root.textContent).toContain("1 DEGRADED");
    expect(root.textContent).toContain("DISK EXHAUSTION FORECAST");
    expect(root.textContent).toContain("CRASH");
    expect(root.textContent).toContain("systemd: redis.service OOMKilled (exit code 137)");
    expect(root.textContent).toContain("FILLS IN 14H");

    // Never touches /api/settings or /api/targets/*/config (safe for BEACON_DISPLAY_TOKEN)
    expect(requestedPaths.some((p) => p === "/api/settings" || p.endsWith("/config"))).toBe(false);

    // All targets recover on next 5s poll -> switches cleanly to nominal mode
    currentTargets = HEALTHY_TARGETS;
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();

    expect(body?.dataset.mode).toBe("nominal");
    expect(root.textContent).toContain("ALL 3 SYSTEMS NOMINAL");
    expect(root.textContent).toContain("FLEET CPU TELEMETRY");
    expect(root.textContent).toContain("HTTP TIMING WATERFALL");
    expect(root.textContent).toContain("CAUSE VERIFIER");
    expect(root.textContent).toContain("TLS CERTIFICATES & SCHEDULED JOBS");
    expect(root.textContent).toContain("ON SCHEDULE · 2H AGO");

    // `#/wall` alias also uses display mode
    navigate("#/wall");
    await flush();
    expect(shell?.classList.contains("app-shell--display")).toBe(true);

    // Navigating away removes .app-shell--display immediately
    navigate("#/");
    await flush();
    expect(shell?.classList.contains("app-shell--display")).toBe(false);

    // Full teardown leaves zero timers behind
    teardown();
    teardown = undefined;
    expect(vi.getTimerCount()).toBe(0);
  });

  it("collapses cleanly to 2-column pitwall when 0 hosts exist (URL-only deployment)", async () => {
    const urlOnly: TargetStatus[] = [
      mkTarget("api.example.com", [
        mkMetric({ last_latency_ms: 42 }),
        mkMetric({ plugin: "web-vitals", metric: "tls", samples: { days_remaining: 64 } }),
      ]),
    ];
    const requestedPaths: string[] = [];
    stubApi(() => urlOnly, requestedPaths);

    window.location.hash = "#/display";
    teardown = renderApp(root);
    await flush();

    expect(root.querySelector(".disp-pitwall--no-hosts")).not.toBeNull();
    expect(root.querySelector(".disp-panel--hosts")).toBeNull();
    expect(root.textContent).toContain("MIN TLS EXPIRY");
    expect(root.textContent).toContain("30D AVAILABILITY");
    expect(root.textContent).toContain("ENDPOINT LATENCY TELEMETRY");
  });

  it("caps density with +N MORE rollup strips when scaling to 5 hosts and 12 targets", async () => {
    const many: TargetStatus[] = [];
    for (let i = 1; i <= 5; i++) {
      many.push(
        mkTarget(
          `node-0${i}`,
          [
            mkMetric({ plugin: "host", metric: "cpu", samples: { cpu_pct: 10 + i * 5 } }),
            mkMetric({ plugin: "host", metric: "memory", samples: { used_pct: 40 + i * 4 } }),
            mkMetric({ plugin: "host", metric: "disk_space", samples: { used_pct: 30 + i * 5 } }),
          ],
          "host",
        ),
      );
    }
    for (let i = 1; i <= 7; i++) {
      many.push(mkTarget(`svc-${i}.example.com`, [mkMetric({ last_latency_ms: 10 + i * 3 })]));
    }
    const requestedPaths: string[] = [];
    stubApi(() => many, requestedPaths);

    window.location.hash = "#/display";
    teardown = renderApp(root);
    await flush();

    expect(root.querySelectorAll(".disp-host-bay").length).toBe(3);
    expect(root.querySelectorAll(".disp-heat-row").length).toBe(8);
    expect(root.textContent).toContain("+2 MORE HOSTS NOMINAL");
    expect(root.textContent).toContain("+4 MORE NOMINAL");
  });
});
