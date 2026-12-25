// Pure, CSP-safe SVG instrument components for Display Mode (`#/display`).
//
// Rationale: every DOM and SVG node is constructed via `createElement` /
// `createElementNS` and styled purely via CSS classes — zero inline `style="..."`
// attributes or dynamic HTML strings, satisfying BEACON's strict CSP
// (`default-src 'self'`).

import type { SeriesPointView } from "../api";
import type { DiskRingTone, ScopeTraceTone } from "../lib/display";

const SVG_NS = "http://www.w3.org/2000/svg";

let nextGradId = 1;

function svgEl<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs?: Record<string, string>,
  className?: string,
): SVGElementTagNameMap[K] {
  const node = document.createElementNS(SVG_NS, tag);
  if (className) node.setAttribute("class", className);
  if (attrs) {
    for (const [k, v] of Object.entries(attrs)) {
      node.setAttribute(k, v);
    }
  }
  return node;
}

function clampPct(v: number | null): number {
  if (v === null || !Number.isFinite(v)) return 0;
  return Math.min(Math.max(v, 0), 100);
}

/// Concentric 3-Ring Host Radar Gauge (Outer: Disk, Middle: RAM, Inner: CPU).
/// Center readout displays CPU % normally, switching to Disk % + `DISK` sublabel
/// when `diskTone` is `"warn"` or `"down"`.
export function concentricHostRings(
  cpuPct: number | null,
  memPct: number | null,
  diskPct: number | null,
  diskTone: DiskRingTone,
  compact = false,
): SVGSVGElement {
  const size = compact ? "82" : "108";
  const svg = svgEl(
    "svg",
    {
      viewBox: "0 0 112 112",
      width: size,
      height: size,
      "aria-hidden": "true",
      focusable: "false",
    },
    compact ? "disp-ring-svg disp-ring-svg--compact" : "disp-ring-svg",
  );

  const g = svgEl("g", { transform: "rotate(130 56 56)" });
  const diskClass =
    diskTone === "down"
      ? "disp-ring-val disp-ring-val--down"
      : diskTone === "warn"
        ? "disp-ring-val disp-ring-val--warn"
        : "disp-ring-val disp-ring-val--disk";

  const rings: { r: number; pct: number; cls: string }[] = [
    { r: 46, pct: clampPct(diskPct), cls: diskClass },
    { r: 35, pct: clampPct(memPct), cls: "disp-ring-val disp-ring-val--ram" },
    { r: 24, pct: clampPct(cpuPct), cls: "disp-ring-val disp-ring-val--cpu" },
  ];

  for (const rg of rings) {
    const circ = 2 * Math.PI * rg.r;
    const arc = circ * 0.78;
    const fill = (arc * rg.pct) / 100;

    g.appendChild(
      svgEl(
        "circle",
        {
          cx: "56",
          cy: "56",
          r: String(rg.r),
          fill: "none",
          "stroke-width": "6.5",
          "stroke-dasharray": `${arc.toFixed(1)} ${circ.toFixed(1)}`,
          "stroke-linecap": "round",
        },
        "disp-ring-track",
      ),
    );
    g.appendChild(
      svgEl(
        "circle",
        {
          cx: "56",
          cy: "56",
          r: String(rg.r),
          fill: "none",
          "stroke-width": "6.5",
          "stroke-dasharray": `${fill.toFixed(1)} ${circ.toFixed(1)}`,
          "stroke-linecap": "round",
        },
        rg.cls,
      ),
    );
  }
  svg.appendChild(g);

  const showDiskCenter = diskTone !== "normal" && diskPct !== null;
  const centerNum = showDiskCenter
    ? `${Math.round(diskPct)}%`
    : cpuPct !== null
      ? `${Math.round(cpuPct)}%`
      : "—";
  const centerSub = showDiskCenter ? "DISK" : "CPU";
  const valCls =
    showDiskCenter && diskTone === "down"
      ? "disp-ring-center-val disp-ring-center-val--down"
      : showDiskCenter
        ? "disp-ring-center-val disp-ring-center-val--warn"
        : "disp-ring-center-val";

  const valText = svgEl("text", { x: "56", y: "54", "text-anchor": "middle" }, valCls);
  valText.textContent = centerNum;
  const subText = svgEl("text", { x: "56", y: "66", "text-anchor": "middle" }, "disp-ring-center-sub");
  subText.textContent = centerSub;

  svg.append(valText, subText);
  return svg;
}

/// One series trace passed into `telemetryScopeSvg`.
export interface ScopeSeriesInput {
  label: string;
  tone: ScopeTraceTone;
  points: SeriesPointView[];
  callout?: string;
  projected?: { toPct: number; hoursToFull: number };
}

