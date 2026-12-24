// The timeline bar: one target's rolled-up state across a window, drawn as
// coloured bands.
//
// Rationale: lib/timeline.ts's rollup decides each band's kind and its
// place as fractions of the window; this builder only draws them. Each band
// is a div with class `band band-<kind>` whose colour comes from style.css
// (the state tokens), and whose place is set through the CSSOM
// (`style.left`, `style.width`), which the strict CSP allows, never a style
// attribute or markup. Colour is never the only sign of a state: the bar is
// one image whose aria-label lists every non-up band in words
// (timelineLabel), and the legend beside it pairs each colour with its
// status icon.

import { STATUS_GLYPH } from "../lib/status";
import type { Band } from "../lib/timeline";

/// A fraction of the window (0..1) as a CSS percentage.
function percent(fraction: number): string {
  return `${Math.min(Math.max(fraction, 0), 1) * 100}%`;
}

function bandClock(ms: number): string {
  return new Date(ms).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
}

/// One target's bar: a div per band positioned with CSSOM left/width (%),
/// class `band band-<kind>`, role="img", aria-label = label.
export function timelineBar(bands: Band[], label: string): HTMLDivElement {
  const bar = document.createElement("div");
  bar.className = "timeline-bar";
  bar.setAttribute("role", "img");
  bar.setAttribute("aria-label", label);
  for (const b of bands) {
    const el = document.createElement("div");
    el.className = `band band-${b.kind}`;
    el.style.left = percent(b.left);
    el.style.width = percent(b.width);
    el.title = `${STATUS_GLYPH[b.kind].label} · ${bandClock(b.from)}–${bandClock(b.to)}`;
    bar.appendChild(el);
  }
  return bar;
}
