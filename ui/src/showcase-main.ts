// Dev-only full-app showcase harness (showcase.html).
//
// Rationale: lets developers inspect dark, light and mobile views and capture
// sanitized screenshots without a running daemon or any real homelab data.
// Excluded from production `vite build` (0 bytes in ui/dist).

import "./fonts.css";
import "./tokens.css";
import "./style.css";
import { renderApp } from "./app";
import type {
  AnalystStatusEntry,
  AnswerInput,
  HistoryEntry,
  IncidentCauseView,
  IncidentView,
  ReportResponse,
  SeriesPointView,
  SeriesResponse,
  SettingsResponse,
  SignalEntry,
  SilenceView,
  TargetConfigView,
  TargetStatus,
  TargetUptime,
  TimelineResponse,
  UiManifest,
  UptimeEntry,
} from "./api";

const NOW = Date.now();
const iso = (msAgo: number) => new Date(NOW - msAgo).toISOString();
const MIN = 60_000;
const HOUR = 60 * MIN;

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

const TARGETS: TargetStatus[] = [
  {
    name: "redis-cache",
    address: "10.10.20.14:6379",
    kind: "host",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
    metrics: [
      {
        plugin: "network",
        metric: "tcp",
        state: "down",
        since: iso(18 * MIN),
        last_probe_at: iso(12_000),
        last_outcome: "down",
        last_latency_ms: null,
        samples: {},
        last_reason: "connection refused on 10.10.20.14:6379",
        beacon_fault_since: null,
        declared_samples: [{ name: "latency_ms", unit: "ms", label: "Connect latency" }],
      },
      {
        plugin: "host",
        metric: "service",
        state: "down",
        since: iso(18 * MIN),
        last_probe_at: iso(12_000),
        last_outcome: "down",
        last_latency_ms: null,
        samples: { running: 1, expected: 2 },
        last_reason: "redis.service is not running",
        beacon_fault_since: null,
        declared_samples: [
          { name: "running", unit: "count", label: "Running" },
          { name: "expected", unit: "count", label: "Expected" },
        ],
      },
    ],
  },
  {
    name: "media-app",
    address: "https://media.example.com",
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
    metrics: [
      {
        plugin: "web-vitals",
        metric: "uptime",
        state: "down",
        since: iso(42 * MIN),
        last_probe_at: iso(15_000),
        last_outcome: "down",
        last_latency_ms: null,
        samples: {},
        last_reason: "connection timed out after 10s",
        beacon_fault_since: null,
        declared_samples: [{ name: "latency_ms", unit: "ms", label: "Latency" }],
      },
      {
        plugin: "web-vitals",
        metric: "tls",
        state: "up",
        since: iso(14 * 24 * HOUR),
        last_probe_at: iso(45 * MIN),
        last_outcome: "up",
        last_latency_ms: null,
        samples: { days_remaining: 51 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "days_remaining", unit: "days", label: "Days remaining" }],
      },
    ],
  },
  {
    name: "nas-backup",
    address: "10.10.20.40:9100",
    kind: "host",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
    metrics: [
      {
        plugin: "host",
        metric: "disk_space",
        state: "degraded",
        since: iso(2 * HOUR + 15 * MIN),
        last_probe_at: iso(8_000),
        last_outcome: "degraded",
        last_latency_ms: 24,
        samples: { used_pct: 86, hours_to_full: 14 },
        last_reason: "/mnt/backups is 86% full",
        beacon_fault_since: null,
        declared_samples: [
          { name: "used_pct", unit: "percent", label: "Disk used" },
          { name: "hours_to_full", unit: "hours", label: "Time to full" },
        ],
      },
      {
        plugin: "host",
        metric: "cpu",
        state: "up",
        since: iso(12 * 24 * HOUR),
        last_probe_at: iso(8_000),
        last_outcome: "up",
        last_latency_ms: 24,
        samples: { cpu_pct: 34.2 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "cpu_pct", unit: "percent", label: "CPU busy" }],
      },
      {
        plugin: "host",
        metric: "memory",
        state: "up",
        since: iso(12 * 24 * HOUR),
        last_probe_at: iso(8_000),
        last_outcome: "up",
        last_latency_ms: 24,
        samples: { used_pct: 68.4, available_bytes: 5_476_083_302 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [
          { name: "used_pct", unit: "percent", label: "Memory used" },
          { name: "available_bytes", unit: "bytes", label: "Available" },
        ],
      },
      {
        plugin: "host",
        metric: "disk_io",
        state: "up",
        since: iso(12 * 24 * HOUR),
        last_probe_at: iso(8_000),
        last_outcome: "up",
        last_latency_ms: 24,
        samples: { busy_pct: 18.5 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "busy_pct", unit: "percent", label: "Disk I/O busy" }],
      },
      {
        plugin: "host",
        metric: "service",
        state: "up",
        since: iso(12 * 24 * HOUR),
        last_probe_at: iso(8_000),
        last_outcome: "up",
        last_latency_ms: 24,
        samples: { running: 4, expected: 4 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [
          { name: "running", unit: "count", label: "Running" },
          { name: "expected", unit: "count", label: "Expected" },
        ],
      },
      {
        plugin: "host",
        metric: "exporter",
        state: "up",
        since: iso(12 * 24 * HOUR),
        last_probe_at: iso(8_000),
        last_outcome: "up",
        last_latency_ms: 24,
        samples: { scrape_ms: 24, series: 1420 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [
          { name: "scrape_ms", unit: "ms", label: "Scrape time" },
          { name: "series", unit: "count", label: "Series" },
        ],
      },
    ],
  },
  {
    name: "api.example.com",
    address: "https://api.example.com/health",
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
    metrics: [
      {
        plugin: "web-vitals",
        metric: "uptime",
        state: "up",
        since: iso(19 * 24 * HOUR),
        last_probe_at: iso(6_000),
        last_outcome: "up",
        last_latency_ms: 42,
        samples: { latency_ms: 42 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "latency_ms", unit: "ms", label: "Latency" }],
      },
      {
        plugin: "web-vitals",
        metric: "perf",
        state: "up",
        since: iso(19 * 24 * HOUR),
        last_probe_at: iso(6_000),
        last_outcome: "up",
        last_latency_ms: 42,
        samples: {
          dns_ms: 4,
          connect_ms: 9,
          tls_ms: 14,
          ttfb_ms: 38,
          transfer_ms: 7,
          total_ms: 72,
          bytes: 18_420,
        },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [
          { name: "ttfb_ms", unit: "ms", label: "TTFB" },
          { name: "total_ms", unit: "ms", label: "Total" },
        ],
      },
      {
        plugin: "web-vitals",
        metric: "tls",
        state: "up",
        since: iso(19 * 24 * HOUR),
        last_probe_at: iso(12 * MIN),
        last_outcome: "up",
        last_latency_ms: null,
        samples: { days_remaining: 64 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "days_remaining", unit: "days", label: "Days remaining" }],
      },
      {
        plugin: "web-vitals",
        metric: "headers",
        state: "up",
        since: iso(19 * 24 * HOUR),
        last_probe_at: iso(12 * MIN),
        last_outcome: "up",
        last_latency_ms: null,
        samples: {
          hsts: 1,
          csp: 1,
          x_content_type_options: 1,
          x_frame_options: 1,
          referrer_policy: 1,
          permissions_policy: 1,
        },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [],
      },
      {
        plugin: "web-vitals",
        metric: "dns",
        state: "up",
        since: iso(19 * 24 * HOUR),
        last_probe_at: iso(6_000),
        last_outcome: "up",
        last_latency_ms: 4,
        samples: { address_count: 2, resolve_ms: 4, ttl_s: 300 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "resolve_ms", unit: "ms", label: "Resolve time" }],
      },
    ],
  },
  {
    name: "docs.example.com",
    address: "https://docs.example.com",
    kind: "url",
    interval: "60s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
    metrics: [
      {
        plugin: "web-vitals",
        metric: "uptime",
        state: "up",
        since: iso(30 * 24 * HOUR),
        last_probe_at: iso(14_000),
        last_outcome: "up",
        last_latency_ms: 19,
        samples: { latency_ms: 19 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "latency_ms", unit: "ms", label: "Latency" }],
      },
      {
        plugin: "web-vitals",
        metric: "tls",
        state: "up",
        since: iso(30 * 24 * HOUR),
        last_probe_at: iso(20 * MIN),
        last_outcome: "up",
        last_latency_ms: null,
        samples: { days_remaining: 78 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "days_remaining", unit: "days", label: "Days remaining" }],
      },
    ],
  },
  {
    name: "nightly-backup",
    address: "heartbeat",
    kind: "heartbeat",
    interval: "24h",
    timeout: "10s",
    failure_threshold: 1,
    recovery_threshold: 1,
    degraded_threshold: 1,
    alert_cooldown: "1h",
    metrics: [
      {
        plugin: "heartbeat",
        metric: "check_in",
        state: "up",
        since: iso(14 * 24 * HOUR),
        last_probe_at: iso(2 * HOUR),
        last_outcome: "up",
        last_latency_ms: null,
        samples: { age_secs: 7200 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "age_secs", unit: "seconds", label: "Time since check-in" }],
      },
    ],
  },
];

