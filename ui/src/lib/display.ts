// Pure data transformations for BEACON's Always-On Wall / NOC Display Mode (`#/display`).
//
// Rationale: determinism and zero-config are BEACON's USP. The display screen
// auto-composes itself strictly from live target, incident, uptime and timeline
// state — no user layout editor or widget picker. Keeping every mode choice,
// metric extraction, uptime rollup and incident summary pure here lets unit
// tests verify every state transition without a DOM.

import type {
  IncidentView,
  MetricStatus,
  TargetStatus,
  TimelineResponse,
  TimelineTarget,
  UptimeEntry,
} from "../api";
import { alsoDownBadge, causeLabel, NO_SCOPE_EVIDENCE } from "./cause";
import { formatValue } from "./format";
import { metricDisplay } from "./metrics";
import { sidebarEntries, worstFirst } from "./sidebar";
import { STATUS_ORDER, type StatusKind, statusKind, worstKind } from "./status";
import { defaultSample } from "./target-page";
import { timeSince } from "./time";
import { rollup } from "./timeline";

/// Which body composition the display screen uses.
export type DisplayMode = "empty" | "fault" | "nominal";

/// Fleet-wide counts and 24h availability for the 56px top telemetry header.
export interface FleetSummary {
  total: number;
  byKind: Record<StatusKind, number>;
  allNominal: boolean;
  uptime24hPct: number | null;
}

/// Which metric & sample to plot in a 24h sparkline.
export interface SparkSpec {
  plugin: string;
  metric: string;
  sample: string;
  label: string;
}

/// One active fault / degraded target for the Cause Verifier forensic timeline.
export interface FaultSpotlightItem {
  target: string;
  address: string;
  kind: "down" | "unmeasured" | "degraded";
  since: string | null;
  duration: string;
  reason: string | null;
  source: string;
  verdictLabel: string;
  verdictPending: boolean;
  verdictTone: "down" | "degraded" | "unmeasured" | "neutral";
  terminalLines: string[];
  alsoDown: { text: string; recovered: boolean } | null;
  /// Populated for degraded/down host disk_space targets so the Scope & card can
  /// plot a disk exhaustion forecast.
  diskUsedPct: number | null;
  hoursToFull: number | null;
  forecastBadge: string | null;
  latencyMs: number | null;
  spark: SparkSpec | null;
}

/// Visual tone for a host's outer disk ring.
export type DiskRingTone = "normal" | "warn" | "down";

/// Extracted host resource telemetry for any target with `host` exporter metrics.
export interface HostTelemetry {
  name: string;
  address: string;
  kind: StatusKind;
  cpuPct: number | null;
  memPct: number | null;
  memAvailLabel: string | null;
  diskPct: number | null;
  diskState: StatusKind | null;
  diskTone: DiskRingTone;
  hoursToFull: number | null;
  forecastLabel: string | null;
  forecastUrgent: boolean;
  diskIoPct: number | null;
  scrapeMs: number | null;
  servicesRunning: number | null;
  servicesExpected: number | null;
  cpuSpark: SparkSpec | null;
  diskSpark: SparkSpec | null;
}

/// One target row for the 24H Availability Matrix.
export interface EndpointRow {
  name: string;
  address: string;
  targetKind: string;
  statusKind: StatusKind;
  isHeartbeat: boolean;
  heartbeatBadge: string | null;
  reason: string | null;
  diskPct: number | null;
  latencyMs: number | null;
  tlsDays: number | null;
  uptime24hPct: number | null;
  spark: SparkSpec | null;
  timeline: TimelineTarget | null;
}

/// One resolved incident row for Healthy-mode Cause Verifier timeline.
export interface RecentIncidentItem {
  ago: string;
  target: string;
  source: string;
  verdict: string;
  verdictTone: "down" | "degraded" | "neutral";
  detail: string;
}

/// One certificate expiry or scheduled heartbeat entry for the Readiness Footer.
export interface CertOrJobItem {
  kind: "tls" | "domain" | "heartbeat";
  target: string;
  badge: string;
  detail: string;
  daysRemaining: number | null;
  tone: "up" | "degraded" | "down" | "neutral";
  sortKey: number;
}

/// One card in the 4-slot Center Hero KPI Strip.
export interface HeroKpiSlot {
  label: string;
  value: string;
  unit?: string;
  sub: string;
  tone: "up" | "cyan" | "warn" | "down" | "neutral";
}

/// Complete data for the 4-card Hero KPI Strip + 30d top-right chip.
export interface FleetKpiStrip {
  avail24hPct: number | null;
  uptime30dPct: number | null;
  medianLatencyMs: number | null;
  p95LatencyMs: number | null;
  slots: [HeroKpiSlot, HeroKpiSlot, HeroKpiSlot, HeroKpiSlot];
}

/// One row of the HTTP Timing Waterfall (`04 //`).
export interface HttpWaterfallRow {
  target: string;
  dnsMs: number;
  connectMs: number;
  tlsMs: number;
  ttfbMs: number;
  transferMs: number;
  totalMs: number;
  tlsDays: number | null;
}

/// One bucket of the 44-slot 24h availability heatmap.
export interface HeatmapBucket {
  index: number;
  kind: StatusKind;
}

/// Semantic trace tone for the Center Telemetry Scope (`02 //`).
export type ScopeTraceTone = "cyan" | "teal" | "silver" | "amber" | "crimson";

/// One trace requested for the single-unit Center Telemetry Scope.
export interface ScopeTraceSpec {
  target: string;
  label: string;
  spark: SparkSpec;
  tone: ScopeTraceTone;
  /// Optional override callout text (e.g. `TIMEOUT`, `REFUSED`, or `+14H 100%`).
  calloutOverride?: string;
  /// When set, draws a dashed linear projection from last sample to `toPct` (100%).
  projected?: { toPct: number; hoursToFull: number };
}

/// Deterministic selection for `02 //` Center Telemetry Scope (strictly single-unit Y-axis).
export type ScopeModeKind = "disk_forecast" | "fault_latency" | "fleet_cpu" | "fleet_latency";

export interface ScopeSelection {
  kind: ScopeModeKind;
  title: string;
  unit: "%" | "ms";
  range: "24h";
  threshold?: { value: number; label: string };
  traces: ScopeTraceSpec[];
}

/// Bottom 40px event strip content.
export interface LastIncidentSummary {
  hasIncident: boolean;
  label: string;
  ago: string;
  target: string;
  verdict: string;
  detail: string;
  emptyText: string;
}

