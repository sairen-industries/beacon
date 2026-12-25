// Always-On Wall / NOC Display Mode (`#/display` and `#/wall`) — Obsidian Pitwall.
//
// Rationale: a zero-config, full-viewport 16:9 hardware-telemetry wallboard that
// stays structurally rock-steady between Healthy and Fault states, uses 100% real
// data BEACON already collects, and never calls `/api/settings` or
// `/api/targets/{id}/config` (safe under read-only `BEACON_DISPLAY_TOKEN`).
// Built purely with DOM / SVG builders (`createElement` / `createElementNS`)
// and CSS classes to comply with BEACON's strict CSP (`default-src 'self'`).

import {
  api,
  type IncidentView,
  type SeriesPointView,
  type TargetStatus,
  type TimelineResponse,
  UnauthorizedError,
  type UptimeEntry,
} from "./api";
import { brandMark } from "./components/brand-mark";
import {
  concentricHostRings,
  type ScopeSeriesInput,
  serviceLedPips,
  telemetryScopeSvg,
} from "./components/display-instruments";
import {
  bucketTimelineSlots,
  buildFleetSummary,
  buildHeroKpis,
  type CertOrJobItem,
  type EndpointRow,
  extractCertsAndJobs,
  extractEndpointRows,
  extractFaultItems,
  extractHostTelemetry,
  extractHttpWaterfalls,
  extractRecentDiagnosedIncidents,
  type FaultSpotlightItem,
  type FleetKpiStrip,
  formatFaultReading,
  formatLastIncident,
  formatLatencyMs,
  formatUptimePct,
  formatWallClock,
  type HostTelemetry,
  type HttpWaterfallRow,
  type RecentIncidentItem,
  type ScopeSelection,
  selectDisplayMode,
  selectScopeMode,
  shortFaultCode,
  type SparkSpec,
} from "./lib/display";
import { changed } from "./lib/home";
import type { Poller, PollState } from "./lib/poll";

const SLOW_REFRESH_MS = 60_000;
const IDLE_HIDE_MS = 3_000;
const CLOCK_TICK_MS = 1_000;
const SVG_NS = "http://www.w3.org/2000/svg";
const MAX_HOSTS = 3;
const MAX_ENDPOINTS = 8;
const MAX_ENDPOINTS_WIDE = 16;
const MAX_FAULTS = 3;
const HEATMAP_SLOTS = 44;
const HEATMAP_SLOTS_WIDE = 32;

type SeriesCacheEntry = { points: SeriesPointView[] };

function svgIcon(paths: string[], size = 14): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  for (const d of paths) {
    const p = document.createElementNS(SVG_NS, "path");
    p.setAttribute("d", d);
    p.setAttribute("fill", "none");
    p.setAttribute("stroke", "currentColor");
    p.setAttribute("stroke-width", "1.5");
    p.setAttribute("stroke-linecap", "round");
    p.setAttribute("stroke-linejoin", "round");
    svg.appendChild(p);
  }
  return svg;
}

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function seriesKey(target: string, spec: SparkSpec): string {
  return `${target}|${spec.plugin}|${spec.metric}|${spec.sample}`;
}

function panelHead(
  num: string,
  title: string,
  rightNode?: string | HTMLElement,
  numTone: "cyan" | "amber" | "crimson" = "cyan",
): HTMLElement {
  const head = el("div", "disp-panel-head");
  const titleWrap = el("div", "disp-panel-title-wrap");
  titleWrap.append(
    el("span", `disp-panel-num disp-panel-num--${numTone}`, num),
    el("h2", "disp-panel-title", title),
  );
  head.appendChild(titleWrap);
  if (typeof rightNode === "string") {
    head.appendChild(el("span", "disp-panel-meta", rightNode));
  } else if (rightNode) {
    head.appendChild(rightNode);
  }
  return head;
}