export interface ScopeConfig {
  unit: "%" | "ms";
  threshold?: { value: number; label: string };
  traces: ScopeSeriesInput[];
  ariaLabel: string;
}

/// Choose clean Y-axis bounds and 4–5 evenly spaced ticks for a single unit.
function computeYAxis(
  traces: ScopeSeriesInput[],
  unit: "%" | "ms",
  threshold?: { value: number },
): { yMin: number; yMax: number; ticks: number[] } {
  const allVals: number[] = [];
  for (const t of traces) {
    for (const p of t.points) {
      if (Number.isFinite(p.avg)) allVals.push(p.avg);
    }
  }
  if (threshold) allVals.push(threshold.value);

  const rawMin = allVals.length > 0 ? Math.min(...allVals) : 0;
  const rawMax = allVals.length > 0 ? Math.max(...allVals) : 100;

  if (threshold && unit === "%" && threshold.value === 100) {
    const yMin = rawMin >= 40 ? 20 : 0;
    const yMax = 108;
    const ticks = yMin === 20 ? [20, 40, 60, 80, 100] : [0, 25, 50, 75, 100];
    return { yMin, yMax, ticks };
  }

  if (unit === "%") {
    const ceil = Math.min(100, Math.max(50, Math.ceil((rawMax * 1.25) / 10) * 10));
    const step = ceil <= 60 ? 15 : 25;
    const ticks: number[] = [];
    for (let v = 0; v <= ceil; v += step) ticks.push(v);
    if (ticks[ticks.length - 1] < ceil) ticks.push(ceil);
    return { yMin: 0, yMax: ceil, ticks };
  }

  // Latency (ms)
  const targetMax = Math.max(10, rawMax * 1.22);
  const mag = Math.pow(10, Math.floor(Math.log10(targetMax)));
  const norm = targetMax / mag;
  const stepNorm = norm <= 2 ? 0.5 : norm <= 5 ? 1 : 2;
  const step = Math.max(2, Math.round(stepNorm * mag));
  const yMax = Math.ceil(targetMax / step) * step;
  const ticks: number[] = [];
  for (let v = 0; v <= yMax; v += step) ticks.push(v);
  if (ticks.length > 6) {
    const stride = Math.ceil(ticks.length / 5);
    return { yMin: 0, yMax, ticks: ticks.filter((_, i) => i % stride === 0 || i === ticks.length - 1) };
  }
  return { yMin: 0, yMax, ticks };
}

/// Resolve vertical overlap between right-edge callout pills (`minGap = 20` SVG units).
export function resolveCalloutYs(rawYs: number[], minY: number, maxY: number, minGap = 20): number[] {
  if (rawYs.length === 0) return [];
  const items = rawYs.map((y, idx) => ({ idx, y: Math.min(Math.max(y, minY), maxY) }));
  items.sort((a, b) => a.y - b.y || a.idx - b.idx);

  // Push downward to enforce minGap
  for (let i = 1; i < items.length; i++) {
    if (items[i].y - items[i - 1].y < minGap) {
      items[i].y = items[i - 1].y + minGap;
    }
  }
  // If bottom exceeded maxY, shift upward while preserving minGap
  const last = items[items.length - 1];
  if (last.y > maxY) {
    last.y = maxY;
    for (let i = items.length - 2; i >= 0; i--) {
      if (items[i + 1].y - items[i].y < minGap) {
        items[i].y = Math.max(minY, items[i + 1].y - minGap);
      }
    }
  }

  const out = new Array<number>(rawYs.length);
  for (const item of items) out[item.idx] = item.y;
  return out;
}