const INCIDENTS: IncidentView[] = [
  {
    kind: "incident",
    target: "redis-cache",
    plugin: "network",
    metric: "tcp",
    started_at: iso(18 * MIN),
    ended_at: null,
    worst: "down",
    reason: "connection refused on 10.10.20.14:6379",
    cause: {
      cause: "crash",
      pending: false,
      evidence: [
        "systemd: redis.service OOMKilled (exit code 137)",
        "host exporter reported memory 99.4% immediately prior",
      ],
      changes: [
        {
          at: iso(18 * MIN + 4_000),
          source: "systemd",
          action: "kill:SIGKILL",
          actor: null,
          summary: "redis.service OOMKilled by kernel",
        },
      ],
      also_down: ["worker-01"],
      answer: null,
    },
  },
  {
    kind: "incident",
    target: "media-app",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: iso(42 * MIN),
    ended_at: null,
    worst: "down",
    reason: "connection timed out after 10s",
    cause: {
      cause: "clean_stop",
      pending: false,
      evidence: [
        "proxmox: CT 101 shut down by ops@pam",
        "no kernel OOM or crash events in window",
      ],
      changes: [
        {
          at: iso(42 * MIN + 2_000),
          source: "proxmox",
          action: "shutdown",
          actor: "ops@pam",
          summary: "CT 101 shut down by ops@pam",
        },
      ],
      also_down: [],
      answer: null,
    },
  },
  {
    kind: "incident",
    target: "api.example.com",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: iso(9 * HOUR),
    ended_at: iso(8 * HOUR + 53 * MIN),
    worst: "down",
    reason: "HTTP 502 Bad Gateway",
    cause: {
      cause: "planned",
      pending: false,
      evidence: ["docker: container api-gateway stopped cleanly (SIGTERM)"],
      changes: [
        {
          at: iso(9 * HOUR + 5_000),
          source: "docker",
          action: "stop",
          actor: "deploy-bot",
          summary: "api-gateway container restarted for v2.4.1 rollout",
        },
      ],
      also_down: ["docs.example.com"],
      answer: {
        answer: "planned",
        by: "ops, web",
        at: iso(8 * HOUR + 55 * MIN),
      },
    },
  },
];

