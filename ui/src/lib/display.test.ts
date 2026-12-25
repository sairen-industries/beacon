import { describe, expect, it } from "vitest";
import type { IncidentView, MetricStatus, TargetStatus, TimelineTarget, UptimeEntry } from "../api";
import { resolveCalloutYs } from "../components/display-instruments";
import {
  bucketTimelineSlots,
  buildFleetSummary,
  buildHeroKpis,
  extractCauseSource,
  extractCertsAndJobs,
  extractEndpointRows,
  extractFaultItems,
  extractHostTelemetry,
  extractHttpWaterfalls,
  extractRecentDiagnosedIncidents,
  formatFaultReading,
  formatFillForecast,
  formatHeartbeatBadge,
  formatLastIncident,
  formatUptimePct,
  formatWallClock,
  isHeartbeatTarget,
  pickSparkSpec,
  selectDisplayMode,
  selectScopeMode,
} from "./display";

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
    address: kind === "host" ? "10.10.20.10:9100" : `https://${name}`,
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

describe("selectDisplayMode", () => {
  it("returns empty for zero targets", () => {
    expect(selectDisplayMode([])).toBe("empty");
  });

  it("returns nominal when all targets are up", () => {
    expect(selectDisplayMode([mkTarget("a", [mkMetric()]), mkTarget("b", [mkMetric()])])).toBe("nominal");
  });

  it("returns fault when any target is down, degraded, or unmeasured", () => {
    expect(selectDisplayMode([mkTarget("a", [mkMetric()]), mkTarget("b", [mkMetric({ state: "down", last_outcome: "down" })])])).toBe("fault");
    expect(selectDisplayMode([mkTarget("a", [mkMetric({ state: "degraded", last_outcome: "degraded" })])])).toBe("fault");
    expect(
      selectDisplayMode([
        mkTarget("a", [mkMetric({ last_outcome: "unmeasured", beacon_fault_since: "2026-12-24T11:00:00Z" })]),
      ]),
    ).toBe("fault");
  });
});

describe("extractHostTelemetry", () => {
  it("extracts CPU, RAM, Disk, I/O, services and fill forecast", () => {
    const host = mkTarget(
      "nas-backup",
      [
        mkMetric({ plugin: "host", metric: "cpu", samples: { cpu_pct: 34.2 } }),
        mkMetric({ plugin: "host", metric: "memory", samples: { used_pct: 68.4 } }),
        mkMetric({
          plugin: "host",
          metric: "disk_space",
          state: "degraded",
          last_outcome: "degraded",
          samples: { used_pct: 86, hours_to_full: 14 },
        }),
        mkMetric({ plugin: "host", metric: "disk_io", samples: { busy_pct: 18.5 } }),
        mkMetric({ plugin: "host", metric: "service", samples: { running: 4, expected: 4 } }),
      ],
      "host",
    );
    const nonHost = mkTarget("api.example.com", [mkMetric()]);
    const out = extractHostTelemetry([nonHost, host]);
    expect(out).toHaveLength(1);
    expect(out[0]).toMatchObject({
      name: "nas-backup",
      kind: "degraded",
      cpuPct: 34.2,
      memPct: 68.4,
      diskPct: 86,
      forecastLabel: "FILLS IN 14H",
      forecastUrgent: true,
      diskIoPct: 18.5,
      servicesRunning: 4,
      servicesExpected: 4,
    });
  });

  it("formats long or absent fill forecasts as STABLE", () => {
    expect(formatFillForecast(null, true)).toEqual({ label: "STABLE", urgent: false });
    expect(formatFillForecast(240, true)).toEqual({ label: "FILLS IN 10D", urgent: false });
    expect(formatFillForecast(900, true)).toEqual({ label: "STABLE", urgent: false });
  });
});

describe("buildFleetSummary", () => {
  it("computes counts and average 24h availability using worst metric per target", () => {
    const targets = [mkTarget("a", [mkMetric()]), mkTarget("b", [mkMetric()])];
    const uptime: UptimeEntry[] = [
      {
        target: "a",
        plugin: "web-vitals",
        metric: "uptime",
        windows: { "24h": { up: 100, counted: 100, pct: 100 }, "7d": { up: 100, counted: 100, pct: 100 }, "30d": { up: 100, counted: 100, pct: 100 } },
      },
      {
        target: "b",
        plugin: "web-vitals",
        metric: "uptime",
        windows: { "24h": { up: 98, counted: 100, pct: 98 }, "7d": { up: 100, counted: 100, pct: 100 }, "30d": { up: 100, counted: 100, pct: 100 } },
      },
      {
        target: "b",
        plugin: "web-vitals",
        metric: "tls",
        windows: { "24h": { up: 100, counted: 100, pct: 100 }, "7d": { up: 100, counted: 100, pct: 100 }, "30d": { up: 100, counted: 100, pct: 100 } },
      },
    ];
    const summary = buildFleetSummary(targets, uptime);
    expect(summary.total).toBe(2);
    expect(summary.allNominal).toBe(true);
    expect(summary.uptime24hPct).toBeCloseTo(99, 5);
    expect(formatUptimePct(summary.uptime24hPct)).toBe("99.00%");
    expect(formatUptimePct(100)).toBe("100%");
  });
});