/// Decide the display layout strictly from live target health.
export function selectDisplayMode(targets: TargetStatus[]): DisplayMode {
  if (targets.length === 0) return "empty";
  for (const t of targets) {
    const k = worstKind(t);
    if (k === "down" || k === "unmeasured" || k === "degraded") return "fault";
  }
  return "nominal";
}

/// Compute per-target 24h uptime % from `/api/uptime` entries.
/// Each target takes the minimum 24h `pct` across its measured metrics so a
/// failing check is never masked by a healthy sibling metric.
export function targetUptime24hMap(uptime: UptimeEntry[] | null): Map<string, number> {
  const map = new Map<string, number>();
  if (!uptime) return map;
  for (const entry of uptime) {
    const pct = entry.windows["24h"].pct;
    if (pct === null || !Number.isFinite(pct)) continue;
    const prev = map.get(entry.target);
    if (prev === undefined || pct < prev) {
      map.set(entry.target, pct);
    }
  }
  return map;
}

/// Fleet posture counts and mean 24h availability across measured targets.
export function buildFleetSummary(targets: TargetStatus[], uptime: UptimeEntry[] | null): FleetSummary {
  const byKind = Object.fromEntries(STATUS_ORDER.map((k) => [k, 0])) as Record<StatusKind, number>;
  for (const t of targets) byKind[worstKind(t)] += 1;

  const perTarget = targetUptime24hMap(uptime);
  const measured: number[] = [];
  for (const t of targets) {
    const pct = perTarget.get(t.name);
    if (pct !== undefined) measured.push(pct);
  }
  const uptime24hPct =
    measured.length > 0 ? measured.reduce((sum, v) => sum + v, 0) / measured.length : null;

  return {
    total: targets.length,
    byKind,
    allNominal: targets.length > 0 && byKind.up === targets.length,
    uptime24hPct,
  };
}

/// Format a 24h availability percentage cleanly (`100%`, `99.94%`, `94.2%`).
export function formatUptimePct(pct: number | null): string {
  if (pct === null || !Number.isFinite(pct)) return "—";
  if (pct >= 99.995) return "100%";
  if (pct >= 99) return `${pct.toFixed(2)}%`;
  return `${pct.toFixed(1)}%`;
}

/// Format a disk fill-forecast duration into a tactical badge (`FILLS IN 14H`, `FILLS IN 12D`, `STABLE`).
export function formatFillForecast(hoursToFull: number | null, hasDiskMetric: boolean): {
  label: string | null;
  urgent: boolean;
} {
  if (hoursToFull !== null && Number.isFinite(hoursToFull) && hoursToFull > 0) {
    if (hoursToFull < 72) {
      return { label: `FILLS IN ${Math.max(1, Math.round(hoursToFull))}H`, urgent: hoursToFull <= 48 };
    }
    const days = Math.round(hoursToFull / 24);
    if (days <= 30) {
      return { label: `FILLS IN ${days}D`, urgent: days <= 2 };
    }
    return { label: "STABLE", urgent: false };
  }
  return { label: hasDiskMetric ? "STABLE" : null, urgent: false };
}

/// True when a target is a scheduled heartbeat check (no latency waveform).
export function isHeartbeatTarget(target: TargetStatus): boolean {
  if (target.kind === "heartbeat") return true;
  return target.metrics.length > 0 && target.metrics.every((m) => m.plugin === "heartbeat");
}

/// Format a millisecond latency reading cleanly (`<1 ms`, `2 ms`, `42 ms`).
export function formatLatencyMs(ms: number | null, compact = false): string {
  if (ms === null || !Number.isFinite(ms)) return "—";
  const sep = compact ? "" : " ";
  if (ms < 1) return `<1${sep}ms`;
  return `${Math.round(ms)}${sep}ms`;
}

/// Format a crisp monospace schedule badge for a heartbeat target.
export function formatHeartbeatBadge(target: TargetStatus, _now: number = Date.now()): string {
  const hb = target.metrics.find((m) => m.plugin === "heartbeat");
  const kind = hb ? statusKind(hb) : worstKind(target);
  if (kind === "down") return "OVERDUE";
  if (kind === "degraded") return "LATE CHECK-IN";
  if (kind === "unmeasured") return "UNMEASURED";

  const ageSecs = typeof hb?.samples.age_secs === "number" && Number.isFinite(hb.samples.age_secs)
    ? hb.samples.age_secs
    : null;
  if (ageSecs !== null && ageSecs >= 0) {
    const dur = formatValue(ageSecs, "seconds");
    return `ON SCHEDULE · ${dur} ago`;
  }
  return "ON SCHEDULE";
}