let silences: SilenceView[] = [];
let nextSilenceId = 1;

function makeSeries(
  target: string,
  sample: string,
  range: string,
): SeriesResponse {
  const spanMs = range === "30d" ? 30 * 24 * HOUR : range === "7d" ? 7 * 24 * HOUR : 24 * HOUR;
  const count = 48;
  const bucketSecs = Math.round(spanMs / 1000 / count);
  const points: SeriesPointView[] = [];

  for (let i = 0; i < count; i++) {
    const t = i / (count - 1);
    const at = new Date(NOW - spanMs + i * bucketSecs * 1000).toISOString();
    let base = 40;
    let spread = 6;
    if (target === "nas-backup" && sample === "used_pct") {
      // Steady climb from 66% to 86% illustrating disk fill forecast.
      base = 66 + t * 20 + Math.sin(i * 0.7) * 0.6;
      spread = 0.4;
    } else if (target === "nas-backup" && sample === "hours_to_full") {
      base = 38 - t * 24;
      spread = 1.2;
    } else if (target === "nas-backup" && sample === "cpu_pct") {
      base = 28 + Math.sin(i * 0.5) * 9 + (i > 36 ? 7 : 0);
      spread = 5;
    } else if (target === "api.example.com") {
      base = 38 + Math.sin(i * 0.45) * 7 + (i === 30 ? 22 : 0);
      spread = 5;
    } else if (target === "docs.example.com") {
      base = 18 + Math.cos(i * 0.6) * 3;
      spread = 2.5;
    } else if (target === "media-app") {
      base = 26 + ((i * 7) % 5) + (i > 35 ? (i - 35) * 4 : 0);
      spread = 3;
    } else if (target === "redis-cache") {
      base = 4 + ((i * 3) % 4) * 0.7 + (i > 38 ? (i - 38) * 3.5 : 0);
      spread = 1.5;
    } else {
      base = 14 + Math.sin(i * 0.4) * 3;
      spread = 2;
    }
    const avg = Math.max(1, Math.round(base * 10) / 10);
    const min = Math.max(0.5, Math.round((avg - spread) * 10) / 10);
    const max = Math.round((avg + spread * 1.3) * 10) / 10;
    points.push({ at, min, avg, max, count: 12 });
  }
  return { range, bucket_secs: bucketSecs, points };
}