describe("extractFaultItems & formatLastIncident", () => {
  const now = Date.parse("2026-12-24T12:18:00Z");

  it("extracts deterministic Cause Verifier verdicts and terminal lines", () => {
    const downTarget = mkTarget("redis-cache", [
      mkMetric({
        plugin: "network",
        metric: "tcp",
        state: "down",
        last_outcome: "down",
        since: "2026-12-24T12:00:00Z",
        last_reason: "connection refused",
      }),
    ], "host");
    const inc: IncidentView = {
      kind: "incident",
      target: "redis-cache",
      plugin: "network",
      metric: "tcp",
      started_at: "2026-12-24T12:00:00Z",
      ended_at: null,
      worst: "down",
      reason: "connection refused",
      cause: {
        cause: "crash",
        pending: false,
        evidence: ["systemd: redis.service OOMKilled (exit code 137)"],
        changes: [],
        also_down: ["worker-01"],
        answer: null,
      },
    };
    const items = extractFaultItems([downTarget], [inc], now);
    expect(items).toHaveLength(1);
    expect(items[0].verdictLabel).toBe("CRASH");
    expect(items[0].duration).toBe("18m");
    expect(items[0].terminalLines).toEqual(["systemd: redis.service OOMKilled (exit code 137)"]);
    expect(items[0].alsoDown?.text).toContain("worker-01");
  });

  it("formats last incident strip for both spotless and recent diagnosed incidents", () => {
    expect(formatLastIncident([], now).hasIncident).toBe(false);
    expect(formatLastIncident([], now).emptyText).toContain("NO INCIDENTS IN LAST 7 DAYS");

    const resolved: IncidentView = {
      kind: "incident",
      target: "media-app",
      plugin: "web-vitals",
      metric: "uptime",
      started_at: "2026-12-24T09:00:00Z",
      ended_at: "2026-12-24T09:18:00Z",
      worst: "down",
      reason: "timeout",
      cause: {
        cause: "planned",
        pending: false,
        evidence: ["proxmox: CT 101 shut down by ops@pam"],
        changes: [],
        also_down: [],
        answer: { answer: "planned", by: "ops", at: "2026-12-24T09:10:00Z" },
      },
    };
    const formatted = formatLastIncident([resolved], now);
    expect(formatted).toMatchObject({
      hasIncident: true,
      ago: "3h ago",
      target: "media-app",
      verdict: "PLANNED STOP",
      detail: "proxmox: CT 101 shut down by ops@pam",
    });
  });

  it("formats wall clock as HH:MM:SS", () => {
    const d = new Date(2026, 11, 24, 9, 5, 3);
    expect(formatWallClock(d)).toBe("09:05:03");
  });

  it("never assigns a sparkline to heartbeat targets and formats a schedule status badge", () => {
    const hb = mkTarget(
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
    );
    expect(isHeartbeatTarget(hb)).toBe(true);
    expect(pickSparkSpec(hb)).toBeNull();
    expect(formatHeartbeatBadge(hb, now)).toBe("ON SCHEDULE · 2h ago");

    const rows = extractEndpointRows([hb], null, null, now);
    expect(rows[0].isHeartbeat).toBe(true);
    expect(rows[0].spark).toBeNull();
    expect(rows[0].heartbeatBadge).toBe("ON SCHEDULE · 2h ago");
  });

  it("formats fault sparkline numeric state readouts instead of repeating the address", () => {
    const downTimeout = mkTarget("media-app", [
      mkMetric({
        state: "down",
        last_outcome: "down",
        last_latency_ms: null,
        last_reason: "connection timed out after 10s",
      }),
    ]);
    const downRefused = mkTarget(
      "redis-cache",
      [
        mkMetric({
          plugin: "network",
          metric: "tcp",
          state: "down",
          last_outcome: "down",
          last_latency_ms: null,
          last_reason: "connection refused on 10.10.20.14:6379",
        }),
      ],
      "host",
    );
    const items = extractFaultItems([downTimeout, downRefused], [], now);
    const media = items.find((i) => i.target === "media-app")!;
    const redis = items.find((i) => i.target === "redis-cache")!;
    expect(formatFaultReading(media, 78.2)).toBe("TIMEOUT > 10s · prev 78 ms");
    expect(formatFaultReading(redis, 36)).toBe("CONN REFUSED · prev 36 ms");
  });

  it("prefers resolved incidents in the footer when active faults are on screen", () => {
    const ongoing: IncidentView = {
      kind: "incident",
      target: "redis-cache",
      plugin: "network",
      metric: "tcp",
      started_at: "2026-12-24T12:00:00Z",
      ended_at: null,
      worst: "down",
      reason: "connection refused",
      cause: { cause: "crash", pending: false, evidence: ["systemd: redis.service OOMKilled"], changes: [], also_down: [], answer: null },
    };
    const resolved: IncidentView = {
      kind: "incident",
      target: "api.example.com",
      plugin: "web-vitals",
      metric: "uptime",
      started_at: "2026-12-24T09:00:00Z",
      ended_at: "2026-12-24T09:07:00Z",
      worst: "down",
      reason: "HTTP 502",
      cause: { cause: "planned", pending: false, evidence: ["docker: api-gateway restarted"], changes: [], also_down: [], answer: null },
    };

    const withResolved = formatLastIncident([ongoing, resolved], now, { preferResolved: true, hostCount: 3, targetCount: 8 });
    expect(withResolved).toMatchObject({
      hasIncident: true,
      label: "LAST RESOLVED",
      target: "api.example.com",
      verdict: "PLANNED STOP",
    });

    const onlyOngoing = formatLastIncident([ongoing], now, { preferResolved: true, hostCount: 3, targetCount: 8 });
    expect(onlyOngoing.hasIncident).toBe(false);
    expect(onlyOngoing.emptyText).toBe("3 HOSTS · 8 TARGETS · LIVE 5S POLL");
  });

  it("extracts recent diagnosed incidents and certs/jobs for Mode B lower panels", () => {
    const resolved: IncidentView = {
      kind: "incident",
      target: "media-app",
      plugin: "web-vitals",
      metric: "uptime",
      started_at: "2026-12-24T09:00:00Z",
      ended_at: "2026-12-24T09:06:00Z",
      worst: "down",
      reason: "timeout",
      cause: {
        cause: "planned",
        pending: false,
        evidence: ["proxmox: CT 101 shut down by ops@pam"],
        changes: [],
        also_down: [],
        answer: null,
      },
    };
    const rec = extractRecentDiagnosedIncidents([resolved], now, 3);
    expect(rec).toHaveLength(1);
    expect(rec[0]).toMatchObject({ target: "media-app", verdict: "PLANNED STOP", detail: "proxmox: CT 101 shut down by ops@pam" });

    const targets = [
      mkTarget("api.example.com", [
        mkMetric(),
        mkMetric({ plugin: "web-vitals", metric: "tls", samples: { days_remaining: 64 } }),
      ]),
      mkTarget("media-app", [
        mkMetric(),
        mkMetric({ plugin: "web-vitals", metric: "tls", samples: { days_remaining: 51 } }),
      ]),
      mkTarget(
        "nightly-backup",
        [mkMetric({ plugin: "heartbeat", metric: "check_in", samples: { age_secs: 7200 } })],
        "heartbeat",
      ),
    ];
    const certs = extractCertsAndJobs(targets, now);
    expect(certs.map((c) => c.target)).toEqual(["media-app", "api.example.com", "nightly-backup"]);
    expect(certs[0].badge).toBe("TLS 51d");
    expect(certs[2].badge).toBe("ON SCHEDULE · 2h ago");
  });
});

