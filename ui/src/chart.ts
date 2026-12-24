// Draws a ChartModel (./lib/chart.ts) as an interactive inline SVG with a
// compact summary strip (Latest · Avg · Min · Max) and a CSP-safe hover
// crosshair + tooltip.
//
// Rationale: all the arithmetic is in the tested pure module; this file only
// turns its paths and ticks into elements and wires pointer hover to the
// plotted points. Colours come from CSS variables only (see style.css), never
// state colours: a chart shows a trend, not a verdict.

import { CHART_PAD, type ChartModel } from "./lib/chart";
import { formatSampleValue, formatValue } from "./lib/format";

const SVG_NS = "http://www.w3.org/2000/svg";

/// Numbers each chart's gradient id.
let gradientCount = 0;

/// The area under one line path: the line, down to the plot's bottom edge
/// at its last x, back along the bottom to its first x, closed. The path is
/// the model's own "M<x> <y> L<x> <y> ..." text.
function areaUnder(line: string, bottom: number): string | null {
  const xs = [...line.matchAll(/[ML](-?[\d.]+) /g)].map((m) => m[1]);
  if (xs.length < 2) return null;
  return `${line} L${xs[xs.length - 1]} ${bottom.toFixed(1)} L${xs[0]} ${bottom.toFixed(1)} Z`;
}

function svgEl<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs: Record<string, string | number>,
): SVGElementTagNameMap[K] {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, String(v));
  return el;
}

function fmtVal(value: number, model: ChartModel): string {
  return model.unit === null ? formatSampleValue(value) : formatValue(value, model.unit);
}