/// Extract live host resource telemetry for every target exposing `host` metrics.
export function extractHostTelemetry(targets: TargetStatus[]): HostTelemetry[] {
  const hosts: HostTelemetry[] = [];
  for (const t of targets) {
    const cpu = t.metrics.find((m) => m.plugin === "host" && m.metric === "cpu");
    const mem = t.metrics.find((m) => m.plugin === "host" && m.metric === "memory");
    const disk = t.metrics.find((m) => m.plugin === "host" && m.metric === "disk_space");
    const io = t.metrics.find((m) => m.plugin === "host" && m.metric === "disk_io");
    const svc = t.metrics.find((m) => m.plugin === "host" && m.metric === "service");
    const exporter = t.metrics.find((m) => m.plugin === "host" && m.metric === "exporter");

    if (!cpu && !mem && !disk) continue;

    const cpuPct = typeof cpu?.samples.cpu_pct === "number" ? cpu.samples.cpu_pct : null;
    const memPct = typeof mem?.samples.used_pct === "number" ? mem.samples.used_pct : null;
    const memAvailBytes =
      typeof mem?.samples.available_bytes === "number" && Number.isFinite(mem.samples.available_bytes)
        ? mem.samples.available_bytes
        : null;
    const memAvailLabel = memAvailBytes !== null ? `${formatValue(memAvailBytes, "bytes")} free` : null;
    const diskPct = typeof disk?.samples.used_pct === "number" ? disk.samples.used_pct : null;
    const hoursToFull = typeof disk?.samples.hours_to_full === "number" ? disk.samples.hours_to_full : null;
    const diskState = disk ? statusKind(disk) : null;
    const diskIoPct = typeof io?.samples.busy_pct === "number" ? io.samples.busy_pct : null;
    const scrapeMs =
      typeof exporter?.samples.scrape_ms === "number" && Number.isFinite(exporter.samples.scrape_ms)
        ? Math.round(exporter.samples.scrape_ms)
        : exporter?.last_latency_ms !== null && exporter?.last_latency_ms !== undefined
          ? Math.round(exporter.last_latency_ms)
          : cpu?.last_latency_ms !== null && cpu?.last_latency_ms !== undefined
            ? Math.round(cpu.last_latency_ms)
            : null;
    const servicesRunning = typeof svc?.samples.running === "number" ? svc.samples.running : null;
    const servicesExpected = typeof svc?.samples.expected === "number" ? svc.samples.expected : null;

    const forecast = formatFillForecast(hoursToFull, disk !== undefined);
    const forecastUrgent = forecast.urgent || diskState === "degraded" || diskState === "down";
    const diskTone: DiskRingTone =
      diskState === "down" || (diskPct !== null && diskPct >= 90)
        ? "down"
        : diskState === "degraded" || forecastUrgent || (diskPct !== null && diskPct >= 75)
          ? "warn"
          : "normal";
    const cpuSpark: SparkSpec | null = cpu
      ? {
          plugin: "host",
          metric: "cpu",
          sample: defaultSample(cpu) ?? "cpu_pct",
          label: `${t.name} CPU trend`,
        }
      : null;
    const diskSpark: SparkSpec | null = disk
      ? {
          plugin: "host",
          metric: "disk_space",
          sample: "used_pct",
          label: `${t.name} disk used`,
        }
      : null;

    hosts.push({
      name: t.name,
      address: t.address,
      kind: worstKind(t),
      cpuPct,
      memPct,
      memAvailLabel,
      diskPct,
      diskState,
      diskTone,
      hoursToFull,
      forecastLabel: forecast.label,
      forecastUrgent,
      diskIoPct,
      scrapeMs,
      servicesRunning,
      servicesExpected,
      cpuSpark,
      diskSpark,
    });
  }
  // Sort worst status first, then highest disk/cpu pressure, then name.
  const rank = (k: StatusKind) => STATUS_ORDER.indexOf(k);
  hosts.sort((a, b) => {
    const dr = rank(a.kind) - rank(b.kind);
    if (dr !== 0) return dr;
    const da = a.diskPct ?? -1;
    const db = b.diskPct ?? -1;
    if (a.forecastUrgent !== b.forecastUrgent) return a.forecastUrgent ? -1 : 1;
    if (Math.abs(db - da) > 10) return db - da;
    return a.name.localeCompare(b.name);
  });
  return hosts;
}

/// Choose the best metric + sample for a target's 24h sparkline.
/// Heartbeat targets never render a sparkline (they use a schedule badge instead).
export function pickSparkSpec(target: TargetStatus, preferredMetric?: MetricStatus): SparkSpec | null {
  if (isHeartbeatTarget(target) && (!preferredMetric || preferredMetric.plugin === "heartbeat")) {
    return null;
  }
  const candidates = preferredMetric ? [preferredMetric, ...target.metrics] : target.metrics;
  const preferredOrder = (m: MetricStatus): number => {
    if (preferredMetric && m === preferredMetric) return 0;
    if (m.plugin === "web-vitals" && m.metric === "uptime") return 1;
    if (m.plugin === "network" && (m.metric === "tcp" || m.metric === "icmp")) return 2;
    if (m.plugin === "host" && m.metric === "exporter") return 3;
    if (m.plugin === "host" && m.metric === "cpu") return 4;
    if (m.plugin === "host" && m.metric === "disk_space") return 5;
    return 10;
  };
  const sorted = [...candidates].sort((a, b) => preferredOrder(a) - preferredOrder(b));
  for (const m of sorted) {
    if (m.plugin === "heartbeat") continue;
    const sampleName = defaultSample(m);
    if (!sampleName) continue;
    const decl = m.declared_samples.find((s) => s.name === sampleName);
    return {
      plugin: m.plugin,
      metric: m.metric,
      sample: sampleName,
      label: `${target.name} ${decl?.label ?? sampleName} 24h trend`,
    };
  }
  return null;
}

/// Pick the best live latency reading (ms) for a target.
export function pickLatencyMs(target: TargetStatus): number | null {
  const primary = target.metrics.find(
    (m) =>
      (m.plugin === "web-vitals" && m.metric === "uptime") ||
      (m.plugin === "network" && (m.metric === "tcp" || m.metric === "icmp")) ||
      (m.plugin === "host" && m.metric === "exporter"),
  );
  if (primary?.last_latency_ms !== null && primary?.last_latency_ms !== undefined) {
    return primary.last_latency_ms;
  }
  for (const m of target.metrics) {
    if (m.last_latency_ms !== null && m.last_latency_ms !== undefined) return m.last_latency_ms;
  }
  return null;
}

/// Find the most relevant active or recent incident for a faulting target.
function matchIncident(target: string, worst: MetricStatus, incidents: IncidentView[] | null): IncidentView | null {
  if (!incidents || incidents.length === 0) return null;
  const matching = incidents.filter((i) => i.target === target && i.kind === "incident");
  if (matching.length === 0) return null;
  // Prefer open incident for the exact metric, then any open incident for the target, then newest.
  return (
    matching.find((i) => i.ended_at === null && i.plugin === worst.plugin && i.metric === worst.metric) ??
    matching.find((i) => i.ended_at === null) ??
    matching[0]
  );
}

/// Build the tactical uppercase verdict label for a Cause Verifier diagnosis.
function tacticalVerdict(incident: IncidentView | null, kind: "down" | "unmeasured" | "degraded", hasDiskForecast: boolean): {
  label: string;
  pending: boolean;
  tone: "down" | "degraded" | "unmeasured" | "neutral";
} {
  if (kind === "unmeasured") {
    return { label: "NOT MEASURED", pending: false, tone: "unmeasured" };
  }
  if (kind === "degraded") {
    return { label: hasDiskForecast ? "DISK FORECAST" : "DEGRADED", pending: false, tone: "degraded" };
  }
  const cause = incident?.cause ?? null;
  if (!cause) {
    return { label: "ACTIVE OUTAGE", pending: false, tone: "down" };
  }
  if (cause.pending) {
    return { label: "VERIFYING CAUSE…", pending: true, tone: "neutral" };
  }
  const raw = causeLabel(cause).toUpperCase();
  if (cause.cause === "crash") return { label: "CRASH", pending: false, tone: "down" };
  if (cause.cause === "clean_stop") {
    if (cause.answer?.answer === "planned") return { label: "PLANNED STOP", pending: false, tone: "neutral" };
    if (cause.answer?.answer === "not_planned") return { label: "UNPLANNED STOP", pending: false, tone: "down" };
    return { label: "UNCONFIRMED CLEAN STOP", pending: false, tone: "degraded" };
  }
  if (cause.cause === "planned") return { label: "PLANNED STOP", pending: false, tone: "neutral" };
  return { label: raw, pending: false, tone: "neutral" };
}