function makeTimeline(range: string): TimelineResponse {
  const spanMs = range === "30d" ? 30 * 24 * HOUR : range === "7d" ? 7 * 24 * HOUR : 24 * HOUR;
  const from = iso(spanMs);
  const to = iso(0);
  return {
    range,
    from,
    to,
    targets: [
      {
        name: "redis-cache",
        metrics: [
          {
            plugin: "network",
            metric: "tcp",
            segments: [
              { from, to: iso(18 * MIN), state: "up" },
              { from: iso(18 * MIN), to, state: "down" },
            ],
            faults: [],
            incidents: [{ started_at: iso(18 * MIN), cause: "crash" }],
          },
        ],
      },
      {
        name: "media-app",
        metrics: [
          {
            plugin: "web-vitals",
            metric: "uptime",
            segments: [
              { from, to: iso(42 * MIN), state: "up" },
              { from: iso(42 * MIN), to, state: "down" },
            ],
            faults: [],
            incidents: [{ started_at: iso(42 * MIN), cause: "clean_stop" }],
          },
        ],
      },
      {
        name: "nas-backup",
        metrics: [
          {
            plugin: "host",
            metric: "disk_space",
            segments: [
              { from, to: iso(2 * HOUR + 15 * MIN), state: "up" },
              { from: iso(2 * HOUR + 15 * MIN), to, state: "degraded" },
            ],
            faults: [],
            incidents: [],
          },
        ],
      },
      {
        name: "api.example.com",
        metrics: [
          {
            plugin: "web-vitals",
            metric: "uptime",
            segments: [
              { from, to: iso(9 * HOUR), state: "up" },
              { from: iso(9 * HOUR), to: iso(8 * HOUR + 53 * MIN), state: "down" },
              { from: iso(8 * HOUR + 53 * MIN), to, state: "up" },
            ],
            faults: [],
            incidents: [{ started_at: iso(9 * HOUR), cause: "planned" }],
          },
        ],
      },
      {
        name: "docs.example.com",
        metrics: [
          {
            plugin: "web-vitals",
            metric: "uptime",
            segments: [{ from, to, state: "up" }],
            faults: [],
            incidents: [],
          },
        ],
      },
      {
        name: "nightly-backup",
        metrics: [
          {
            plugin: "heartbeat",
            metric: "check_in",
            segments: [{ from, to, state: "up" }],
            faults: [],
            incidents: [],
          },
        ],
      },
    ],
  };
}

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
    target: "media-app",
    plugin: "web-vitals",
    metric: "uptime",
    windows: {
      "24h": { up: 2796, counted: 2880, pct: 97.08 },
      "7d": { up: 20076, counted: 20160, pct: 99.58 },
      "30d": { up: 86200, counted: 86400, pct: 99.77 },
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
      "24h": { up: 2866, counted: 2880, pct: 99.51 },
      "7d": { up: 20146, counted: 20160, pct: 99.93 },
      "30d": { up: 86386, counted: 86400, pct: 99.98 },
    },
  },
  {
    target: "docs.example.com",
    plugin: "web-vitals",
    metric: "uptime",
    windows: {
      "24h": { up: 1440, counted: 1440, pct: 100 },
      "7d": { up: 10080, counted: 10080, pct: 100 },
      "30d": { up: 43200, counted: 43200, pct: 100 },
    },
  },
];