/// The chart for `model`, or a note when it has no points. `label` names
/// what is charted for screen readers, e.g. "Response time over 24 h".
export function renderChart(model: ChartModel, label: string): Element {
  if (model.empty) {
    const p = document.createElement("p");
    p.className = "note";
    p.textContent = "no samples in this range";
    return p;
  }

  const wrap = document.createElement("div");
  wrap.className = "chart-wrap";

  if (model.points.length > 0) {
    const latest = model.points[model.points.length - 1].avg;
    const avg = model.points.reduce((sum, p) => sum + p.avg, 0) / model.points.length;
    const min = Math.min(...model.points.map((p) => p.min));
    const max = Math.max(...model.points.map((p) => p.max));

    const summary = document.createElement("dl");
    summary.className = "chart-summary";
    for (const [name, val] of [
      ["Latest", latest],
      ["Avg", avg],
      ["Min", min],
      ["Max", max],
    ] as const) {
      const item = document.createElement("div");
      item.className = "chart-stat";
      const dt = document.createElement("dt");
      dt.textContent = name;
      const dd = document.createElement("dd");
      dd.textContent = fmtVal(val, model);
      item.append(dt, dd);
      summary.appendChild(item);
    }
    wrap.appendChild(summary);
  }

  const plot = document.createElement("div");
  plot.className = "chart-plot";

  const svg = svgEl("svg", {
    class: "chart",
    viewBox: `0 0 ${model.width} ${model.height}`,
    role: "img",
    "aria-label": label,
  });

  // Gridlines and value labels first, so the data draws over them.
  for (const t of model.yTicks) {
    svg.appendChild(
      svgEl("line", {
        class: "chart-axis",
        x1: CHART_PAD.left,
        x2: model.width - CHART_PAD.right,
        y1: t.y,
        y2: t.y,
      }),
    );
    const text = svgEl("text", {
      class: "chart-axis",
      x: CHART_PAD.left - 6,
      y: t.y,
      "text-anchor": "end",
      "dominant-baseline": "middle",
    });
    text.textContent = t.label;
    svg.appendChild(text);
  }

  // Time labels, centred on their ticks; one that would leave the chart
  // is pulled inward (the model's `anchor`).
  for (const t of model.xTicks) {
    const text = svgEl("text", {
      class: "chart-axis",
      x: t.x,
      y: model.height - 6,
      "text-anchor": t.anchor,
    });
    text.textContent = t.label;
    svg.appendChild(text);
  }

  // The accent fading to nothing under the line.
  const fillId = `chart-fill-${++gradientCount}`;
  const gradient = svgEl("linearGradient", { id: fillId, x1: 0, y1: 0, x2: 0, y2: 1 });
  gradient.append(
    svgEl("stop", { class: "chart-fill-top", offset: "0%" }),
    svgEl("stop", { class: "chart-fill-bottom", offset: "100%" }),
  );
  const defs = svgEl("defs", {});
  defs.appendChild(gradient);
  svg.appendChild(defs);
  const bottom = model.height - CHART_PAD.bottom;
  for (const line of model.lines) {
    const d = areaUnder(line, bottom);
    if (d) svg.appendChild(svgEl("path", { class: "chart-fill", d, fill: `url(#${fillId})` }));
  }

  for (const d of model.bands) svg.appendChild(svgEl("path", { class: "chart-band", d }));
  for (const d of model.lines) svg.appendChild(svgEl("path", { class: "chart-line", d }));
  for (const dot of model.dots) {
    svg.appendChild(svgEl("circle", { class: "chart-line", cx: dot.x, cy: dot.y, r: 3 }));
  }

  // CSP-safe interactive crosshair + tooltip (visibility via CSS class, never inline style).
  if (model.points.length > 0) {
    const crosshair = svgEl("line", {
      class: "chart-crosshair chart-hover-hidden",
      x1: 0,
      x2: 0,
      y1: CHART_PAD.top,
      y2: bottom,
    });

    const hoverDot = svgEl("circle", {
      class: "chart-hover-dot chart-hover-hidden",
      cx: 0,
      cy: 0,
      r: 4,
    });
    svg.append(crosshair, hoverDot);

    const tooltip = document.createElement("div");
    tooltip.className = "chart-tooltip";
    tooltip.hidden = true;
    const tipTime = document.createElement("div");
    tipTime.className = "chart-tooltip-time";
    const tipVal = document.createElement("div");
    tipVal.className = "chart-tooltip-val";
    const tipRange = document.createElement("div");
    tipRange.className = "chart-tooltip-range";
    tooltip.append(tipTime, tipVal, tipRange);

    const hideHover = (): void => {
      crosshair.classList.add("chart-hover-hidden");
      hoverDot.classList.add("chart-hover-hidden");
      tooltip.hidden = true;
    };

    svg.addEventListener("pointermove", (ev: PointerEvent) => {
      const rect = svg.getBoundingClientRect();
      if (!(rect.width > 0)) return;
      const svgX = ((ev.clientX - rect.left) / rect.width) * model.width;
      let nearest = model.points[0];
      let best = Math.abs(nearest.x - svgX);
      for (let i = 1; i < model.points.length; i++) {
        const dist = Math.abs(model.points[i].x - svgX);
        if (dist < best) {
          best = dist;
          nearest = model.points[i];
        }
      }
      crosshair.setAttribute("x1", nearest.x.toFixed(1));
      crosshair.setAttribute("x2", nearest.x.toFixed(1));
      crosshair.classList.remove("chart-hover-hidden");
      hoverDot.setAttribute("cx", nearest.x.toFixed(1));
      hoverDot.setAttribute("cy", nearest.y.toFixed(1));
      hoverDot.classList.remove("chart-hover-hidden");

      tipTime.textContent = new Date(nearest.t).toLocaleString([], {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      });
      tipVal.textContent = `Avg ${fmtVal(nearest.avg, model)}`;
      tipRange.textContent =
        nearest.min === nearest.max
          ? ""
          : `Min ${fmtVal(nearest.min, model)} · Max ${fmtVal(nearest.max, model)}`;
      tipRange.hidden = nearest.min === nearest.max;

      const pct = Math.min(Math.max((nearest.x / model.width) * 100, 12), 88);
      tooltip.style.left = `${pct}%`;
      tooltip.hidden = false;
    });
    svg.addEventListener("pointerleave", hideHover);

    plot.append(svg, tooltip);
  } else {
    plot.appendChild(svg);
  }

  wrap.appendChild(plot);
  return wrap;
}
