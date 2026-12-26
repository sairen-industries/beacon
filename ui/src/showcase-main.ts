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
        metric: "perf",
        state: "up",
        since: iso(30 * 24 * HOUR),
        last_probe_at: iso(14_000),
        last_outcome: "up",
        last_latency_ms: 19,
        samples: {
          dns_ms: 2,
          connect_ms: 5,
          tls_ms: 9,
          ttfb_ms: 14,
          transfer_ms: 3,
          total_ms: 33,
          bytes: 12_840,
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
  {
    name: "pve-node-01",
    address: "10.10.20.10:9100",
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
        metric: "cpu",
        state: "up",
        since: iso(28 * 24 * HOUR),
        last_probe_at: iso(7_000),
        last_outcome: "up",
        last_latency_ms: 11,
        samples: { cpu_pct: 22.4 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "cpu_pct", unit: "percent", label: "CPU busy" }],
      },
      {
        plugin: "host",
        metric: "memory",
        state: "up",
        since: iso(28 * 24 * HOUR),
        last_probe_at: iso(7_000),
        last_outcome: "up",
        last_latency_ms: 11,
        samples: { used_pct: 61.8, available_bytes: 25_600_000_000 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "used_pct", unit: "percent", label: "Memory used" }],
      },
      {
        plugin: "host",
        metric: "disk_space",
        state: "up",
        since: iso(28 * 24 * HOUR),
        last_probe_at: iso(7_000),
        last_outcome: "up",
        last_latency_ms: 11,
        samples: { used_pct: 48.2 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "used_pct", unit: "percent", label: "Disk used" }],
      },
      {
        plugin: "host",
        metric: "disk_io",
        state: "up",
        since: iso(28 * 24 * HOUR),
        last_probe_at: iso(7_000),
        last_outcome: "up",
        last_latency_ms: 11,
        samples: { busy_pct: 6.4 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "busy_pct", unit: "percent", label: "Disk I/O busy" }],
      },
      {
        plugin: "host",
        metric: "service",
        state: "up",
        since: iso(28 * 24 * HOUR),
        last_probe_at: iso(7_000),
        last_outcome: "up",
        last_latency_ms: 11,
        samples: { running: 6, expected: 6 },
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
        since: iso(28 * 24 * HOUR),
        last_probe_at: iso(7_000),
        last_outcome: "up",
        last_latency_ms: 11,
        samples: { scrape_ms: 11, series: 2180 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "scrape_ms", unit: "ms", label: "Scrape time" }],
      },
    ],
  },
  {
    name: "app-server-01",
    address: "10.10.20.22:9100",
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
        metric: "cpu",
        state: "up",
        since: iso(16 * 24 * HOUR),
        last_probe_at: iso(9_000),
        last_outcome: "up",
        last_latency_ms: 15,
        samples: { cpu_pct: 18.7 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "cpu_pct", unit: "percent", label: "CPU busy" }],
      },
      {
        plugin: "host",
        metric: "memory",
        state: "up",
        since: iso(16 * 24 * HOUR),
        last_probe_at: iso(9_000),
        last_outcome: "up",
        last_latency_ms: 15,
        samples: { used_pct: 44.3, available_bytes: 9_100_000_000 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "used_pct", unit: "percent", label: "Memory used" }],
      },
      {
        plugin: "host",
        metric: "disk_space",
        state: "up",
        since: iso(16 * 24 * HOUR),
        last_probe_at: iso(9_000),
        last_outcome: "up",
        last_latency_ms: 15,
        samples: { used_pct: 37.9, hours_to_full: 420 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "used_pct", unit: "percent", label: "Disk used" }],
      },
      {
        plugin: "host",
        metric: "disk_io",
        state: "up",
        since: iso(16 * 24 * HOUR),
        last_probe_at: iso(9_000),
        last_outcome: "up",
        last_latency_ms: 15,
        samples: { busy_pct: 4.1 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "busy_pct", unit: "percent", label: "Disk I/O busy" }],
      },
      {
        plugin: "host",
        metric: "service",
        state: "up",
        since: iso(16 * 24 * HOUR),
        last_probe_at: iso(9_000),
        last_outcome: "up",
        last_latency_ms: 15,
        samples: { running: 5, expected: 5 },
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
        since: iso(16 * 24 * HOUR),
        last_probe_at: iso(9_000),
        last_outcome: "up",
        last_latency_ms: 15,
        samples: { scrape_ms: 15, series: 1690 },
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "scrape_ms", unit: "ms", label: "Scrape time" }],
      },
    ],
  },
];