const SIGNALS: SignalEntry[] = [
  {
    target: "api.example.com",
    plugin: "web-vitals",
    analyst: "baseline",
    severity: "info",
    first_at: iso(3 * HOUR),
    last_at: iso(14 * MIN),
    count: 4,
    summary: "TTFB 1.6x above typical morning baseline (38 ms vs 24 ms)",
    detail: "Advisory observation from learned 7-day rolling baseline. Does not trigger alerts.",
  },
];

const REPORTS: ReportResponse = {
  from: iso(30 * 24 * HOUR),
  to: iso(0),
  targets: [
    {
      name: "api.example.com",
      uptime_pct: 99.98,
      measured_secs: 2_592_000,
      down_secs: 420,
      incidents: 1,
      down_incidents: 1,
      mttr_secs: 420,
      longest_secs: 420,
      metrics: [
        {
          plugin: "web-vitals",
          metric: "uptime",
          uptime_pct: 99.98,
          measured_secs: 2_592_000,
          down_secs: 420,
          incidents: 1,
          down_incidents: 1,
          mttr_secs: 420,
          longest_secs: 420,
        },
      ],
    },
    {
      name: "docs.example.com",
      uptime_pct: 100,
      measured_secs: 2_592_000,
      down_secs: 0,
      incidents: 0,
      down_incidents: 0,
      mttr_secs: null,
      longest_secs: null,
      metrics: [
        {
          plugin: "web-vitals",
          metric: "uptime",
          uptime_pct: 100,
          measured_secs: 2_592_000,
          down_secs: 0,
          incidents: 0,
          down_incidents: 0,
          mttr_secs: null,
          longest_secs: null,
        },
      ],
    },
    {
      name: "media-app",
      uptime_pct: 99.77,
      measured_secs: 2_592_000,
      down_secs: 5940,
      incidents: 2,
      down_incidents: 2,
      mttr_secs: 3420,
      longest_secs: 3420,
      metrics: [
        {
          plugin: "web-vitals",
          metric: "uptime",
          uptime_pct: 99.77,
          measured_secs: 2_592_000,
          down_secs: 5940,
          incidents: 2,
          down_incidents: 2,
          mttr_secs: 3420,
          longest_secs: 3420,
        },
      ],
    },
    {
      name: "nas-backup",
      uptime_pct: 100,
      measured_secs: 2_592_000,
      down_secs: 0,
      incidents: 0,
      down_incidents: 0,
      mttr_secs: null,
      longest_secs: null,
      metrics: [
        {
          plugin: "host",
          metric: "disk_space",
          uptime_pct: 100,
          measured_secs: 2_592_000,
          down_secs: 0,
          incidents: 0,
          down_incidents: 0,
          mttr_secs: null,
          longest_secs: null,
        },
      ],
    },
    {
      name: "redis-cache",
      uptime_pct: 99.96,
      measured_secs: 2_592_000,
      down_secs: 1080,
      incidents: 1,
      down_incidents: 1,
      mttr_secs: null,
      longest_secs: 1080,
      metrics: [
        {
          plugin: "network",
          metric: "tcp",
          uptime_pct: 99.96,
          measured_secs: 2_592_000,
          down_secs: 1080,
          incidents: 1,
          down_incidents: 1,
          mttr_secs: null,
          longest_secs: 1080,
        },
      ],
    },
    {
      name: "nightly-backup",
      uptime_pct: 100,
      measured_secs: 2_592_000,
      down_secs: 0,
      incidents: 0,
      down_incidents: 0,
      mttr_secs: null,
      longest_secs: null,
      metrics: [
        {
          plugin: "heartbeat",
          metric: "check_in",
          uptime_pct: 100,
          measured_secs: 2_592_000,
          down_secs: 0,
          incidents: 0,
          down_incidents: 0,
          mttr_secs: null,
          longest_secs: null,
        },
      ],
    },
  ],
};