/// Extract deterministic Cause Verifier terminal lines (`> source: detail`).
function extractTerminalLines(incident: IncidentView | null, reason: string | null): string[] {
  const lines: string[] = [];
  const cause = incident?.cause ?? null;
  if (cause) {
    // Prefer concrete change events and non-boilerplate evidence lines.
    for (const ch of cause.changes) {
      const text = `${ch.source}: ${ch.summary}`;
      if (!lines.includes(text)) lines.push(text);
    }
    for (const ev of cause.evidence) {
      if (ev.startsWith("Also down: ") || ev.startsWith(NO_SCOPE_EVIDENCE)) continue;
      // Avoid duplicating a change summary already shown verbatim.
      if (lines.some((existing) => existing.includes(ev) || ev.includes(existing))) continue;
      lines.push(ev);
    }
  }
  if (lines.length === 0 && reason) {
    lines.push(reason);
  }
  return lines.slice(0, 2);
}

/// Derive a crisp uppercase verifier source tag (`PROXMOX`, `SYSTEMD`, `DOCKER`,
/// `SYSTEMD / DOCKER`, `PROMETHEUS`, or `PROBE`) from an incident's cause proof.
export function extractCauseSource(
  incident: IncidentView | null | undefined,
  fallbackPlugin?: string,
): string {
  const sources: string[] = [];
  const add = (raw: string) => {
    const lower = raw.toLowerCase();
    let tag: string | null = null;
    if (lower.includes("proxmox")) tag = "PROXMOX";
    else if (lower.includes("systemd")) tag = "SYSTEMD";
    else if (lower.includes("docker")) tag = "DOCKER";
    else if (lower.includes("prometheus") || lower.includes("node_exporter")) tag = "PROMETHEUS";
    if (tag && !sources.includes(tag)) sources.push(tag);
  };

  if (incident?.cause) {
    for (const ch of incident.cause.changes) {
      add(ch.source);
    }
    for (const ev of incident.cause.evidence) {
      const colon = ev.indexOf(":");
      if (colon > 0 && colon <= 24) {
        add(ev.slice(0, colon));
      }
    }
  }

  if (sources.length > 0) {
    return sources.slice(0, 2).join(" / ");
  }
  const plugin = incident?.plugin ?? fallbackPlugin;
  if (plugin === "host") return "PROMETHEUS";
  return "PROBE";
}

/// Build active fault spotlight items for the Cause Verifier forensic timeline.
export function extractFaultItems(
  targets: TargetStatus[],
  incidents: IncidentView[] | null,
  now: number,
): FaultSpotlightItem[] {
  const byName = new Map(targets.map((t) => [t.name, t]));
  const ordered = worstFirst(sidebarEntries(targets, null));
  const items: FaultSpotlightItem[] = [];

  for (const entry of ordered) {
    if (entry.kind !== "down" && entry.kind !== "unmeasured" && entry.kind !== "degraded") continue;
    const t = byName.get(entry.name);
    if (!t) continue;
    const worst = t.metrics.find((m) => statusKind(m) === entry.kind) ?? t.metrics[0];
    if (!worst) continue;

    const since = entry.kind === "unmeasured" ? (worst.beacon_fault_since ?? worst.last_probe_at) : worst.since;
    const duration = timeSince(since, now);
    const reason = worst.last_reason ?? metricDisplay(worst).detail;
    const incident = matchIncident(t.name, worst, incidents);

    const diskMetric =
      worst.plugin === "host" && worst.metric === "disk_space"
        ? worst
        : t.metrics.find((m) => m.plugin === "host" && m.metric === "disk_space" && statusKind(m) === "degraded");
    const diskUsedPct = typeof diskMetric?.samples.used_pct === "number" ? diskMetric.samples.used_pct : null;
    const hoursToFull = typeof diskMetric?.samples.hours_to_full === "number" ? diskMetric.samples.hours_to_full : null;
    const forecast = formatFillForecast(hoursToFull, false);

    const verdict = tacticalVerdict(incident, entry.kind, forecast.label !== null);
    const terminalLines = extractTerminalLines(incident, reason);
    const alsoDown = incident?.cause ? alsoDownBadge(incident.cause.also_down, targets) : null;
    const source = extractCauseSource(incident, worst.plugin);

    items.push({
      target: t.name,
      address: t.address,
      kind: entry.kind,
      since,
      duration,
      reason,
      source,
      verdictLabel: verdict.label,
      verdictPending: verdict.pending,
      verdictTone: verdict.tone,
      terminalLines,
      alsoDown,
      diskUsedPct,
      hoursToFull,
      forecastBadge: forecast.label,
      latencyMs: pickLatencyMs(t),
      spark: pickSparkSpec(t, worst),
    });
  }

  return items;
}

/// Build a concise numeric state readout next to a fault card's sparkline
/// (e.g. `TIMEOUT > 10s · prev 78 ms` or `CONN REFUSED · prev 36 ms`).
export function formatFaultReading(item: FaultSpotlightItem, prevAvg?: number | null): string {
  if (item.latencyMs !== null && Number.isFinite(item.latencyMs)) {
    return `${Math.round(item.latencyMs)} ms`;
  }
  const r = (item.reason ?? "").toLowerCase();
  let state = item.kind === "unmeasured" ? "UNMEASURED" : "NO RESPONSE";
  const timeoutMatch = /timed?\s*out(?:\s+after\s+([0-9.]+s|[0-9]+ms))?/i.exec(item.reason ?? "");
  if (timeoutMatch) {
    state = timeoutMatch[1] ? `TIMEOUT > ${timeoutMatch[1]}` : "TIMEOUT";
  } else if (r.includes("connection refused")) {
    state = "CONN REFUSED";
  } else if (r.includes("dns") || r.includes("resolve")) {
    state = "DNS FAIL";
  } else {
    const httpMatch = /\bHTTP\s+(\d{3})\b/i.exec(item.reason ?? "");
    if (httpMatch) state = `HTTP ${httpMatch[1]}`;
  }
  if (prevAvg !== undefined && prevAvg !== null && Number.isFinite(prevAvg)) {
    return `${state} · prev ${Math.round(prevAvg)} ms`;
  }
  return state;
}