/// All-nominal variant for `#/display?state=healthy` showcase & visual QA.
const HEALTHY_TARGETS: TargetStatus[] = TARGETS.map((t) => {
  const mapped = t.metrics.map((m) => {
    if (t.name === "redis-cache" && m.metric === "tcp") {
      return { ...m, state: "up", last_outcome: "up", last_latency_ms: 3, samples: { latency_ms: 3 }, last_reason: null, since: iso(6 * 24 * HOUR) };
    }
    if (t.name === "redis-cache" && m.metric === "service") {
      return { ...m, state: "up", last_outcome: "up", samples: { running: 2, expected: 2 }, last_reason: null, since: iso(6 * 24 * HOUR) };
    }
    if (t.name === "media-app" && m.metric === "uptime") {
      return { ...m, state: "up", last_outcome: "up", last_latency_ms: 28, samples: { latency_ms: 28 }, last_reason: null, since: iso(3 * HOUR) };
    }
    if (t.name === "nas-backup" && m.metric === "disk_space") {
      return { ...m, state: "up", last_outcome: "up", samples: { used_pct: 62.4 }, last_reason: null, since: iso(12 * 24 * HOUR) };
    }
    return m;
  });
  if (t.name === "media-app") {
    mapped.push({
      plugin: "web-vitals",
      metric: "perf",
      state: "up",
      since: iso(3 * HOUR),
      last_probe_at: iso(15_000),
      last_outcome: "up",
      last_latency_ms: 28,
      samples: {
        dns_ms: 3,
        connect_ms: 6,
        tls_ms: 11,
        ttfb_ms: 22,
        transfer_ms: 4,
        total_ms: 46,
        bytes: 24_110,
      },
      last_reason: null,
      beacon_fault_since: null,
      declared_samples: [
        { name: "ttfb_ms", unit: "ms", label: "TTFB" },
        { name: "total_ms", unit: "ms", label: "Total" },
      ],
    });
  }
  return { ...t, metrics: mapped };
});