function buildHostBay(h: HostTelemetry): HTMLElement {
  const warnCls =
    h.diskTone === "down"
      ? " disp-host-bay--down"
      : h.diskTone === "warn" || h.forecastUrgent
        ? " disp-host-bay--warn"
        : "";
  const bay = el("article", `disp-host-bay${warnCls}`);

  // Header: Host name + IP + Forecast badge
  const head = el("div", "disp-host-bay-head");
  const idWrap = el("div", "disp-host-bay-id");
  idWrap.appendChild(el("h3", "disp-host-bay-name", h.name));
  const ipOnly = h.address.split(":")[0];
  if (ipOnly && ipOnly !== h.name) {
    idWrap.appendChild(el("span", "disp-host-bay-ip", ipOnly));
  }
  head.appendChild(idWrap);

  if (h.forecastLabel) {
    const tagCls =
      h.diskTone === "down"
        ? "disp-tag disp-tag--down"
        : h.forecastUrgent || h.diskTone === "warn"
          ? "disp-tag disp-tag--warn"
          : "disp-tag disp-tag--ok";
    head.appendChild(el("span", tagCls, h.forecastLabel));
  }
  bay.appendChild(head);

  // Mid: Concentric 3-ring SVG gauge + 3 metric readout rows
  const mid = el("div", "disp-host-bay-mid");
  mid.appendChild(concentricHostRings(h.cpuPct, h.memPct, h.diskPct, h.diskTone));

  const rows = el("div", "disp-host-rows");
  const addRow = (
    dotTone: "cpu" | "ram" | "disk" | "warn" | "down",
    label: string,
    sub: string,
    val: number | null,
    valTone?: "warn" | "down",
  ) => {
    const r = el("div", "disp-host-row");
    r.append(
      el("span", `disp-host-dot disp-host-dot--${dotTone}`),
      el("span", "disp-host-lbl", label),
      el("span", valTone ? `disp-host-sub disp-host-sub--${valTone}` : "disp-host-sub", sub),
      el(
        "span",
        valTone ? `disp-host-val disp-host-val--${valTone}` : "disp-host-val",
        val !== null ? `${val.toFixed(1)}%` : "—",
      ),
    );
    rows.appendChild(r);
  };

  const cpuSub = h.diskIoPct !== null ? `I/O ${h.diskIoPct.toFixed(1)}%` : "nominal";
  const ramSub = h.memAvailLabel ?? "memory ok";
  const diskSub = h.forecastLabel ? h.forecastLabel.toLowerCase() : "stable";
  const diskDot: "disk" | "warn" | "down" =
    h.diskTone === "down" ? "down" : h.diskTone === "warn" ? "warn" : "disk";
  const diskValTone = h.diskTone === "down" ? "down" : h.diskTone === "warn" ? "warn" : undefined;

  addRow("cpu", "CPU", cpuSub, h.cpuPct);
  addRow("ram", "RAM", ramSub, h.memPct);
  addRow(diskDot, "DISK", diskSub, h.diskPct, diskValTone);

  mid.appendChild(rows);
  bay.appendChild(mid);

  // Footer: Prometheus scrape ms + Service LED pips
  const foot = el("div", "disp-host-bay-foot");
  foot.appendChild(
    el(
      "span",
      "disp-host-scrape",
      h.scrapeMs !== null ? `PROMETHEUS · SCRAPE ${h.scrapeMs}ms` : "PROMETHEUS EXPORTER",
    ),
  );
  if (h.servicesRunning !== null && h.servicesExpected !== null) {
    foot.appendChild(serviceLedPips(h.servicesRunning, h.servicesExpected));
  }
  bay.appendChild(foot);

  return bay;
}

function buildHeroStrip(kpis: FleetKpiStrip): HTMLElement {
  const strip = el("div", "disp-hero-strip");
  for (const slot of kpis.slots) {
    const card = el("div", `disp-kpi-card disp-kpi-card--${slot.tone}`);
    card.appendChild(el("span", "disp-kpi-lbl", slot.label));

    const valEl = el("span", `disp-kpi-val disp-kpi-val--${slot.tone}`);
    valEl.appendChild(document.createTextNode(slot.value));
    if (slot.unit) {
      valEl.appendChild(el("span", "disp-kpi-unit", ` ${slot.unit}`));
    }
    card.appendChild(valEl);
    card.appendChild(el("span", "disp-kpi-sub", slot.sub));
    strip.appendChild(card);
  }
  return strip;
}

function buildScopePanel(
  num: string,
  scope: ScopeSelection,
  seriesCache: Map<string, SeriesCacheEntry>,
): HTMLElement {
  const panelCls =
    scope.kind === "disk_forecast"
      ? "disp-panel disp-panel--scope disp-panel--warn"
      : scope.kind === "fault_latency"
        ? "disp-panel disp-panel--scope disp-panel--alert"
        : "disp-panel disp-panel--scope";
  const panel = el("section", panelCls);

  const traceInputs: ScopeSeriesInput[] = [];
  for (const tr of scope.traces) {
    const cached = seriesCache.get(seriesKey(tr.target, tr.spark));
    if (cached && cached.points.length >= 2) {
      traceInputs.push({
        label: tr.label,
        tone: tr.tone,
        points: cached.points,
        callout: tr.calloutOverride,
        projected: tr.projected,
      });
    }
  }

  const legend = el("div", "disp-legend");
  const legendSource = traceInputs.length > 0 ? traceInputs : scope.traces;
  for (const tr of legendSource) {
    const item = el("span", "disp-legend-item");
    item.append(el("span", `disp-swatch disp-swatch--${tr.tone}`), document.createTextNode(tr.label));
    legend.appendChild(item);
  }

  const numTone =
    scope.kind === "disk_forecast" ? "amber" : scope.kind === "fault_latency" ? "crimson" : "cyan";
  panel.appendChild(panelHead(num, scope.title, legend, numTone));

  const body = el("div", "disp-scope-body");

  if (traceInputs.length > 0) {
    body.appendChild(
      telemetryScopeSvg({
        unit: scope.unit,
        threshold: scope.threshold,
        traces: traceInputs,
        ariaLabel: scope.title,
      }),
    );
  } else {
    body.appendChild(el("div", "disp-scope-empty", "LOADING 24H TELEMETRY SCOPE…"));
  }

  panel.appendChild(body);
  return panel;
}

