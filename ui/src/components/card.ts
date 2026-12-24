// The card: a raised surface that groups one thing on a screen.
//
// Rationale: every screen groups its content into cards (the spec's soft
// modern style: surface, radius, shadow), so one builder owns the classes
// and style.css owns the look. A highlight is a coloured edge in a state's
// colour, for a card that needs attention (down, degraded or unmeasured);
// it is never the only sign of that state (a status icon inside says it in
// words). `setCardHighlight` is the one place those classes are set, for a
// card built here or for the target page's metric cards, which are buttons
// and so are not built by `card()`.

import type { AttentionKind } from "../lib/status";

/// A div.card; `className` adds its space-separated classes.
export function card(opts: { className?: string } = {}): HTMLElement {
  const el = document.createElement("div");
  el.classList.add("card");
  if (opts.className) el.classList.add(...opts.className.split(/\s+/).filter(Boolean));
  return el;
}

/// Set `el`'s highlight edge to `kind`'s colour, replacing any earlier
/// one; null removes it.
export function setCardHighlight(el: HTMLElement, kind: AttentionKind | null): void {
  for (const c of Array.from(el.classList)) if (c.startsWith("card-highlight")) el.classList.remove(c);
  if (kind) el.classList.add("card-highlight", `card-highlight-${kind}`);
}
