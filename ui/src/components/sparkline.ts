// The sparkline: one sample's trend over a window, as a glowing cyan SVG line
// with vertical gradient fill, dashed baseline, and terminal dot.
//
// Rationale: a problem card on the home page shows how its worst metric has
// moved over the day, so a glance tells a sudden spike from a slow slide.
// A trend is not a verdict, so the line takes --accent (style.css), never a
// state colour. It is built from SVG elements and attributes only, never
// markup or an inline style, so it runs under the strict CSP. Points are
// placed within the caller's `from`..`to` window (lib/home.ts trendWindow),
// not stretched to fill the box, so a metric that only started reporting an
// hour ago reads as such. Two points are the least that make a line: with
// fewer this returns null and the card says so in words, never an empty or
// `NaN` path.

import type { SeriesPointView } from "../api";

const SVG_NS = "http://www.w3.org/2000/svg";

/// The drawing's own units; the SVG scales to its box (style.css).
const WIDTH = 120;
const HEIGHT = 32;
/// Room above and below the line so its stroke and terminal dot are never clipped.
const PAD = 3;

let sparkGradientCount = 0;

/// An SVG polyline of each bucket's avg across [from, to] (epoch ms), in --accent,
/// with role="img" and aria-label `label`. Fewer than 2 points → null.
export function sparkline(points: SeriesPointView[], from: number, to: number, label: string): SVGSVGElement | null {
  const readings = points
    .map((p) => ({ at: Date.parse(p.at), value: p.avg }))
    .filter((p) => Number.isFinite(p.at) && Number.isFinite(p.value));
  if (readings.length < 2 || !(to > from)) return null;

  const values = readings.map((p) => p.value);
  const low = Math.min(...values);
  const high = Math.max(...values);
  const x = (at: number): number => Math.min(Math.max((at - from) / (to - from), 0), 1) * WIDTH;
  // A flat series draws a level line across the middle.
  const y = (value: number): number =>
    high === low ? HEIGHT / 2 : PAD + (1 - (value - low) / (high - low)) * (HEIGHT - 2 * PAD);

  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("class", "sparkline");
  svg.setAttribute("viewBox", `0 0 ${WIDTH} ${HEIGHT}`);
  svg.setAttribute("preserveAspectRatio", "none");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", label);

  // Vertical cyan gradient fade under the line (stops styled in style.css).
  const fillId = `spark-fill-${++sparkGradientCount}`;
  const defs = document.createElementNS(SVG_NS, "defs");
  const grad = document.createElementNS(SVG_NS, "linearGradient");
  grad.setAttribute("id", fillId);
  grad.setAttribute("x1", "0");
  grad.setAttribute("y1", "0");
  grad.setAttribute("x2", "0");
  grad.setAttribute("y2", "1");
  const stopTop = document.createElementNS(SVG_NS, "stop");
  stopTop.setAttribute("class", "sparkline-fill-top");
  stopTop.setAttribute("offset", "0%");
  const stopBottom = document.createElementNS(SVG_NS, "stop");
  stopBottom.setAttribute("class", "sparkline-fill-bottom");
  stopBottom.setAttribute("offset", "100%");
  grad.append(stopTop, stopBottom);
  defs.appendChild(grad);
  svg.appendChild(defs);

  // Subtle dashed baseline rule.
  const baseline = document.createElementNS(SVG_NS, "line");
  baseline.setAttribute("class", "sparkline-baseline");
  baseline.setAttribute("x1", "0");
  baseline.setAttribute("x2", String(WIDTH));
  baseline.setAttribute("y1", String(HEIGHT - 1));
  baseline.setAttribute("y2", String(HEIGHT - 1));
  svg.appendChild(baseline);

  const coords = readings.map((p) => ({ x: x(p.at), y: y(p.value) }));
  const pointStr = coords.map((p) => `${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(" ");

  const first = coords[0];
  const last = coords[coords.length - 1];
  const area = document.createElementNS(SVG_NS, "polygon");
  area.setAttribute("class", "sparkline-area");
  area.setAttribute("fill", `url(#${fillId})`);
  area.setAttribute(
    "points",
    `${first.x.toFixed(1)},${HEIGHT} ${pointStr} ${last.x.toFixed(1)},${HEIGHT}`,
  );
  svg.appendChild(area);

  const line = document.createElementNS(SVG_NS, "polyline");
  line.setAttribute("class", "sparkline-line");
  line.setAttribute("points", pointStr);
  svg.appendChild(line);

  // Bright terminal dot with soft outer halo.
  const halo = document.createElementNS(SVG_NS, "circle");
  halo.setAttribute("class", "sparkline-dot-halo");
  halo.setAttribute("cx", last.x.toFixed(1));
  halo.setAttribute("cy", last.y.toFixed(1));
  halo.setAttribute("r", "3.4");
  svg.appendChild(halo);

  const dot = document.createElementNS(SVG_NS, "circle");
  dot.setAttribute("class", "sparkline-dot");
  dot.setAttribute("cx", last.x.toFixed(1));
  dot.setAttribute("cy", last.y.toFixed(1));
  dot.setAttribute("r", "1.7");
  svg.appendChild(dot);

  return svg;
}