function buildMatrixPanel(
  num: string,
  endpoints: EndpointRow[],
  timeline: TimelineResponse | null,
  wideMode = false,
): HTMLElement {
  const twoCol = wideMode && endpoints.length > MAX_ENDPOINTS;
  const maxRows = twoCol ? MAX_ENDPOINTS_WIDE : MAX_ENDPOINTS;
  const slotCount = twoCol ? HEATMAP_SLOTS_WIDE : HEATMAP_SLOTS;

  const panel = el("section", "disp-panel disp-panel--matrix");
  panel.appendChild(
    panelHead(num, "24H AVAILABILITY MATRIX", `${slotCount} SLOTS · ${endpoints.length} TARGETS`),
  );

  const list = el("div", twoCol ? "disp-heat-list disp-heat-list--two-col" : "disp-heat-list");
  const fromMs = timeline ? Date.parse(timeline.from) : 0;
  const toMs = timeline ? Date.parse(timeline.to) : 0;
  const visible = endpoints.slice(0, maxRows);

  for (const ep of visible) {
    const row = el("div", "disp-heat-row");

    const nameCell = el("div", "disp-heat-name");
    nameCell.append(
      el("span", `disp-status-dot disp-status-dot--${ep.statusKind}`),
      el("span", "disp-heat-label", ep.name),
    );
    row.appendChild(nameCell);

    const slotsEl = el("div", twoCol ? "disp-heat-slots disp-heat-slots--compact" : "disp-heat-slots");
    slotsEl.setAttribute("aria-label", `${ep.name} 24h availability`);
    const buckets = bucketTimelineSlots(ep.timeline, fromMs, toMs, ep.statusKind, slotCount);
    for (const b of buckets) {
      slotsEl.appendChild(el("span", `disp-slot disp-slot--${b.kind}`));
    }
    row.appendChild(slotsEl);

    let latText: string;
    let latCls: string;
    if (ep.isHeartbeat) {
      latText = ep.statusKind === "up" ? "ON SCHED" : shortFaultCode(ep.reason, ep.statusKind);
      latCls = ep.statusKind === "up" ? "disp-heat-lat disp-heat-lat--up" : "disp-heat-lat disp-heat-lat--down";
    } else if (ep.statusKind === "down" || ep.statusKind === "unmeasured") {
      latText = shortFaultCode(ep.reason, ep.statusKind);
      latCls = "disp-heat-lat disp-heat-lat--down";
    } else if (ep.statusKind === "degraded") {
      latText = shortFaultCode(ep.reason, ep.statusKind, ep.diskPct);
      latCls = "disp-heat-lat disp-heat-lat--degraded";
    } else {
      latText = formatLatencyMs(ep.latencyMs);
      latCls = "disp-heat-lat disp-heat-lat--cyan";
    }
    row.appendChild(el("span", latCls, latText));
    row.appendChild(el("span", "disp-heat-sla", formatUptimePct(ep.uptime24hPct)));

    list.appendChild(row);
  }

  if (endpoints.length > maxRows) {
    const extra = endpoints.length - maxRows;
    list.appendChild(el("div", "disp-overflow-strip disp-overflow-strip--span", `+${extra} MORE NOMINAL`));
  }

  panel.appendChild(list);
  return panel;
}

function buildWaterfallPanel(
  num: string,
  rows: HttpWaterfallRow[],
  maxTotalMs: number,
  wideMode = false,
): HTMLElement {
  const panel = el("section", "disp-panel disp-panel--waterfall");

  const legend = el("div", "disp-legend");
  const phases: { cls: string; label: string }[] = [
    { cls: "disp-swatch--cyan", label: "DNS" },
    { cls: "disp-swatch--teal", label: "TCP" },
    { cls: "disp-swatch--silver", label: "TLS" },
    { cls: "disp-swatch--amber", label: "TTFB" },
  ];
  for (const ph of phases) {
    const item = el("span", "disp-legend-item");
    item.append(el("span", `disp-swatch ${ph.cls}`), document.createTextNode(ph.label));
    legend.appendChild(item);
  }
  panel.appendChild(panelHead(num, "HTTP TIMING WATERFALL", legend));

  const twoCol = wideMode && rows.length > 3;
  const list = el("div", twoCol ? "disp-wf-list disp-wf-list--two-col" : "disp-wf-list");
  const scaleMax = Math.max(maxTotalMs * 1.08, 1);
  const hasAnyTls = rows.some((r) => r.tlsDays !== null);

  for (const r of rows) {
    const row = el("div", hasAnyTls ? "disp-wf-row" : "disp-wf-row disp-wf-row--no-tls");
    row.appendChild(el("span", "disp-wf-name", r.target));

    const bar = el("div", "disp-wf-bar");
    const addSeg = (ms: number, cls: string) => {
      if (ms <= 0) return;
      const seg = el("span", `disp-wf-seg ${cls}`);
      const pct = Math.max(1.5, (ms / scaleMax) * 100);
      seg.style.width = `${pct.toFixed(1)}%`;
      bar.appendChild(seg);
    };
    addSeg(r.dnsMs, "disp-wf-seg--dns");
    addSeg(r.connectMs, "disp-wf-seg--tcp");
    addSeg(r.tlsMs, "disp-wf-seg--tls");
    addSeg(r.ttfbMs + r.transferMs, "disp-wf-seg--ttfb");
    row.appendChild(bar);

    row.appendChild(el("span", "disp-wf-total", formatLatencyMs(r.totalMs)));
    if (hasAnyTls) {
      row.appendChild(el("span", "disp-wf-tls", r.tlsDays !== null ? `TLS ${r.tlsDays}d` : ""));
    }
    list.appendChild(row);
  }

  panel.appendChild(list);
  return panel;
}