describe("buildHeroKpis", () => {
  it("computes median/P95 latency, disk horizon, and tracked services when hosts exist", () => {
    const targets = [
      mkTarget("api.example.com", [mkMetric({ last_latency_ms: 42 })]),
      mkTarget("docs.example.com", [mkMetric({ last_latency_ms: 18 })]),
      mkTarget(
        "nas-backup",
        [
          mkMetric({ plugin: "host", metric: "cpu", last_latency_ms: 24, samples: { cpu_pct: 34 } }),
          mkMetric({
            plugin: "host",
            metric: "disk_space",
            state: "degraded",
            last_outcome: "degraded",
            samples: { used_pct: 86, hours_to_full: 14 },
          }),
          mkMetric({ plugin: "host", metric: "service", samples: { running: 4, expected: 4 } }),
        ],
        "host",
      ),
    ];
    const uptime: UptimeEntry[] = [
      {
        target: "api.example.com",
        plugin: "web-vitals",
        metric: "uptime",
        windows: {
          "24h": { up: 100, counted: 100, pct: 100 },
          "7d": { up: 100, counted: 100, pct: 100 },
          "30d": { up: 999, counted: 1000, pct: 99.9 },
        },
      },
    ];
    const hosts = extractHostTelemetry(targets);
    const kpis = buildHeroKpis(targets, uptime, hosts);
    expect(kpis.medianLatencyMs).toBe(24);
    expect(kpis.p95LatencyMs).toBe(42);
    expect(kpis.uptime30dPct).toBeCloseTo(99.9, 5);
    expect(kpis.slots[2]).toMatchObject({ label: "DISK HORIZON", value: "14h", tone: "warn" });
    expect(kpis.slots[3]).toMatchObject({ label: "TRACKED SERVICES", value: "4/4", tone: "up" });
  });

  it("switches slots 3 & 4 to MIN TLS EXPIRY and 30D AVAILABILITY when 0 hosts exist", () => {
    const targets = [
      mkTarget("api.example.com", [
        mkMetric({ last_latency_ms: 40 }),
        mkMetric({ plugin: "web-vitals", metric: "tls", samples: { days_remaining: 12 } }),
      ]),
      mkTarget("docs.example.com", [
        mkMetric({ last_latency_ms: 20 }),
        mkMetric({ plugin: "web-vitals", metric: "tls", samples: { days_remaining: 78 } }),
      ]),
    ];
    const uptime: UptimeEntry[] = [
      {
        target: "api.example.com",
        plugin: "web-vitals",
        metric: "uptime",
        windows: {
          "24h": { up: 100, counted: 100, pct: 100 },
          "7d": { up: 100, counted: 100, pct: 100 },
          "30d": { up: 9997, counted: 10000, pct: 99.97 },
        },
      },
    ];
    const kpis = buildHeroKpis(targets, uptime, []);
    expect(kpis.slots[2]).toMatchObject({ label: "MIN TLS EXPIRY", value: "12d", sub: "api.example.com", tone: "warn" });
    expect(kpis.slots[3]).toMatchObject({ label: "30D AVAILABILITY", value: "99.97%", tone: "up" });
  });
});