/// Build endpoint & 24h telemetry rows for both Mode A (`03 // 24H FLEET`) and Mode B (`02 // ENDPOINTS & 24H TELEMETRY`).
export function extractEndpointRows(
  targets: TargetStatus[],
  uptime: UptimeEntry[] | null,
  timeline: TimelineResponse | null,
  now: number = Date.now(),
): EndpointRow[] {
  const byName = new Map(targets.map((t) => [t.name, t]));
  const uptimeMap = targetUptime24hMap(uptime);
  const timelineMap = new Map((timeline?.targets ?? []).map((tt) => [tt.name, tt]));
  const ordered = worstFirst(sidebarEntries(targets, null));

  const rows: EndpointRow[] = [];
  for (const entry of ordered) {
    const t = byName.get(entry.name);
    if (!t) continue;
    const isHb = isHeartbeatTarget(t);
    const tlsMetric = t.metrics.find((m) => m.plugin === "web-vitals" && m.metric === "tls");
    const tlsDays =
      typeof tlsMetric?.samples.days_remaining === "number" ? Math.round(tlsMetric.samples.days_remaining) : null;
    const worstMetric = t.metrics.find((m) => statusKind(m) === entry.kind) ?? t.metrics[0];
    const diskMetric = t.metrics.find((m) => m.plugin === "host" && m.metric === "disk_space");
    const diskPct = typeof diskMetric?.samples.used_pct === "number" ? diskMetric.samples.used_pct : null;
    rows.push({
      name: t.name,
      address: t.address,
      targetKind: t.kind,
      statusKind: entry.kind,
      isHeartbeat: isHb,
      heartbeatBadge: isHb ? formatHeartbeatBadge(t, now) : null,
      reason: worstMetric?.last_reason ?? null,
      diskPct,
      latencyMs: pickLatencyMs(t),
      tlsDays,
      uptime24hPct: uptimeMap.get(t.name) ?? null,
      spark: pickSparkSpec(t),
      timeline: timelineMap.get(t.name) ?? null,
    });
  }
  rows.sort((a, b) => {
    const dr = STATUS_ORDER.indexOf(a.statusKind) - STATUS_ORDER.indexOf(b.statusKind);
    if (dr !== 0) return dr;
    const la = a.latencyMs ?? -1;
    const lb = b.latencyMs ?? -1;
    if (la !== lb) return lb - la;
    return a.name.localeCompare(b.name);
  });
  return rows;
}

function incidentVerdict(inc: IncidentView): { label: string; tone: "down" | "degraded" | "neutral" } {
  if (!inc.cause) return { label: "INCIDENT", tone: "neutral" };
  if (inc.cause.pending) return { label: "VERIFYING…", tone: "neutral" };
  if (inc.cause.cause === "planned" || inc.cause.answer?.answer === "planned") {
    return { label: "PLANNED STOP", tone: "neutral" };
  }
  if (inc.cause.cause === "crash") return { label: "CRASH", tone: "down" };
  if (inc.cause.cause === "clean_stop") {
    return inc.cause.answer?.answer === "not_planned"
      ? { label: "UNPLANNED STOP", tone: "down" }
      : { label: "CLEAN STOP", tone: "degraded" };
  }
  return { label: causeLabel(inc.cause).toUpperCase(), tone: "neutral" };
}

/// Extract the last 2–3 resolved diagnosed incidents for Mode B (`03 // RECENT DIAGNOSED INCIDENTS`).
export function extractRecentDiagnosedIncidents(
  incidents: IncidentView[] | null,
  now: number,
  limit = 3,
): RecentIncidentItem[] {
  if (!incidents || incidents.length === 0) return [];
  const resolved = incidents
    .filter((i) => i.kind === "incident" && i.ended_at !== null)
    .slice(0, limit);
  return resolved.map((inc) => {
    const elapsed = timeSince(inc.ended_at ?? inc.started_at, now);
    const v = incidentVerdict(inc);
    const lines = extractTerminalLines(inc, inc.reason);
    return {
      ago: elapsed !== "-" ? `${elapsed} ago` : "-",
      target: inc.target,
      source: extractCauseSource(inc),
      verdict: v.label,
      verdictTone: v.tone,
      detail: lines[0] ?? inc.reason ?? `${inc.plugin}/${inc.metric}`,
    };
  });
}

/// Extract soonest expiring TLS certs, domain expiries, and scheduled heartbeat jobs
/// for Mode B (`04 // CERTIFICATES & JOBS`). Returns empty array when none exist.
export function extractCertsAndJobs(targets: TargetStatus[], now: number = Date.now()): CertOrJobItem[] {
  const items: CertOrJobItem[] = [];
  for (const t of targets) {
    const tls = t.metrics.find((m) => m.plugin === "web-vitals" && m.metric === "tls");
    if (tls && typeof tls.samples.days_remaining === "number" && Number.isFinite(tls.samples.days_remaining)) {
      const days = Math.round(tls.samples.days_remaining);
      const st = statusKind(tls);
      items.push({
        kind: "tls",
        target: t.name,
        badge: `TLS ${days}d`,
        detail: days <= 14 ? "RENEW SOON" : "VALID CERT",
        daysRemaining: days,
        tone: st === "down" ? "down" : st === "degraded" || days <= 14 ? "degraded" : "up",
        sortKey: days,
      });
    }
    const dom = t.metrics.find((m) => m.plugin === "web-vitals" && m.metric === "domain_expiry");
    if (dom && typeof dom.samples.days_remaining === "number" && Number.isFinite(dom.samples.days_remaining)) {
      const days = Math.round(dom.samples.days_remaining);
      const st = statusKind(dom);
      items.push({
        kind: "domain",
        target: t.name,
        badge: `DOM ${days}d`,
        detail: days <= 30 ? "EXPIRING" : "REGISTERED",
        daysRemaining: days,
        tone: st === "down" ? "down" : st === "degraded" || days <= 30 ? "degraded" : "up",
        sortKey: days + 0.5,
      });
    }
    if (isHeartbeatTarget(t)) {
      const st = statusKind(t.metrics[0]);
      items.push({
        kind: "heartbeat",
        target: t.name,
        badge: formatHeartbeatBadge(t, now),
        detail: `EVERY ${t.interval.toUpperCase()}`,
        daysRemaining: null,
        tone: st === "down" ? "down" : st === "degraded" ? "degraded" : "up",
        sortKey: 100_000,
      });
    }
  }
  items.sort((a, b) => a.sortKey - b.sortKey || a.target.localeCompare(b.target));
  return items;
}