/// Honest single-unit Center Telemetry Scope (`02 //`).
/// Fixed `viewBox="0 0 740 225"` with `preserveAspectRatio="xMidYMid meet"`.
export function telemetryScopeSvg(config: ScopeConfig): SVGSVGElement {
  const W = 740;
  const H = 225;
  const padL = 46;
  const padR = 82;
  const padT = 14;
  const padB = 24;
  const iw = W - padL - padR;
  const ih = H - padT - padB;

  const svg = svgEl(
    "svg",
    {
      viewBox: `0 0 ${W} ${H}`,
      preserveAspectRatio: "xMidYMid meet",
      role: "img",
      "aria-label": config.ariaLabel,
    },
    "disp-scope-svg",
  );

  const defs = svgEl("defs");
  svg.appendChild(defs);

  const { yMin, yMax, ticks } = computeYAxis(config.traces, config.unit, config.threshold);
  const ySpan = Math.max(1e-6, yMax - yMin);
  const toY = (v: number) => padT + (1 - (Math.min(Math.max(v, yMin), yMax) - yMin) / ySpan) * ih;

  const projectedTrace = config.traces.find((t) => t.projected !== undefined);
  const horizonTag = projectedTrace?.projected
    ? projectedTrace.projected.hoursToFull < 72
      ? `+${Math.max(1, Math.round(projectedTrace.projected.hoursToFull))}h`
      : `+${Math.round(projectedTrace.projected.hoursToFull / 24)}d`
    : null;
  const xLabels = horizonTag
    ? ["-24h", "-18h", "-12h", "-6h", "NOW", horizonTag]
    : ["-24h", "-18h", "-12h", "-6h", "NOW"];

  // Grid & axes
  const gridGroup = svgEl("g", undefined, "disp-scope-grid");
  for (const tick of ticks) {
    const y = toY(tick);
    const attrs: Record<string, string> = {
      x1: String(padL),
      x2: String(W - padR),
      y1: y.toFixed(1),
      y2: y.toFixed(1),
    };
    if (tick !== yMin) attrs["stroke-dasharray"] = "2 4";
    gridGroup.appendChild(svgEl("line", attrs, "disp-scope-hline"));

    const lbl = svgEl(
      "text",
      { x: String(padL - 8), y: (y + 3.5).toFixed(1), "text-anchor": "end" },
      "disp-scope-axis",
    );
    lbl.textContent = `${tick}${config.unit}`;
    gridGroup.appendChild(lbl);
  }

  xLabels.forEach((text, i) => {
    const x = padL + (i / (xLabels.length - 1)) * iw;
    gridGroup.appendChild(
      svgEl(
        "line",
        { x1: x.toFixed(1), x2: x.toFixed(1), y1: String(padT), y2: String(padT + ih) },
        "disp-scope-vline",
      ),
    );
    const anchor = i === 0 ? "start" : i === xLabels.length - 1 ? "end" : "middle";
    const lbl = svgEl(
      "text",
      { x: x.toFixed(1), y: String(H - 5), "text-anchor": anchor },
      "disp-scope-axis",
    );
    lbl.textContent = text;
    gridGroup.appendChild(lbl);
  });
  svg.appendChild(gridGroup);

  // Optional 100% capacity threshold band & dashed crimson line
  if (config.threshold) {
    const ty = toY(config.threshold.value);
    const threshGroup = svgEl("g", undefined, "disp-scope-thresh");
    threshGroup.appendChild(
      svgEl(
        "rect",
        {
          x: String(padL),
          y: String(padT),
          width: String(iw),
          height: Math.max(0, ty - padT).toFixed(1),
        },
        "disp-scope-thresh-band",
      ),
    );
    threshGroup.appendChild(
      svgEl(
        "line",
        {
          x1: String(padL),
          x2: String(W - padR),
          y1: ty.toFixed(1),
          y2: ty.toFixed(1),
          "stroke-dasharray": "6 4",
        },
        "disp-scope-thresh-line",
      ),
    );
    const lbl = svgEl(
      "text",
      { x: String(W - padR - 6), y: (ty - 5).toFixed(1), "text-anchor": "end" },
      "disp-scope-thresh-label",
    );
    lbl.textContent = config.threshold.label;
    threshGroup.appendChild(lbl);
    svg.appendChild(threshGroup);
  }

  // Traces + collect callout targets for anti-collision pass
  const tracesGroup = svgEl("g", undefined, "disp-scope-traces");
  const pendingCallouts: {
    rawY: number;
    text: string;
    tone: ScopeTraceTone | "alert";
  }[] = [];

  for (const trace of config.traces) {
    if (trace.points.length < 2) continue;

    const gid = `disp-sg-${nextGradId++}`;
    const grad = svgEl("linearGradient", { id: gid, x1: "0", y1: "0", x2: "0", y2: "1" });
    grad.appendChild(svgEl("stop", { offset: "0%" }, `disp-scope-stop-top disp-scope-stop--${trace.tone}`));
    grad.appendChild(svgEl("stop", { offset: "100%" }, `disp-scope-stop-bot disp-scope-stop--${trace.tone}`));
    defs.appendChild(grad);

    const xSpan = trace.projected ? iw * 0.8 : iw;
    const pts: [number, number][] = trace.points.map((p, idx) => {
      const x = padL + (idx / (trace.points.length - 1)) * xSpan;
      return [x, toY(p.avg)];
    });
    const dLine = pts.map((p, i) => `${i === 0 ? "M" : "L"}${p[0].toFixed(1)},${p[1].toFixed(1)}`).join(" ");
    const first = pts[0];
    const last = pts[pts.length - 1];
    const baseY = (padT + ih).toFixed(1);
    const dArea = `${dLine} L${last[0].toFixed(1)},${baseY} L${first[0].toFixed(1)},${baseY} Z`;

    tracesGroup.appendChild(svgEl("path", { d: dArea, fill: `url(#${gid})` }, "disp-scope-area"));
    tracesGroup.appendChild(
      svgEl(
        "path",
        {
          d: dLine,
          fill: "none",
          "stroke-linecap": "round",
          "stroke-linejoin": "round",
        },
        `disp-scope-line disp-scope-line--${trace.tone}`,
      ),
    );
    tracesGroup.appendChild(
      svgEl(
        "circle",
        { cx: last[0].toFixed(1), cy: last[1].toFixed(1), r: "5" },
        `disp-scope-halo disp-scope-dot--${trace.tone}`,
      ),
    );
    tracesGroup.appendChild(
      svgEl(
        "circle",
        { cx: last[0].toFixed(1), cy: last[1].toFixed(1), r: "2.6" },
        `disp-scope-dot disp-scope-dot--${trace.tone}`,
      ),
    );

    if (trace.projected) {
      const endX = W - padR;
      const endY = toY(trace.projected.toPct);
      tracesGroup.appendChild(
        svgEl(
          "line",
          {
            x1: last[0].toFixed(1),
            y1: last[1].toFixed(1),
            x2: String(endX),
            y2: endY.toFixed(1),
            "stroke-dasharray": "5 4",
          },
          `disp-scope-proj disp-scope-line--${trace.tone}`,
        ),
      );
      tracesGroup.appendChild(
        svgEl("circle", { cx: String(endX), cy: endY.toFixed(1), r: "3.5" }, "disp-scope-dot disp-scope-dot--crimson"),
      );
      pendingCallouts.push({
        rawY: endY,
        text: trace.callout ?? "+100%",
        tone: "alert",
      });
    } else {
      const lastVal = trace.points[trace.points.length - 1].avg;
      const text =
        trace.callout ??
        (config.unit === "%"
          ? `${lastVal.toFixed(1)}%`
          : lastVal < 1
            ? "<1ms"
            : `${Math.round(lastVal)}ms`);
      pendingCallouts.push({
        rawY: last[1],
        text,
        tone: trace.tone,
      });
    }
  }
  svg.appendChild(tracesGroup);

  // Right-edge anti-collision callout pills
  if (pendingCallouts.length > 0) {
    const resolvedYs = resolveCalloutYs(
      pendingCallouts.map((c) => c.rawY),
      padT + 9,
      padT + ih - 9,
      20,
    );
    const calloutGroup = svgEl("g", undefined, "disp-scope-callouts");
    pendingCallouts.forEach((c, idx) => {
      const cy = resolvedYs[idx];
      const g = svgEl("g", {
        transform: `translate(${W - padR + 7}, ${(cy - 9).toFixed(1)})`,
      });
      g.appendChild(
        svgEl(
          "rect",
          { width: "68", height: "18", rx: "4" },
          `disp-scope-pill-bg disp-scope-pill-bg--${c.tone}`,
        ),
      );
      const t = svgEl(
        "text",
        { x: "34", y: "12.5", "text-anchor": "middle" },
        `disp-scope-pill-text disp-scope-pill-text--${c.tone}`,
      );
      t.textContent = c.text;
      g.appendChild(t);
      calloutGroup.appendChild(g);
    });
    svg.appendChild(calloutGroup);
  }

  return svg;
}

/// Glowing rectangular LED pips for monitored services (capped at 10 visual pips).
export function serviceLedPips(running: number, expected: number): HTMLElement {
  const wrap = document.createElement("span");
  wrap.className = "disp-svc-leds";
  wrap.setAttribute("aria-label", `${running} of ${expected} services running`);

  const text = document.createElement("span");
  text.className = "disp-svc-count";
  text.textContent = `${running}/${expected} SVC`;
  wrap.appendChild(text);

  const pips = document.createElement("span");
  pips.className = "disp-pips";
  pips.setAttribute("aria-hidden", "true");

  const visualTotal = Math.min(Math.max(expected, 0), 10);
  const visualUp =
    expected <= 10
      ? Math.min(Math.max(running, 0), visualTotal)
      : Math.round((Math.min(Math.max(running, 0), expected) / expected) * visualTotal);

  for (let i = 0; i < visualTotal; i++) {
    const pip = document.createElement("span");
    pip.className = i < visualUp ? "disp-pip" : "disp-pip disp-pip--bad";
    pips.appendChild(pip);
  }
  wrap.appendChild(pips);
  return wrap;
}