const HEALTHY_INCIDENTS: IncidentView[] = [
  {
    kind: "incident",
    target: "media-app",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: iso(3 * HOUR + 6 * MIN),
    ended_at: iso(3 * HOUR),
    worst: "down",
    reason: "connection timed out after 10s",
    cause: {
      cause: "planned",
      pending: false,
      evidence: ["proxmox: CT 101 shut down by ops@pam"],
      changes: [
        {
          at: iso(3 * HOUR + 6 * MIN),
          source: "proxmox",
          action: "shutdown",
          actor: "ops@pam",
          summary: "CT 101 shut down by ops@pam",
        },
      ],
      also_down: [],
      answer: { answer: "planned", by: "ops, web", at: iso(3 * HOUR + 4 * MIN) },
    },
  },
  {
    kind: "incident",
    target: "api.example.com",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: iso(9 * HOUR + 7 * MIN),
    ended_at: iso(9 * HOUR),
    worst: "down",
    reason: "HTTP 502 Bad Gateway",
    cause: {
      cause: "planned",
      pending: false,
      evidence: ["docker: container api-gateway stopped cleanly (SIGTERM)"],
      changes: [
        {
          at: iso(9 * HOUR + 7 * MIN),
          source: "docker",
          action: "stop",
          actor: "deploy-bot",
          summary: "api-gateway container restarted for v2.4.1 rollout",
        },
      ],
      also_down: [],
      answer: { answer: "planned", by: "ops, web", at: iso(9 * HOUR + 2 * MIN) },
    },
  },
  {
    kind: "incident",
    target: "redis-cache",
    plugin: "network",
    metric: "tcp",
    started_at: iso(38 * HOUR + 4 * MIN),
    ended_at: iso(38 * HOUR),
    worst: "down",
    reason: "connection refused on 10.10.20.14:6379",
    cause: {
      cause: "crash",
      pending: false,
      evidence: ["docker: container redis-cache exited 137, no stop requested"],
      changes: [
        {
          at: iso(38 * HOUR + 4 * MIN),
          source: "systemd",
          action: "kill:SIGKILL",
          actor: null,
          summary: "redis.service entered failed state (oom-kill)",
        },
      ],
      also_down: [],
      answer: null,
    },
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
        "docker: container redis-cache exited 137, no stop requested",
        "host exporter reported memory 99.4% immediately prior",
      ],
      changes: [
        {
          at: iso(18 * MIN + 4_000),
          source: "systemd",
          action: "kill:SIGKILL",
          actor: null,
          summary: "redis.service entered failed state (oom-kill)",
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

/// Deterministic seeded PRNG (mulberry32) so showcase telemetry looks like
/// genuine jittery homelab probes — never periodic sine waves.
function seededRng(seedStr: string): () => number {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < seedStr.length; i++) {
    h ^= seedStr.charCodeAt(i);
    h = Math.imul(h, 16777619) >>> 0;
  }
  return () => {
    h = (h + 0x6d2b79f5) >>> 0;
    let t = Math.imul(h ^ (h >>> 15), 1 | h);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function makeSeries(
  target: string,
  sample: string,
  range: string,
  healthy: boolean,
): SeriesResponse {
  const spanMs = range === "30d" ? 30 * 24 * HOUR : range === "7d" ? 7 * 24 * HOUR : 24 * HOUR;
  const count = 48;
  const bucketSecs = Math.round(spanMs / 1000 / count);
  const rand = seededRng(`${target}:${sample}:${range}:${healthy ? "ok" : "fault"}`);
  const points: SeriesPointView[] = [];

  // Mean-reverting random walk state for organic telemetry jitter.
  let drift = 0;
  for (let i = 0; i < count; i++) {
    const t = i / (count - 1);
    const at = new Date(NOW - spanMs + i * bucketSecs * 1000).toISOString();
    const u = rand() - 0.5;
    const micro = (rand() - 0.5) * 2;
    drift = drift * 0.62 + u * 0.9;

    let base = 24;
    let spread = 3;

    if (sample === "used_pct" && target === "nas-backup") {
      // Realistic backup write bursts climbing from 64% to 86% (or steady ~62% when healthy).
      if (healthy) {
        base = 59.8 + t * 2.6 + drift * 0.5 + (i % 11 === 0 ? 0.4 : 0);
        spread = 0.3;
      } else {
        const burst = i >= 14 && i <= 22 ? 2.4 : i >= 34 ? 3.2 : 0;
        base = 64.0 + t * 18.8 + burst + micro * 0.35;
        if (i === count - 1) base = 86.0;
        spread = 0.4;
      }
    } else if (sample === "hours_to_full" && target === "nas-backup") {
      base = Math.max(12, 38 - t * 24 + micro * 0.6);
      spread = 1.0;
    } else if (sample === "cpu_pct") {
      if (target === "nas-backup") {
        // Backup compression bursts + realistic CPU floor around 28-36%.
        const burst = i === 11 || i === 12 ? 12 : i >= 36 && i <= 40 ? 9 : 0;
        base = 27.5 + drift * 7.5 + micro * 2.8 + burst;
        if (i === count - 1) base = 34.2;
        spread = 4.5;
      } else if (target === "pve-node-01") {
        // Hypervisor steady ~19-26% with occasional VM task spike.
        const spike = i === 18 ? 11 : i === 33 ? 8 : 0;
        base = 21.0 + drift * 5.2 + micro * 2.1 + spike;
        if (i === count - 1) base = 22.4;
        spread = 3.2;
      } else {
        // app-server-01 light load ~14-23% with brief request bursts.
        const spike = i === 9 ? 7 : i === 27 ? 9 : i === 42 ? 5 : 0;
        base = 17.5 + drift * 4.4 + micro * 1.9 + spike;
        if (i === count - 1) base = 18.7;
        spread = 2.8;
      }
    } else if (target === "api.example.com") {
      // Public API ~38-46 ms with occasional organic traffic bump.
      const bump = i === 29 ? 14 : i === 30 ? 18 : i === 14 ? 7 : 0;
      base = 41.5 + drift * 4.2 + micro * 2.4 + bump;
      if (i === count - 1) base = 42;
      spread = 4.2;
    } else if (target === "docs.example.com") {
      // Static docs edge ~16-22 ms with subtle jitter.
      const bump = i === 21 ? 5 : 0;
      base = 18.8 + drift * 2.3 + micro * 1.4 + bump;
      if (i === count - 1) base = 19;
      spread = 2.0;
    } else if (target === "app-server-01") {
      // Local host exporter ~12-18 ms.
      const bump = i === 16 ? 4 : i === 38 ? 3 : 0;
      base = 14.8 + drift * 2.1 + micro * 1.3 + bump;
      if (i === count - 1) base = 15;
      spread = 1.6;
    } else if (target === "pve-node-01") {
      // Hypervisor LAN scrape ~9-13 ms.
      const bump = i === 24 ? 3.5 : 0;
      base = 10.8 + drift * 1.4 + micro * 0.9 + bump;
      if (i === count - 1) base = 11;
      spread = 1.2;
    } else if (target === "nas-backup") {
      // NAS LAN scrape ~20-27 ms.
      const bump = i === 32 ? 6 : 0;
      base = 23.2 + drift * 2.6 + micro * 1.5 + bump;
      if (i === count - 1) base = 24;
      spread = 2.2;
    } else if (target === "media-app") {
      if (healthy) {
        const bump = i === 19 ? 8 : 0;
        base = 27.5 + drift * 3.1 + micro * 1.8 + bump;
        if (i === count - 1) base = 28;
      } else {
        // Steady ~27-33 ms then degrading up to ~78 ms right before timeout.
        const ramp = i > 36 ? Math.pow(i - 36, 1.45) * 1.35 : 0;
        base = 28.5 + drift * 2.8 + micro * 1.7 + ramp;
        if (i === count - 1) base = 78;
      }
      spread = 3.0;
    } else if (target === "redis-cache") {
      if (healthy) {
        const bump = i === 31 ? 1.4 : 0;
        base = 2.9 + drift * 0.6 + micro * 0.4 + bump;
        if (i === count - 1) base = 3.0;
      } else {
        // Sub-4 ms LAN Redis spiking to 36 ms under memory pressure right before OOM.
        const spike = i > 38 ? Math.pow(i - 38, 1.55) * 1.05 : 0;
        base = 3.1 + drift * 0.7 + micro * 0.45 + spike;
        if (i === count - 1) base = 36;
      }
      spread = 1.2;
    } else {
      base = 16 + drift * 2.5 + micro * 1.4;
      spread = 2.0;
    }

    const avg = Math.max(0.8, Math.round(base * 10) / 10);
    const min = Math.max(0.4, Math.round((avg - spread) * 10) / 10);
    const max = Math.round((avg + spread * 1.25) * 10) / 10;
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
      {
        name: "pve-node-01",
        metrics: [
          {
            plugin: "host",
            metric: "cpu",
            segments: [{ from, to, state: "up" }],
            faults: [],
            incidents: [],
          },
        ],
      },
      {
        name: "app-server-01",
        metrics: [
          {
            plugin: "host",
            metric: "cpu",
            segments: [{ from, to, state: "up" }],
            faults: [],
            incidents: [],
          },
        ],
      },
    ],
  };
}

function makeHealthyTimeline(range: string): TimelineResponse {
  const spanMs = range === "30d" ? 30 * 24 * HOUR : range === "7d" ? 7 * 24 * HOUR : 24 * HOUR;
  const from = iso(spanMs);
  const to = iso(0);
  return {
    range,
    from,
    to,
    targets: HEALTHY_TARGETS.map((t) => ({
      name: t.name,
      metrics: [
        {
          plugin: t.metrics[0].plugin,
          metric: t.metrics[0].metric,
          segments:
            t.name === "media-app"
              ? [
                  { from, to: iso(3 * HOUR + 6 * MIN), state: "up" },
                  { from: iso(3 * HOUR + 6 * MIN), to: iso(3 * HOUR), state: "down" },
                  { from: iso(3 * HOUR), to, state: "up" },
                ]
              : [{ from, to, state: "up" }],
          faults: [],
          incidents: t.name === "media-app" ? [{ started_at: iso(3 * HOUR + 6 * MIN), cause: "planned" }] : [],
        },
      ],
    })),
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
  {
    target: "nightly-backup",
    plugin: "heartbeat",
    metric: "check_in",
    windows: {
      "24h": { up: 24, counted: 24, pct: 100 },
      "7d": { up: 168, counted: 168, pct: 100 },
      "30d": { up: 720, counted: 720, pct: 100 },
    },
  },
  {
    target: "pve-node-01",
    plugin: "host",
    metric: "exporter",
    windows: {
      "24h": { up: 2880, counted: 2880, pct: 100 },
      "7d": { up: 20160, counted: 20160, pct: 100 },
      "30d": { up: 86400, counted: 86400, pct: 100 },
    },
  },
  {
    target: "app-server-01",
    plugin: "host",
    metric: "exporter",
    windows: {
      "24h": { up: 2880, counted: 2880, pct: 100 },
      "7d": { up: 20160, counted: 20160, pct: 100 },
      "30d": { up: 86400, counted: 86400, pct: 100 },
    },
  },
];

const HEALTHY_UPTIME: UptimeEntry[] = HEALTHY_TARGETS.map((t) => ({
  target: t.name,
  plugin: t.metrics[0].plugin,
  metric: t.metrics[0].metric,
  windows: {
    "24h": { up: t.name === "media-app" ? 2868 : 2880, counted: 2880, pct: t.name === "media-app" ? 99.58 : 100 },
    "7d": { up: 20148, counted: 20160, pct: t.name === "media-app" ? 99.94 : 100 },
    "30d": { up: 86388, counted: 86400, pct: t.name === "media-app" ? 99.99 : 100 },
  },
}));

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
        ? { guest: "pve1/ct/101", node: null, exporter: "nas-backup", units: ["media.service"], containers: ["media-app"] }
        : t.name === "redis-cache"
        ? { guest: null, node: null, exporter: "nas-backup", units: ["redis.service"], containers: [] }
        : null,
    settings: {},
  };
}

const origFetch = window.fetch.bind(window);

function isHealthyShowcase(): boolean {
  return window.location.hash.includes("state=healthy") || window.location.search.includes("state=healthy");
}

window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
  const rawUrl = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
  const url = new URL(rawUrl, window.location.origin);
  const path = url.pathname;
  const method = (init?.method ?? "GET").toUpperCase();
  const healthy = isHealthyShowcase();

  if (!path.startsWith("/api/")) {
    return origFetch(input, init);
  }

  if (path === "/api/ready") {
    return jsonResponse({ status: "ready", store: "ok", tasks: { running: 18, stopped: 0 }, targets_not_running: 0 });
  }
  if (path === "/api/status") {
    return jsonResponse(healthy ? HEALTHY_TARGETS : TARGETS);
  }
  if (path === "/api/targets" && method === "GET") {
    return jsonResponse((healthy ? HEALTHY_TARGETS : TARGETS).map(({ metrics: _m, ...cfg }) => cfg));
  }
  if (path === "/api/incidents" && method === "GET") {
    return jsonResponse(healthy ? HEALTHY_INCIDENTS : INCIDENTS);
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
    const r = url.searchParams.get("range") ?? "24h";
    return jsonResponse(healthy ? makeHealthyTimeline(r) : makeTimeline(r));
  }
  if (path === "/api/uptime") {
    return jsonResponse(healthy ? HEALTHY_UPTIME : UPTIME);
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
  if (path === "/api/targets/probe-exporter" && method === "POST") {
    const body = JSON.parse(String(init?.body ?? "{}")) as { host?: string };
    const host = body.host ?? "";
    if (host === "nas-backup" || host === "10.10.20.40") {
      return jsonResponse({
        found: true,
        url: `http://${host}:9100/metrics`,
        platform: "node_exporter",
        has_services: true,
      });
    }
    return jsonResponse({ found: false, url: null, platform: null, has_services: false });
  }
  if (path === "/api/targets/probe-url" && method === "POST") {
    const body = JSON.parse(String(init?.body ?? "{}")) as { url?: string };
    const raw = (body.url ?? "").trim();
    if (/^http:\/\/media\.example\.com\/?$/i.test(raw)) {
      return jsonResponse({
        status: 301,
        redirected: true,
        location: "https://media.example.com/",
        scheme_upgrade: true,
      });
    }
    return jsonResponse({ status: 200, redirected: false, location: null, scheme_upgrade: false });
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
          healthy,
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