describe("extractHttpWaterfalls", () => {
  it("extracts proportional timing rows sorted slowest-first and omits cleanly when absent", () => {
    const plain = [mkTarget("no-perf", [mkMetric()])];
    expect(extractHttpWaterfalls(plain)).toEqual({ rows: [], maxTotalMs: 0 });

    const targets = [
      mkTarget("docs.example.com", [
        mkMetric({ plugin: "web-vitals", metric: "perf", samples: { dns_ms: 2, connect_ms: 5, tls_ms: 9, ttfb_ms: 14, total_ms: 30 } }),
        mkMetric({ plugin: "web-vitals", metric: "tls", samples: { days_remaining: 78 } }),
      ]),
      mkTarget("api.example.com", [
        mkMetric({ plugin: "web-vitals", metric: "perf", samples: { dns_ms: 4, connect_ms: 9, tls_ms: 14, ttfb_ms: 38, transfer_ms: 7, total_ms: 72 } }),
        mkMetric({ plugin: "web-vitals", metric: "tls", samples: { days_remaining: 64 } }),
      ]),
    ];
    const res = extractHttpWaterfalls(targets, 3);
    expect(res.rows.map((r) => r.target)).toEqual(["api.example.com", "docs.example.com"]);
    expect(res.maxTotalMs).toBe(72);
    expect(res.rows[0].tlsDays).toBe(64);
  });
});

describe("bucketTimelineSlots", () => {
  it("slices timeline deterministically into 44 slots using worst-state precedence", () => {
    const from = Date.parse("2026-12-23T12:00:00Z");
    const to = Date.parse("2026-12-24T12:00:00Z");
    const mid = from + (to - from) / 2;
    const tl: TimelineTarget = {
      name: "api.example.com",
      metrics: [
        {
          plugin: "web-vitals",
          metric: "uptime",
          segments: [
            { from: new Date(from).toISOString(), to: new Date(mid).toISOString(), state: "up" },
            { from: new Date(mid).toISOString(), to: new Date(mid + 120_000).toISOString(), state: "down" },
            { from: new Date(mid + 120_000).toISOString(), to: new Date(to).toISOString(), state: "up" },
          ],
          faults: [],
          incidents: [],
        },
      ],
    };
    const buckets = bucketTimelineSlots(tl, from, to, "up", 44);
    expect(buckets).toHaveLength(44);
    expect(buckets[0].kind).toBe("up");
    expect(buckets[22].kind).toBe("down");
    expect(buckets[43].kind).toBe("up");

    // Fallback when timeline is null
    const fb = bucketTimelineSlots(null, 0, 0, "degraded", 44);
    expect(fb).toHaveLength(44);
    expect(fb.every((b) => b.kind === "degraded")).toBe(true);
  });
});