function buildCauseVerifierPanel(
  num: string,
  isFault: boolean,
  faults: FaultSpotlightItem[],
  recentIncidents: RecentIncidentItem[],
  certsAndJobs: CertOrJobItem[],
): HTMLElement {
  const panel = el("section", isFault ? "disp-panel disp-panel--verifier disp-panel--alert" : "disp-panel disp-panel--verifier");
  const metaText = isFault
    ? `${faults.length} ACTIVE ${faults.length === 1 ? "PROOF" : "PROOFS"}`
    : recentIncidents.length > 0
      ? `${recentIncidents.length} RESOLVED`
      : "7D CLEAR";
  panel.appendChild(panelHead(num, "CAUSE VERIFIER", metaText, isFault ? "crimson" : "cyan"));

  // Verifier armed / correlating banner
  const banner = el("div", isFault ? "disp-verifier-banner disp-verifier-banner--fault" : "disp-verifier-banner");
  const bannerLeft = el("span", isFault ? "disp-verifier-status disp-verifier-status--fault" : "disp-verifier-status");
  bannerLeft.append(
    el("span", isFault ? "disp-verifier-dot disp-verifier-dot--fault" : "disp-verifier-dot"),
    document.createTextNode(isFault ? "CORRELATING ACTIVE OUTAGES" : "VERIFIER ARMED"),
  );
  banner.append(bannerLeft, el("span", "disp-verifier-sources", "PROXMOX · SYSTEMD · DOCKER"));
  panel.appendChild(banner);

  // Vertical Forensic Timeline Spine
  const rail = el("div", "disp-tl-rail");

  if (isFault) {
    const visibleFaults = faults.slice(0, MAX_FAULTS);
    for (const item of visibleFaults) {
      const tlItem = el("div", "disp-tl-item");
      tlItem.appendChild(el("span", `disp-tl-node disp-tl-node--${item.kind}`));

      const card = el("article", `disp-tl-card disp-tl-card--${item.kind}`);

      const top = el("div", "disp-tl-head");
      const id = el("div", "disp-tl-id");
      id.appendChild(el("h3", "disp-tl-target", item.target));
      if (item.duration !== "-") {
        id.appendChild(el("span", "disp-tl-dur", item.duration));
      }
      top.append(id, el("span", "disp-tag disp-tag--cyan", item.source));
      card.appendChild(top);

      const tags = el("div", "disp-tl-tags");
      const vTone =
        item.verdictTone === "down"
          ? "disp-tag--down"
          : item.verdictTone === "degraded"
            ? "disp-tag--warn"
            : "disp-tag--neutral";
      const verdictPill = el("span", `disp-tag ${vTone}`);
      if (item.verdictPending) {
        const dot = el("span", "disp-pulse-dot");
        dot.setAttribute("aria-hidden", "true");
        verdictPill.appendChild(dot);
      }
      verdictPill.appendChild(document.createTextNode(item.verdictLabel));
      tags.appendChild(verdictPill);

      if (item.forecastBadge) {
        tags.appendChild(el("span", "disp-tag disp-tag--warn", item.forecastBadge));
      }
      if (item.alsoDown) {
        tags.appendChild(
          el(
            "span",
            item.alsoDown.recovered ? "disp-tag disp-tag--ok" : "disp-tag disp-tag--down",
            item.alsoDown.text.toUpperCase(),
          ),
        );
      }
      card.appendChild(tags);

      if (item.terminalLines.length > 0) {
        const term = el("div", "disp-term");
        for (const line of item.terminalLines) {
          const lineEl = el("div", "disp-term-line");
          lineEl.append(el("span", "disp-term-prompt", ">"), el("span", "disp-term-text", line));
          term.appendChild(lineEl);
        }
        card.appendChild(term);
      }

      const probeRow = el("div", "disp-tl-probe");
      const readingText =
        item.diskUsedPct !== null
          ? `${Math.round(item.diskUsedPct)}% USED${item.forecastBadge ? ` · ${item.forecastBadge}` : ""}`
          : formatFaultReading(item);
      probeRow.append(
        el("span", "disp-tl-probe-lbl", "LAST PROBE"),
        el("span", `disp-tl-probe-val disp-tl-probe-val--${item.kind}`, readingText),
      );
      card.appendChild(probeRow);

      tlItem.appendChild(card);
      rail.appendChild(tlItem);
    }

    if (faults.length > MAX_FAULTS) {
      rail.appendChild(
        el("div", "disp-overflow-strip disp-overflow-strip--fault", `+${faults.length - MAX_FAULTS} MORE ACTIVE FAULTS`),
      );
    }
  } else if (recentIncidents.length > 0) {
    for (const inc of recentIncidents.slice(0, MAX_FAULTS)) {
      const tlItem = el("div", "disp-tl-item");
      tlItem.appendChild(
        el("span", inc.verdictTone === "down" ? "disp-tl-node disp-tl-node--down" : "disp-tl-node"),
      );

      const card = el("article", "disp-tl-card");
      const top = el("div", "disp-tl-head");
      top.append(el("h3", "disp-tl-target", inc.target), el("span", "disp-tl-dur", inc.ago));
      card.appendChild(top);

      const tags = el("div", "disp-tl-tags");
      const vCls =
        inc.verdictTone === "down"
          ? "disp-tag--down"
          : inc.verdictTone === "degraded"
            ? "disp-tag--warn"
            : "disp-tag--ok";
      tags.append(el("span", "disp-tag disp-tag--cyan", inc.source), el("span", `disp-tag ${vCls}`, inc.verdict));
      card.appendChild(tags);

      const term = el("div", "disp-term disp-term--compact");
      const lineEl = el("div", "disp-term-line");
      lineEl.append(el("span", "disp-term-prompt", ">"), el("span", "disp-term-text", inc.detail));
      term.appendChild(lineEl);
      card.appendChild(term);

      tlItem.appendChild(card);
      rail.appendChild(tlItem);
    }
  } else {
    rail.appendChild(el("div", "disp-tl-empty", "0 INCIDENTS IN LAST 7 DAYS · ALL PROBES NOMINAL"));
  }

  panel.appendChild(rail);

  // Readiness Footer (TLS certificates & scheduled heartbeats) — omitted cleanly when empty
  if (certsAndJobs.length > 0) {
    const certs = certsAndJobs.filter((c) => c.kind === "tls" || c.kind === "domain").slice(0, 3);
    const jobs = certsAndJobs.filter((c) => c.kind === "heartbeat").slice(0, 2);
    const hasWarn = certsAndJobs.some((c) => c.tone === "down" || c.tone === "degraded");

    const readiness = el("div", "disp-readiness");
    const rHead = el("div", "disp-readiness-head");
    rHead.append(
      el("span", "disp-readiness-title", "TLS CERTIFICATES & SCHEDULED JOBS"),
      el(
        "span",
        hasWarn ? "disp-readiness-state disp-readiness-state--warn" : "disp-readiness-state",
        hasWarn ? "ATTENTION" : "ALL VALID",
      ),
    );
    readiness.appendChild(rHead);

    for (const c of certs) {
      const row = el("div", "disp-cert-row");
      row.appendChild(el("span", "disp-cert-name", c.target));
      const track = el("div", "disp-cert-track");
      const fill = el("div", `disp-cert-fill disp-cert-fill--${c.tone}`);
      const pct = c.daysRemaining !== null ? Math.min(100, Math.max(4, Math.round((c.daysRemaining / 90) * 100))) : 100;
      fill.style.width = `${pct}%`;
      track.appendChild(fill);
      row.appendChild(track);
      row.appendChild(
        el(
          "span",
          `disp-cert-days disp-cert-days--${c.tone}`,
          c.daysRemaining !== null ? `${c.daysRemaining}d` : c.badge,
        ),
      );
      readiness.appendChild(row);
    }

    for (const j of jobs) {
      const row = el("div", "disp-job-row");
      const id = el("span", "disp-job-name", j.target);
      id.title = `${j.target} (${j.detail.toLowerCase()})`;
      const badgeCls =
        j.tone === "down" ? "disp-tag disp-tag--down" : j.tone === "degraded" ? "disp-tag disp-tag--warn" : "disp-tag disp-tag--ok";
      row.append(id, el("span", badgeCls, j.badge.toUpperCase()));
      readiness.appendChild(row);
    }

    panel.appendChild(readiness);
  }

  return panel;
}