let settingsState: SettingsResponse = {
  defaults: {
    interval: "30s",
    timeout: "10s",
    connect_timeout: "5s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
  },
  notifiers: [{ kind: "webhook", configured: true, host: "hooks.example.com" }],
  webhook_follow_ups: true,
  email: {
    host: "smtp.example.com",
    port: 587,
    security: "starttls",
    username: "alerts@example.com",
    from: "beacon@example.com",
    to: ["ops@example.com"],
    password_set: true,
  },
};

const PLUGINS: UiManifest[] = [
  {
    plugin_id: "web-vitals",
    nav_label: "Web vitals",
    target_kinds: ["url"],
    settings_schema: [
      { key: "interval", label: "Check interval", kind: "duration", help: null, metric_id: "uptime", default: "30s" },
      { key: "degraded_above", label: "Slow above", kind: "duration", help: null, metric_id: "uptime", default: "1s" },
      {
        key: "down_below",
        label: "Down below (score)",
        kind: { integer: { min: 0, max: 100 } },
        help: "Score below which missing security headers mark the target down.",
        metric_id: "headers",
        default: "0",
      },
    ],
  },
  {
    plugin_id: "host",
    nav_label: "Host",
    target_kinds: ["host"],
    settings_schema: [
      { key: "interval", label: "Scrape interval", kind: "duration", help: null, metric_id: "exporter", default: "30s" },
    ],
  },
  {
    plugin_id: "network",
    nav_label: "Network",
    target_kinds: ["host"],
    settings_schema: [
      { key: "interval", label: "Probe interval", kind: "duration", help: null, metric_id: "tcp", default: "30s" },
    ],
  },
];

function makeHistory(target: string, metric: string): HistoryEntry[] {
  const rows: HistoryEntry[] = [];
  for (let i = 0; i < 12; i++) {
    const at = iso((i + 1) * 30_000);
    if (target === "nas-backup" && metric === "disk_space") {
      const pct = Math.round((86 - i * 0.2) * 10) / 10;
      rows.push({
        at,
        outcome: pct >= 85 ? "degraded" : "up",
        status: null,
        reason: pct >= 85 ? `/mnt/backups is ${pct}% full` : null,
        latency_ms: 22 + (i % 5),
        samples: { used_pct: pct, hours_to_full: Math.round((14 + i * 0.25) * 10) / 10 },
      });
    } else if (target === "redis-cache") {
      rows.push({
        at,
        outcome: "down",
        status: null,
        reason: "connection refused on 10.10.20.14:6379",
        latency_ms: null,
        samples: {},
      });
    } else {
      rows.push({
        at,
        outcome: "up",
        status: target.includes("example.com") ? 200 : null,
        reason: null,
        latency_ms: 36 + (i % 9),
        samples: { latency_ms: 36 + (i % 9), ttfb_ms: 32 + (i % 7) },
      });
    }
  }
  return rows;
}