describe("extractCauseSource", () => {
  it("identifies Proxmox, systemd, Docker, combined, Prometheus, and fallback", () => {
    const mkInc = (changes: { source: string }[], evidence: string[], plugin = "web-vitals"): IncidentView => ({
      kind: "incident",
      target: "t",
      plugin,
      metric: "uptime",
      started_at: "2026-12-24T12:00:00Z",
      ended_at: null,
      worst: "down",
      reason: null,
      cause: {
        cause: "crash",
        pending: false,
        evidence,
        changes: changes.map((c) => ({ at: "2026-12-24T12:00:00Z", source: c.source, action: "stop", actor: null, summary: "x" })),
        also_down: [],
        answer: null,
      },
    });
    expect(extractCauseSource(mkInc([{ source: "proxmox" }], []))).toBe("PROXMOX");
    expect(extractCauseSource(mkInc([{ source: "systemd" }], ["docker: exited 137"]))).toBe("SYSTEMD / DOCKER");
    expect(extractCauseSource(mkInc([], ["docker: restarted"]))).toBe("DOCKER");
    expect(extractCauseSource(null, "host")).toBe("PROMETHEUS");
    expect(extractCauseSource(null, "web-vitals")).toBe("PROBE");
  });
});

describe("selectScopeMode & resolveCalloutYs", () => {
  const now = Date.parse("2026-12-24T12:18:00Z");

  it("selects all 4 single-unit scope modes deterministically", () => {
    const hostDiskFault = mkTarget(
      "nas-backup",
      [
        mkMetric({ plugin: "host", metric: "cpu", samples: { cpu_pct: 34 } }),
        mkMetric({ plugin: "host", metric: "disk_space", state: "degraded", last_outcome: "degraded", samples: { used_pct: 86, hours_to_full: 14 } }),
      ],
      "host",
    );
    const urlFault = mkTarget("media-app", [
      mkMetric({ state: "down", last_outcome: "down", last_latency_ms: null, last_reason: "connection timed out after 10s" }),
    ]);
    const hostHealthy = mkTarget(
      "pve-node-01",
      [mkMetric({ plugin: "host", metric: "cpu", samples: { cpu_pct: 22.4 } })],
      "host",
    );
    const urlHealthy = mkTarget("api.example.com", [mkMetric({ last_latency_ms: 42 })]);

    // 1. disk_forecast
    const s1 = selectScopeMode(
      "fault",
      extractFaultItems([hostDiskFault, urlFault], [], now),
      extractHostTelemetry([hostDiskFault]),
      extractEndpointRows([hostDiskFault, urlFault], null, null, now),
    );
    expect(s1.kind).toBe("disk_forecast");
    expect(s1.unit).toBe("%");
    expect(s1.traces).toHaveLength(1);
    expect(s1.traces[0].projected?.hoursToFull).toBe(14);

    // 2. fault_latency
    const s2 = selectScopeMode(
      "fault",
      extractFaultItems([urlFault], [], now),
      [],
      extractEndpointRows([urlFault], null, null, now),
    );
    expect(s2.kind).toBe("fault_latency");
    expect(s2.unit).toBe("ms");
    expect(s2.traces[0].calloutOverride).toBe("TIMEOUT");

    // 3. fleet_cpu
    const s3 = selectScopeMode(
      "nominal",
      [],
      extractHostTelemetry([hostHealthy]),
      extractEndpointRows([hostHealthy, urlHealthy], null, null, now),
    );
    expect(s3.kind).toBe("fleet_cpu");
    expect(s3.unit).toBe("%");

    // 4. fleet_latency (URL-only)
    const s4 = selectScopeMode(
      "nominal",
      [],
      [],
      extractEndpointRows([urlHealthy], null, null, now),
    );
    expect(s4.kind).toBe("fleet_latency");
    expect(s4.unit).toBe("ms");
  });

  it("separates colliding callout pill Y positions by at least minGap", () => {
    const resolved = resolveCalloutYs([100, 102, 104], 20, 200, 20);
    expect(resolved[1] - resolved[0]).toBeGreaterThanOrEqual(20);
    expect(resolved[2] - resolved[1]).toBeGreaterThanOrEqual(20);
  });
});