/// Format the bottom 40px event strip from `/api/incidents?range=7d`.
/// When `preferResolved` is true (Mode A with active faults already giant on screen),
/// selects the most recent *resolved* incident instead of duplicating an active card,
/// or falls back to a live poll cadence summary when none exist.
export function formatLastIncident(
  incidents: IncidentView[] | null,
  now: number,
  options?: { preferResolved?: boolean; hostCount?: number; targetCount?: number },
): LastIncidentSummary {
  const preferResolved = options?.preferResolved ?? false;
  const fallbackLive =
    preferResolved && options?.targetCount !== undefined
      ? `${options.hostCount ?? 0} HOSTS · ${options.targetCount} TARGETS · LIVE 5S POLL`
      : "NO INCIDENTS IN LAST 7 DAYS · ALL PROBES NOMINAL";
  const label = preferResolved ? "LAST RESOLVED" : "LAST INCIDENT";

  if (!incidents || incidents.length === 0) {
    return {
      hasIncident: false,
      label: preferResolved ? "TELEMETRY" : "LAST INCIDENT",
      ago: "",
      target: "",
      verdict: "",
      detail: "",
      emptyText: fallbackLive,
    };
  }
  const realIncidents = incidents.filter((i) => i.kind === "incident");
  const pool = preferResolved ? realIncidents.filter((i) => i.ended_at !== null) : realIncidents;
  const latest = pool[0] ?? (preferResolved ? undefined : incidents[0]);
  if (!latest) {
    return {
      hasIncident: false,
      label: preferResolved ? "TELEMETRY" : "LAST INCIDENT",
      ago: "",
      target: "",
      verdict: "",
      detail: "",
      emptyText: fallbackLive,
    };
  }

  const refTime = latest.ended_at ?? latest.started_at;
  const elapsed = timeSince(refTime, now);
  const ago = latest.ended_at === null ? `ongoing · ${timeSince(latest.started_at, now)}` : `${elapsed} ago`;

  const v = incidentVerdict(latest);
  const lines = extractTerminalLines(latest, latest.reason);
  const detail = lines[0] ?? latest.reason ?? `${latest.plugin}/${latest.metric}`;

  return {
    hasIncident: true,
    label,
    ago,
    target: latest.target,
    verdict: v.label,
    detail,
    emptyText: fallbackLive,
  };
}