function makeTargetUptime(target: string): TargetUptime {
  const entry = UPTIME.find((u) => u.target === target);
  const pct24 = entry?.windows["24h"].pct ?? 100;
  const pct7 = entry?.windows["7d"].pct ?? 100;
  const pct30 = entry?.windows["30d"].pct ?? 100;
  return {
    windows: {
      "24h": { pct: pct24, measured_secs: 86_400, down_secs: Math.round((100 - pct24) * 864) },
      "7d": { pct: pct7, measured_secs: 604_800, down_secs: Math.round((100 - pct7) * 6048) },
      "30d": { pct: pct30, measured_secs: 2_592_000, down_secs: Math.round((100 - pct30) * 25920) },
    },
  };
}

function makeTargetConfig(name: string): TargetConfigView {
  const t = TARGETS.find((x) => x.name === name) ?? TARGETS[0];
  return {
    name: t.name,
    url: t.kind === "url" ? t.address : "",
    url_redacted: false,
    kind: t.kind,
    host: t.kind === "host" ? t.address.split(":")[0] : null,
    port: t.kind === "host" && t.address.includes(":") ? Number(t.address.split(":")[1]) : null,
    ping_path: t.kind === "heartbeat" ? "/ping/showcase-token-example" : null,
    interval: null,
    timeout: null,
    connect_timeout: null,
    degraded_above: null,
    expect_status: null,
    failure_threshold: null,
    recovery_threshold: null,
    degraded_threshold: null,
    alert_cooldown: null,
    scope:
      t.name === "media-app"
        ? { guest: "pve1/ct/101", exporter: "nas-backup", units: ["media.service"], containers: ["media-app"] }
        : t.name === "redis-cache"
        ? { guest: null, exporter: "nas-backup", units: ["redis.service"], containers: [] }
        : null,
    settings: {},
  };
}

const origFetch = window.fetch.bind(window);