/// Mount BEACON's Always-On Pitwall Display screen into `root`. Returns its teardown.
export function renderDisplay(root: HTMLElement, poller: Poller): () => void {
  root.innerHTML = "";
  root.classList.add("display-root");

  const hud = el("div", "disp-hud");

  // --- 52px Top Flight Bar ---
  const header = el("header", "disp-header");

  const brand = el("div", "disp-brand");
  brand.appendChild(brandMark(20));
  brand.appendChild(el("span", "disp-brand-name", "BEACON"));
  const liveTag = el("span", "disp-live-tag");
  const livePip = el("span", "disp-live-pip");
  livePip.setAttribute("aria-hidden", "true");
  liveTag.append(livePip, document.createTextNode("// LIVE"));
  brand.appendChild(liveTag);

  const posture = el("div", "disp-posture");
  posture.setAttribute("role", "status");
  posture.setAttribute("aria-live", "polite");

  const controls = el("div", "disp-header-right");
  const uptimeChip = el("span", "disp-uptime-chip");
  const actions = el("div", "disp-actions");

  const fsBtn = el("button", "disp-action-btn");
  fsBtn.type = "button";
  fsBtn.setAttribute("aria-label", "Toggle fullscreen");
  fsBtn.append(
    svgIcon(["M2 6V2h4", "M10 2h4v4", "M14 10v4h-4", "M6 14H2v-4"]),
    el("span", undefined, "Fullscreen"),
  );

  const exitLink = el("a", "disp-action-btn");
  exitLink.href = "#/";
  exitLink.setAttribute("aria-label", "Exit display mode");
  exitLink.append(svgIcon(["M4 4l8 8", "M12 4l-8 8"]), el("span", undefined, "Exit"));

  actions.append(fsBtn, exitLink);
  const clockEl = el("time", "disp-clock", formatWallClock(new Date()));
  controls.append(actions, uptimeChip, clockEl);

  header.append(brand, posture, controls);

  // --- Pitwall 3-Column Body ---
  const body = el("div", "disp-body");

  // --- 32px Telemetry Footer ---
  const footer = el("footer", "disp-footer");
  const footerBrand = el(
    "span",
    "disp-footer-brand",
    "SAIREN BEACON · DETERMINISTIC CAUSE VERIFIER + ZERO-AGENT PROMETHEUS TELEMETRY",
  );
  const footerEvent = el("div", "disp-footer-event");
  footer.append(footerBrand, footerEvent);

  hud.append(header, body, footer);
  root.appendChild(hud);

  // --- State ---
  let disposed = false;
  let lastTargets: TargetStatus[] | null = null;
  let incidents: IncidentView[] | null = null;
  let timeline: TimelineResponse | null = null;
  let uptime: UptimeEntry[] | null = null;
  const seriesCache = new Map<string, SeriesCacheEntry>();
  let lastBodyKey = "";
  let lastPostureKey = "";
  let lastFooterKey = "";

  // --- Fullscreen & Keyboard Shortcuts ---
  function toggleFullscreen(): void {
    if (document.fullscreenElement) {
      document.exitFullscreen?.().catch(() => {});
    } else {
      document.documentElement.requestFullscreen?.().catch(() => {});
    }
  }

  fsBtn.addEventListener("click", toggleFullscreen);

  function onKeydown(e: KeyboardEvent): void {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const tag = (e.target as HTMLElement | null)?.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
    if (e.key === "f" || e.key === "F") {
      e.preventDefault();
      toggleFullscreen();
    } else if (e.key === "Escape" && !document.fullscreenElement) {
      window.location.hash = "#/";
    }
  }
  document.addEventListener("keydown", onKeydown);

  // --- 3s Cursor & Control Auto-Hide ---
  let idleTimer: ReturnType<typeof setTimeout> | undefined;
  function resetIdle(): void {
    hud.classList.remove("disp-hud--idle");
    if (idleTimer !== undefined) clearTimeout(idleTimer);
    idleTimer = setTimeout(() => {
      if (!disposed) hud.classList.add("disp-hud--idle");
    }, IDLE_HIDE_MS);
  }
  hud.addEventListener("mousemove", resetIdle);
  hud.addEventListener("pointerdown", resetIdle);
  resetIdle();

  // --- 1s Wall Clock ---
  const clockTimer = setInterval(() => {
    if (!disposed) clockEl.textContent = formatWallClock(new Date());
  }, CLOCK_TICK_MS);

  // --- Header Posture & 30D Chip ---
  function paintPosture(targets: TargetStatus[] | null): void {
    if (targets === null) {
      if (lastPostureKey !== "loading") {
        lastPostureKey = "loading";
        posture.replaceChildren(el("span", "disp-mode-lock disp-mode-lock--muted", "CONNECTING TO BEACON…"));
        uptimeChip.replaceChildren();
      }
      return;
    }

    const mode = selectDisplayMode(targets);
    const summary = buildFleetSummary(targets, uptime);
    const hosts = extractHostTelemetry(targets);
    const kpis = buildHeroKpis(targets, uptime, hosts);
    const key = JSON.stringify([mode, summary, kpis.uptime30dPct]);
    if (key === lastPostureKey) return;
    lastPostureKey = key;

    hud.classList.toggle("disp-hud--fault", mode === "fault");

    if (summary.total === 0) {
      posture.replaceChildren(el("span", "disp-mode-lock disp-mode-lock--muted", "0 TARGETS CONFIGURED"));
    } else if (summary.allNominal) {
      const lock = el("span", "disp-mode-lock disp-mode-lock--ok");
      const dot = el("span", "disp-lock-dot disp-lock-dot--ok");
      dot.setAttribute("aria-hidden", "true");
      lock.append(dot, el("span", "disp-lock-seg disp-lock-seg--ok", `ALL ${summary.total} SYSTEMS NOMINAL`));
      posture.replaceChildren(lock);
    } else {
      const lock = el("span", "disp-mode-lock disp-mode-lock--fault");
      const dot = el("span", "disp-lock-dot disp-lock-dot--fault");
      dot.setAttribute("aria-hidden", "true");
      const segs: HTMLElement[] = [];
      if (summary.byKind.down > 0) {
        segs.push(el("span", "disp-lock-seg disp-lock-seg--down", `${summary.byKind.down} DOWN`));
      }
      if (summary.byKind.degraded > 0) {
        segs.push(el("span", "disp-lock-seg disp-lock-seg--degraded", `${summary.byKind.degraded} DEGRADED`));
      }
      if (summary.byKind.unmeasured > 0) {
        segs.push(el("span", "disp-lock-seg disp-lock-seg--muted", `${summary.byKind.unmeasured} UNMEASURED`));
      }
      if (summary.byKind.up > 0) {
        segs.push(el("span", "disp-lock-seg disp-lock-seg--ok", `${summary.byKind.up} UP`));
      }
      lock.appendChild(dot);
      segs.forEach((seg, idx) => {
        if (idx > 0) lock.appendChild(el("span", "disp-lock-sep", "·"));
        lock.appendChild(seg);
      });
      posture.replaceChildren(lock);
    }

    if (kpis.uptime30dPct !== null) {
      uptimeChip.replaceChildren(
        el("span", "disp-uptime-lbl", "30D "),
        el("strong", "disp-uptime-val", formatUptimePct(kpis.uptime30dPct)),
      );
    } else {
      uptimeChip.replaceChildren();
    }
  }

  // --- Bottom 32px Telemetry Footer (Non-duplicative) ---
  function paintFooter(): void {
    const mode = lastTargets ? selectDisplayMode(lastTargets) : "empty";
    const hostCount = lastTargets ? extractHostTelemetry(lastTargets).length : 0;
    const targetCount = lastTargets?.length ?? 0;

    if (mode === "fault") {
      const info = formatLastIncident(incidents, Date.now(), {
        preferResolved: true,
        hostCount,
        targetCount,
      });
      const key = JSON.stringify(["fault", info]);
      if (key === lastFooterKey) return;
      lastFooterKey = key;

      if (!info.hasIncident) {
        footerEvent.replaceChildren(el("span", "disp-footer-clear", info.emptyText));
        return;
      }
      footerEvent.replaceChildren(
        el("span", "disp-footer-label", info.label),
        el("span", "disp-sep", "·"),
        el("span", "disp-footer-ago", info.ago),
        el("span", "disp-sep", "·"),
        el("span", "disp-footer-target", info.target),
        el("span", "disp-sep", "·"),
        el("span", "disp-footer-verdict", info.verdict),
        el("span", "disp-sep", "·"),
        el("span", "disp-footer-detail", info.detail),
      );
      return;
    }

    const summaryText =
      hostCount > 0
        ? `DISPLAY MODE · ${hostCount} HOSTS · ${targetCount} TARGETS · LIVE 5S POLL`
        : `DISPLAY MODE · ${targetCount} TARGETS · LIVE 5S POLL`;
    const key = JSON.stringify(["nominal", summaryText]);
    if (key === lastFooterKey) return;
    lastFooterKey = key;
    footerEvent.replaceChildren(el("span", "disp-footer-clear", summaryText));
  }

  // --- Pitwall Body ---
  function paintBody(targets: TargetStatus[] | null): void {
    if (targets === null) return;
    const now = Date.now();
    const mode = selectDisplayMode(targets);
    const hosts = extractHostTelemetry(targets);
    const endpoints = extractEndpointRows(targets, uptime, timeline, now);
    const faults = mode === "fault" ? extractFaultItems(targets, incidents, now) : [];
    const hasHosts = hosts.length > 0;
    const recentIncidents = mode === "nominal" ? extractRecentDiagnosedIncidents(incidents, now, hasHosts ? 3 : 4) : [];
    const certsAndJobs = extractCertsAndJobs(targets, now);
    const kpis = buildHeroKpis(targets, uptime, hosts, now);
    const waterfalls = extractHttpWaterfalls(targets, hasHosts ? 3 : 6);
    const scope = selectScopeMode(mode, faults, hosts, endpoints);

    const seriesSig = [...seriesCache.entries()].map(([k, v]) => `${k}:${v.points.length}`).join(",");
    const key = JSON.stringify([
      mode,
      faults,
      hosts,
      endpoints.map((e) => [e.name, e.statusKind, e.latencyMs, e.heartbeatBadge, e.uptime24hPct]),
      recentIncidents,
      certsAndJobs,
      kpis,
      waterfalls,
      scope,
      timeline?.to,
      seriesSig,
    ]);
    if (key === lastBodyKey) return;
    lastBodyKey = key;

    body.dataset.mode = mode;

    if (mode === "empty") {
      const empty = el("section", "disp-empty-card");
      empty.append(
        brandMark(36),
        el("h2", "disp-empty-title", "NO TARGETS CONFIGURED"),
        el("p", "disp-empty-sub", "Add a website, host or heartbeat check to start live telemetry."),
      );
      const link = el("a", "btn btn-primary", "Add target");
      link.href = "#/targets/new";
      empty.appendChild(link);
      body.replaceChildren(empty);
      return;
    }

    const pitwall = el("div", hasHosts ? "disp-pitwall" : "disp-pitwall disp-pitwall--no-hosts");
    let nextNum = 1;
    const padNum = () => String(nextNum++).padStart(2, "0");

    // Column 1: Host Instruments (omitted cleanly when 0 hosts)
    if (hasHosts) {
      const hostPanel = el("section", "disp-panel disp-panel--hosts");
      let totalRun = 0;
      let totalExp = 0;
      for (const h of hosts) {
        if (h.servicesRunning !== null && h.servicesExpected !== null) {
          totalRun += h.servicesRunning;
          totalExp += h.servicesExpected;
        }
      }
      const nodeWord = hosts.length === 1 ? "NODE" : "NODES";
      const meta = totalExp > 0 ? `${hosts.length} ${nodeWord} · ${totalRun}/${totalExp} SVC` : `${hosts.length} ${nodeWord}`;
      hostPanel.appendChild(panelHead(padNum(), "HOST INSTRUMENTS", meta));

      const stack = el("div", "disp-host-stack");
      for (const h of hosts.slice(0, MAX_HOSTS)) {
        stack.appendChild(buildHostBay(h));
      }
      if (hosts.length > MAX_HOSTS) {
        const extra = hosts.length - MAX_HOSTS;
        const extraFaults = hosts.slice(MAX_HOSTS).filter((h) => h.kind !== "up").length;
        const text =
          extraFaults > 0
            ? `+${extra} MORE HOSTS (${extraFaults} DEGRADED)`
            : `+${extra} MORE HOSTS NOMINAL`;
        stack.appendChild(el("div", "disp-overflow-strip", text));
      }
      hostPanel.appendChild(stack);
      pitwall.appendChild(hostPanel);
    }

    // Column 2: Center Stage (Hero KPI Strip + Scope + 24H Matrix + optional HTTP Waterfall)
    const center = el("div", "disp-center-col");
    center.appendChild(buildHeroStrip(kpis));
    center.appendChild(buildScopePanel(padNum(), scope, seriesCache));
    center.appendChild(buildMatrixPanel(padNum(), endpoints, timeline, !hasHosts));
    if (waterfalls.rows.length > 0) {
      center.appendChild(buildWaterfallPanel(padNum(), waterfalls.rows, waterfalls.maxTotalMs, !hasHosts));
    }
    pitwall.appendChild(center);

    // Column 3: Right Rail (Cause Verifier Forensic Timeline + Readiness Footer)
    pitwall.appendChild(
      buildCauseVerifierPanel(padNum(), mode === "fault", faults, recentIncidents, certsAndJobs),
    );

    body.replaceChildren(pitwall);
  }

  function repaintAll(): void {
    if (disposed) return;
    paintPosture(lastTargets);
    paintBody(lastTargets);
    paintFooter();
  }

  // --- Slow Secondary Polls (strictly read-only display allowlist, <= 3 series calls) ---
  async function loadScopeSeries(targets: TargetStatus[]): Promise<void> {
    const now = Date.now();
    const mode = selectDisplayMode(targets);
    if (mode === "empty") return;
    const hosts = extractHostTelemetry(targets);
    const endpoints = extractEndpointRows(targets, uptime, timeline, now);
    const faults = mode === "fault" ? extractFaultItems(targets, incidents, now) : [];
    const scope = selectScopeMode(mode, faults, hosts, endpoints);

    await Promise.all(
      scope.traces.map(async (tr) => {
        try {
          const res = await api.series(tr.target, tr.spark.plugin, tr.spark.metric, tr.spark.sample, scope.range);
          if (disposed) return;
          seriesCache.set(seriesKey(tr.target, tr.spark), { points: res.points });
        } catch (err) {
          if (err instanceof UnauthorizedError) return;
        }
      }),
    );
    repaintAll();
  }

  async function loadSecondary(): Promise<void> {
    if (disposed) return;
    const [incRes, tlRes, upRes] = await Promise.allSettled([
      api.incidents("7d"),
      api.timeline("24h"),
      api.uptime(),
    ]);
    if (disposed) return;
    if (incRes.status === "fulfilled") incidents = incRes.value;
    if (tlRes.status === "fulfilled") timeline = tlRes.value;
    if (upRes.status === "fulfilled") uptime = upRes.value;
    repaintAll();
    if (lastTargets) void loadScopeSeries(lastTargets);
  }

  const slowTimer = setInterval(() => {
    void loadSecondary();
  }, SLOW_REFRESH_MS);

  // Subscribe to the app's shared 5s `/api/status` poller.
  const unsubscribe = poller.subscribe((s: PollState) => {
    if (disposed) return;
    if (s.targets !== null) {
      const didChange = changed(lastTargets, s.targets);
      lastTargets = s.targets;
      repaintAll();
      if (didChange) void loadSecondary();
    } else {
      paintPosture(null);
    }
  });

  // Trigger initial secondary fetch immediately.
  void loadSecondary();

  return () => {
    disposed = true;
    unsubscribe();
    clearInterval(slowTimer);
    clearInterval(clockTimer);
    if (idleTimer !== undefined) clearTimeout(idleTimer);
    document.removeEventListener("keydown", onKeydown);
    hud.removeEventListener("mousemove", resetIdle);
    hud.removeEventListener("pointerdown", resetIdle);
    fsBtn.removeEventListener("click", toggleFullscreen);
    root.classList.remove("display-root");
  };
}