/// Format wall-clock time as `HH:MM:SS` (24-hour, zero-padded, tabular).
export function formatWallClock(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

/// Short uppercase fault code for compact matrix & scope callout badges (`TIMEOUT`, `REFUSED`, `HTTP 502`).
export function shortFaultCode(reason: string | null, kind: StatusKind, diskPct: number | null = null): string {
  if (kind === "degraded" && diskPct !== null && Number.isFinite(diskPct)) {
    return `${Math.round(diskPct)}% FULL`;
  }
  const r = (reason ?? "").toLowerCase();
  if (/timed?\s*out/i.test(r)) return "TIMEOUT";
  if (r.includes("connection refused")) return "REFUSED";
  if (r.includes("dns") || r.includes("resolve")) return "DNS FAIL";
  const httpMatch = /\bHTTP\s+(\d{3})\b/i.exec(reason ?? "");
  if (httpMatch) return `HTTP ${httpMatch[1]}`;
  if (kind === "unmeasured") return "UNMEAS";
  if (kind === "degraded") return "DEGRADED";
  return "DOWN";
}

/// Compute per-target rolling 30d uptime % from `/api/uptime` entries (worst metric per target).
function targetUptime30dMap(uptime: UptimeEntry[] | null): Map<string, number> {
  const map = new Map<string, number>();
  if (!uptime) return map;
  for (const entry of uptime) {
    const pct = entry.windows["30d"].pct;
    if (pct === null || !Number.isFinite(pct)) continue;
    const prev = map.get(entry.target);
    if (prev === undefined || pct < prev) map.set(entry.target, pct);
  }
  return map;
}

/// Compute percentile from a non-empty sorted ascending numeric array.
function percentile(sorted: number[], p: number): number {
  if (sorted.length === 1) return sorted[0];
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return sorted[idx];
}

/// Build the 4-card Center Hero KPI Strip + top-right 30d availability chip.
/// Automatically switches slots 3 & 4 to `MIN TLS EXPIRY` and `30D AVAILABILITY`
/// when `hosts.length === 0` (URL/Heartbeat-only deployment).
export function buildHeroKpis(
  targets: TargetStatus[],
  uptime: UptimeEntry[] | null,
  hosts: HostTelemetry[],
  _now: number = Date.now(),
): FleetKpiStrip {
  const fleet = buildFleetSummary(targets, uptime);

  // Rolling 30d fleet mean availability
  const map30 = targetUptime30dMap(uptime);
  const measured30: number[] = [];
  for (const t of targets) {
    const pct = map30.get(t.name);
    if (pct !== undefined) measured30.push(pct);
  }
  const uptime30dPct =
    measured30.length > 0 ? measured30.reduce((sum, v) => sum + v, 0) / measured30.length : null;

  // Slot 1: 24H Availability
  const faultParts: string[] = [];
  if (fleet.byKind.down > 0) faultParts.push(`${fleet.byKind.down} down`);
  if (fleet.byKind.degraded > 0) faultParts.push(`${fleet.byKind.degraded} degraded`);
  if (fleet.byKind.unmeasured > 0) faultParts.push(`${fleet.byKind.unmeasured} unmeasured`);
  const availSub = fleet.allNominal
    ? `${fleet.total} / ${fleet.total} targets up`
    : faultParts.join(" · ") || `${fleet.byKind.up} / ${fleet.total} up`;
  const availTone: HeroKpiSlot["tone"] =
    fleet.byKind.down > 0 ? "down" : fleet.byKind.degraded > 0 ? "warn" : "up";

  // Slot 2: Median & P95 live latency
  const latencies = targets
    .map((t) => pickLatencyMs(t))
    .filter((v): v is number => v !== null && Number.isFinite(v))
    .sort((a, b) => a - b);
  const medianLatencyMs =
    latencies.length > 0
      ? latencies.length % 2 === 1
        ? latencies[(latencies.length - 1) / 2]
        : (latencies[latencies.length / 2 - 1] + latencies[latencies.length / 2]) / 2
      : null;
  const p95LatencyMs = latencies.length > 0 ? percentile(latencies, 95) : null;
  const offlineCount = fleet.byKind.down + fleet.byKind.unmeasured;
  const latencySub =
    p95LatencyMs !== null
      ? `P95 ${formatLatencyMs(p95LatencyMs, true)} · ${offlineCount > 0 ? `${offlineCount} offline` : "0 drops"}`
      : "no live latency probes";

  let slot3: HeroKpiSlot;
  let slot4: HeroKpiSlot;

  if (hosts.length > 0) {
    // Slot 3: Shortest positive Disk Horizon across monitored hosts
    let nearest: { host: HostTelemetry; hours: number } | null = null;
    for (const h of hosts) {
      if (h.hoursToFull !== null && Number.isFinite(h.hoursToFull) && h.hoursToFull > 0) {
        if (!nearest || h.hoursToFull < nearest.hours) {
          nearest = { host: h, hours: h.hoursToFull };
        }
      }
    }
    if (nearest) {
      const hrs = nearest.hours;
      const value = hrs < 72 ? `${Math.max(1, Math.round(hrs))}h` : `${Math.round(hrs / 24)}d`;
      const urgent = hrs <= 48 || nearest.host.diskState === "degraded" || nearest.host.diskState === "down";
      const pctText = nearest.host.diskPct !== null ? ` @ ${Math.round(nearest.host.diskPct)}%` : "";
      slot3 = {
        label: "DISK HORIZON",
        value,
        sub: urgent ? `${nearest.host.name}${pctText}` : `${nearest.host.name} nearest`,
        tone: nearest.host.diskState === "down" ? "down" : urgent ? "warn" : "up",
      };
    } else {
      slot3 = {
        label: "DISK HORIZON",
        value: "STABLE",
        sub: `${hosts.length} ${hosts.length === 1 ? "host" : "hosts"} nominal`,
        tone: "up",
      };
    }

    // Slot 4: Tracked Services summed across all targets reporting `host/service`
    let running = 0;
    let expected = 0;
    const degradedNames: string[] = [];
    for (const t of targets) {
      const svc = t.metrics.find((m) => m.plugin === "host" && m.metric === "service");
      if (!svc) continue;
      const r = typeof svc.samples.running === "number" ? svc.samples.running : null;
      const e = typeof svc.samples.expected === "number" ? svc.samples.expected : null;
      if (r !== null && e !== null) {
        running += r;
        expected += e;
        if (r < e) degradedNames.push(svc.last_reason ?? `${t.name} degraded`);
      }
    }
    if (expected > 0) {
      const allUp = running >= expected;
      slot4 = {
        label: "TRACKED SERVICES",
        value: `${running}/${expected}`,
        sub: allUp ? "systemd + docker" : degradedNames[0] ?? `${expected - running} service failed`,
        tone: allUp ? "up" : "down",
      };
    } else {
      slot4 = {
        label: "30D AVAILABILITY",
        value: formatUptimePct(uptime30dPct),
        sub: "rolling 30d sla",
        tone: "cyan",
      };
    }
  } else {
    // URL / Heartbeat-only deployment: Slot 3 = MIN TLS (or DOMAIN) EXPIRY, Slot 4 = 30D AVAILABILITY
    let minTls: { target: string; days: number } | null = null;
    let minDomain: { target: string; days: number } | null = null;
    for (const t of targets) {
      const tls = t.metrics.find((m) => m.plugin === "web-vitals" && m.metric === "tls");
      if (tls && typeof tls.samples.days_remaining === "number" && Number.isFinite(tls.samples.days_remaining)) {
        const days = Math.round(tls.samples.days_remaining);
        if (!minTls || days < minTls.days) minTls = { target: t.name, days };
      }
      const dom = t.metrics.find((m) => m.plugin === "web-vitals" && m.metric === "domain_expiry");
      if (dom && typeof dom.samples.days_remaining === "number" && Number.isFinite(dom.samples.days_remaining)) {
        const days = Math.round(dom.samples.days_remaining);
        if (!minDomain || days < minDomain.days) minDomain = { target: t.name, days };
      }
    }
    if (minTls) {
      slot3 = {
        label: "MIN TLS EXPIRY",
        value: `${minTls.days}d`,
        sub: minTls.target,
        tone: minTls.days <= 7 ? "down" : minTls.days <= 14 ? "warn" : "up",
      };
    } else if (minDomain) {
      slot3 = {
        label: "MIN DOMAIN EXPIRY",
        value: `${minDomain.days}d`,
        sub: minDomain.target,
        tone: minDomain.days <= 14 ? "down" : minDomain.days <= 30 ? "warn" : "up",
      };
    } else {
      slot3 = {
        label: "MIN TLS EXPIRY",
        value: "—",
        sub: "no cert or domain checks",
        tone: "neutral",
      };
    }

    slot4 = {
      label: "30D AVAILABILITY",
      value: formatUptimePct(uptime30dPct),
      sub: "rolling 30d sla",
      tone: uptime30dPct !== null && uptime30dPct < 99 ? "warn" : "up",
    };
  }

  return {
    avail24hPct: fleet.uptime24hPct,
    uptime30dPct,
    medianLatencyMs,
    p95LatencyMs,
    slots: [
      {
        label: "24H AVAILABILITY",
        value: formatUptimePct(fleet.uptime24hPct),
        sub: availSub,
        tone: availTone,
      },
      {
        label: "MEDIAN LATENCY",
        value: medianLatencyMs !== null ? (medianLatencyMs < 1 ? "<1" : String(Math.round(medianLatencyMs))) : "—",
        unit: medianLatencyMs !== null ? "ms" : undefined,
        sub: latencySub,
        tone: "cyan",
      },
      slot3,
      slot4,
    ],
  };
}

/// Extract up to `limit` URL targets reporting `web-vitals/perf` phase timings
/// (`dns_ms`, `connect_ms`, `tls_ms`, `ttfb_ms`, optional `transfer_ms`, `total_ms`).
export function extractHttpWaterfalls(
  targets: TargetStatus[],
  limit = 3,
): { rows: HttpWaterfallRow[]; maxTotalMs: number } {
  const rows: HttpWaterfallRow[] = [];
  const num = (v: unknown): number => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : 0);

  for (const t of targets) {
    const perf = t.metrics.find((m) => m.plugin === "web-vitals" && m.metric === "perf");
    if (!perf) continue;
    const s = perf.samples;
    if (typeof s.ttfb_ms !== "number" && typeof s.dns_ms !== "number" && typeof s.connect_ms !== "number") {
      continue;
    }
    const dnsMs = num(s.dns_ms);
    const connectMs = num(s.connect_ms);
    const tlsMs = num(s.tls_ms);
    const ttfbMs = num(s.ttfb_ms);
    const transferMs = num(s.transfer_ms);
    const phaseSum = dnsMs + connectMs + tlsMs + ttfbMs + transferMs;
    const totalMs = num(s.total_ms) > 0 ? Math.max(num(s.total_ms), phaseSum) : phaseSum;
    if (totalMs <= 0) continue;

    const tlsMetric = t.metrics.find((m) => m.plugin === "web-vitals" && m.metric === "tls");
    const tlsDays =
      typeof tlsMetric?.samples.days_remaining === "number" && Number.isFinite(tlsMetric.samples.days_remaining)
        ? Math.round(tlsMetric.samples.days_remaining)
        : null;

    rows.push({
      target: t.name,
      dnsMs,
      connectMs,
      tlsMs,
      ttfbMs,
      transferMs,
      totalMs,
      tlsDays,
    });
  }

  rows.sort((a, b) => b.totalMs - a.totalMs || a.target.localeCompare(b.target));
  const capped = rows.slice(0, limit);
  const maxTotalMs = capped.reduce((m, r) => Math.max(m, r.totalMs), 0);
  return { rows: capped, maxTotalMs };
}

