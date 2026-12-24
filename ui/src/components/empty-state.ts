// The empty state: a muted line saying there is nothing here, and why.
//
// Rationale: an empty list must say so in words, never render as a blank
// space a viewer could read as "still loading" or "all fine"; one builder
// keeps that line looking the same on every screen.

/// A p.empty-state holding `text`.
export function emptyState(text: string): HTMLParagraphElement {
  const el = document.createElement("p");
  el.className = "empty-state";
  el.textContent = text;
  return el;
}
