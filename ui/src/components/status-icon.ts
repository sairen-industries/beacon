// The status icon: a small filled circle holding a glyph.
//
// Rationale: health is never shown by colour alone. Each kind has its own
// glyph (lib/status.ts's STATUS_GLYPH) and an aria-label, so the state reads
// without colour vision and to a screen reader. Every screen draws a state
// through this one builder, so the shapes cannot drift apart. The colours
// come from style.css's `.status-<kind>` rules, which read the state tokens.

import { STATUS_GLYPH, type StatusKind } from "../lib/status";

/// A span.status-icon.status-<kind> holding the glyph, role="img",
/// aria-label = `label ?? STATUS_GLYPH[kind].label`.
export function statusIcon(kind: StatusKind, label?: string): HTMLSpanElement {
  const icon = document.createElement("span");
  icon.className = `status-icon status-${kind}`;
  icon.setAttribute("role", "img");
  icon.setAttribute("aria-label", label ?? STATUS_GLYPH[kind].label);
  icon.textContent = STATUS_GLYPH[kind].glyph;
  return icon;
}