/// Slice a target's rolled-up 24h timeline deterministically into `slotCount` equal
/// heatmap buckets (`44` by default). Each bucket takes the worst overlapping status
/// (`down > unmeasured > degraded > up > unknown`).
export function bucketTimelineSlots(
  timelineTarget: TimelineTarget | null,
  fromMs: number,
  toMs: number,
  fallbackKind: StatusKind,
  slotCount = 44,
): HeatmapBucket[] {
  if (!timelineTarget || !(toMs > fromMs) || slotCount <= 0) {
    return Array.from({ length: Math.max(0, slotCount) }, (_, index) => ({
      index,
      kind: fallbackKind,
    }));
  }

  const bands = rollup(timelineTarget, fromMs, toMs);
  if (bands.length === 0) {
    return Array.from({ length: slotCount }, (_, index) => ({ index, kind: fallbackKind }));
  }

  const rank = (k: StatusKind) => STATUS_ORDER.indexOf(k);
  const step = (toMs - fromMs) / slotCount;
  const buckets: HeatmapBucket[] = [];

  for (let i = 0; i < slotCount; i++) {
    const sFrom = fromMs + i * step;
    const sTo = i === slotCount - 1 ? toMs : fromMs + (i + 1) * step;
    let worst: StatusKind | null = null;
    for (const band of bands) {
      if (band.to <= sFrom) continue;
      if (band.from >= sTo) break;
      if (worst === null || rank(band.kind) < rank(worst)) {
        worst = band.kind;
      }
    }
    buckets.push({ index: i, kind: worst ?? fallbackKind });
  }

  return buckets;
}

/// Deterministically select the honest single-unit Center Telemetry Scope (`02 //`).
/// Never mixes `%` and `ms` on the same Y-axis.
export function selectScopeMode(
  mode: DisplayMode,
  faults: FaultSpotlightItem[],
  hosts: HostTelemetry[],
  endpoints: EndpointRow[],
): ScopeSelection {
  // 1. Highest priority in Fault mode: active host disk exhaustion forecast (%)
  if (mode === "fault") {
    const diskFault = faults.find(
      (f) => f.diskUsedPct !== null && f.hoursToFull !== null && Number.isFinite(f.hoursToFull) && f.hoursToFull > 0,
    );
    if (diskFault && diskFault.hoursToFull !== null) {
      const host = hosts.find((h) => h.name === diskFault.target);
      const hrs = Math.max(1, Math.round(diskFault.hoursToFull));
      const horizonTag = hrs < 72 ? `+${hrs}H` : `+${Math.round(hrs / 24)}D`;
      const spark: SparkSpec = host?.diskSpark ?? {
        plugin: "host",
        metric: "disk_space",
        sample: "used_pct",
        label: `${diskFault.target} disk used`,
      };
      return {
        kind: "disk_forecast",
        title: `DISK EXHAUSTION FORECAST · ${diskFault.target.toUpperCase()}`,
        unit: "%",
        range: "24h",
        threshold: { value: 100, label: "100% CAPACITY LIMIT" },
        traces: [
          {
            target: diskFault.target,
            label: `${diskFault.target} disk`,
            spark,
            tone: "amber",
            calloutOverride: `${horizonTag} 100%`,
            projected: { toPct: 100, hoursToFull: diskFault.hoursToFull },
          },
        ],
      };
    }

    // 2. Fault mode without disk forecast: faulting targets' latency series (ms)
    const latencyTones: ScopeTraceTone[] = ["crimson", "amber", "cyan"];
    const faultTraces: ScopeTraceSpec[] = [];
    for (const f of faults) {
      if (faultTraces.length >= 3) break;
      if (!f.spark) continue;
      if (f.spark.plugin === "host" && (f.spark.metric === "disk_space" || f.spark.metric === "cpu")) continue;
      const calloutOverride =
        f.latencyMs !== null && Number.isFinite(f.latencyMs)
          ? `${Math.round(f.latencyMs)}ms`
          : shortFaultCode(f.reason, f.kind, f.diskUsedPct);
      faultTraces.push({
        target: f.target,
        label: f.target,
        spark: f.spark,
        tone: latencyTones[faultTraces.length],
        calloutOverride,
      });
    }
    if (faultTraces.length > 0) {
      return {
        kind: "fault_latency",
        title: "FAULT LATENCY TELEMETRY (24H)",
        unit: "ms",
        range: "24h",
        traces: faultTraces,
      };
    }
  }

  // 3. Healthy mode (or fallback) with hosts: Fleet CPU (%)
  const nominalTones: ScopeTraceTone[] = ["cyan", "teal", "silver"];
  const cpuHosts = hosts.filter((h) => h.cpuSpark !== null).slice(0, 3);
  if (cpuHosts.length > 0) {
    return {
      kind: "fleet_cpu",
      title: "FLEET CPU TELEMETRY (24H)",
      unit: "%",
      range: "24h",
      traces: cpuHosts.map((h, i) => ({
        target: h.name,
        label: h.name,
        spark: h.cpuSpark!,
        tone: nominalTones[i],
        calloutOverride: h.cpuPct !== null ? `${h.cpuPct.toFixed(1)}%` : undefined,
      })),
    };
  }

  // 4. Healthy mode, URL-only: Fleet Latency (ms)
  const urlEndpoints = endpoints.filter((e) => !e.isHeartbeat && e.spark !== null).slice(0, 3);
  return {
    kind: "fleet_latency",
    title: "ENDPOINT LATENCY TELEMETRY (24H)",
    unit: "ms",
    range: "24h",
    traces: urlEndpoints.map((e, i) => ({
      target: e.name,
      label: e.name,
      spark: e.spark!,
      tone: nominalTones[i],
      calloutOverride: e.latencyMs !== null ? `${Math.round(e.latencyMs)}ms` : undefined,
    })),
  };
}