window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
  const rawUrl = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
  const url = new URL(rawUrl, window.location.origin);
  const path = url.pathname;
  const method = (init?.method ?? "GET").toUpperCase();

  if (!path.startsWith("/api/")) {
    return origFetch(input, init);
  }

  if (path === "/api/ready") {
    return jsonResponse({ status: "ready", store: "ok", tasks: { running: 14, stopped: 0 }, targets_not_running: 0 });
  }
  if (path === "/api/status") {
    return jsonResponse(TARGETS);
  }
  if (path === "/api/targets" && method === "GET") {
    return jsonResponse(TARGETS.map(({ metrics: _m, ...cfg }) => cfg));
  }
  if (path === "/api/incidents" && method === "GET") {
    return jsonResponse(INCIDENTS);
  }
  if (path === "/api/incidents/answer" && method === "POST") {
    const body = JSON.parse(String(init?.body ?? "{}")) as AnswerInput;
    const hit = INCIDENTS.find(
      (i) => i.target === body.target_id && i.plugin === body.plugin && i.metric === body.metric,
    );
    const updated: IncidentCauseView = {
      ...(hit?.cause ?? { cause: "clean_stop", pending: false, evidence: [], changes: [], also_down: [], answer: null }),
      cause: body.answer === "planned" ? "planned" : "clean_stop",
      answer: { answer: body.answer, by: body.answered_by || "ops", at: new Date().toISOString() },
    };
    if (hit) hit.cause = updated;
    return jsonResponse(updated);
  }
  if (path === "/api/timeline") {
    return jsonResponse(makeTimeline(url.searchParams.get("range") ?? "24h"));
  }
  if (path === "/api/uptime") {
    return jsonResponse(UPTIME);
  }
  if (path === "/api/signals") {
    return jsonResponse(SIGNALS);
  }
  if (path === "/api/reports") {
    return jsonResponse(REPORTS);
  }
  if (path === "/api/silences" && method === "GET") {
    return jsonResponse(silences);
  }
  if (path === "/api/silences" && method === "POST") {
    const body = JSON.parse(String(init?.body ?? "{}"));
    const created: SilenceView = {
      id: nextSilenceId++,
      target: body.target ?? null,
      starts_at: new Date().toISOString(),
      ends_at: new Date(Date.now() + HOUR).toISOString(),
      reason: body.reason ?? null,
      status: "active",
    };
    silences = [...silences, created];
    return jsonResponse(created, 201);
  }
  if (path.startsWith("/api/silences/") && method === "DELETE") {
    const id = Number(path.split("/").pop());
    silences = silences.filter((s) => s.id !== id);
    return new Response(null, { status: 204 });
  }
  if (path === "/api/settings" && method === "GET") {
    return jsonResponse(settingsState);
  }
  if (path === "/api/settings" && method === "PUT") {
    const body = JSON.parse(String(init?.body ?? "{}")) as {
      timeout?: string;
      failure_threshold?: number;
      recovery_threshold?: number;
      degraded_threshold?: number;
      alert_cooldown?: string;
      webhook_follow_ups?: boolean;
    };
    settingsState = {
      ...settingsState,
      defaults: {
        ...settingsState.defaults,
        timeout: body.timeout ?? settingsState.defaults.timeout,
        failure_threshold: body.failure_threshold ?? settingsState.defaults.failure_threshold,
        recovery_threshold: body.recovery_threshold ?? settingsState.defaults.recovery_threshold,
        degraded_threshold: body.degraded_threshold ?? settingsState.defaults.degraded_threshold,
        alert_cooldown: body.alert_cooldown ?? settingsState.defaults.alert_cooldown,
      },
      webhook_follow_ups: body.webhook_follow_ups ?? settingsState.webhook_follow_ups,
    };
    return new Response(null, { status: 204 });
  }
  if (path === "/api/plugins") {
    return jsonResponse(PLUGINS);
  }
  if (path === "/api/notifiers/test" && method === "POST") {
    return jsonResponse([
      { kind: "webhook", host: "hooks.example.com", ok: true, error: null },
      { kind: "email", host: "smtp.example.com", ok: true, error: null },
    ]);
  }

  const targetMatch = /^\/api\/targets\/([^/]+)\/([^/]+)$/.exec(path);
  if (targetMatch) {
    const targetName = decodeURIComponent(targetMatch[1]);
    const sub = targetMatch[2];
    if (sub === "uptime") return jsonResponse(makeTargetUptime(targetName));
    if (sub === "config") return jsonResponse(makeTargetConfig(targetName));
    if (sub === "series") {
      return jsonResponse(
        makeSeries(
          targetName,
          url.searchParams.get("sample") ?? "latency_ms",
          url.searchParams.get("range") ?? "24h",
        ),
      );
    }
    if (sub === "history") {
      return jsonResponse(makeHistory(targetName, url.searchParams.get("metric") ?? "uptime"));
    }
    if (sub === "signals") {
      return jsonResponse(SIGNALS.filter((s) => s.target === targetName));
    }
    if (sub === "analysts") {
      const t = TARGETS.find((x) => x.name === targetName);
      const list: AnalystStatusEntry[] =
        t?.kind === "url"
          ? [{ plugin: "web-vitals", analyst: "baseline", status: { state: "ready" } }]
          : [];
      return jsonResponse(list);
    }
  }

  return jsonResponse({ error: `unhandled showcase route: ${method} ${path}` }, 404);
};

const root = document.getElementById("app");
if (!root) throw new Error("missing #app");
renderApp(root);
