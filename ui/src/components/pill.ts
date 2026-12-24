// The status pill: a state's icon and a few words about it, in one
// rounded chip.
//
// Rationale: the spec's component list has a pill (state text with icon)
// for a place that names a state in words, such as the target page's
// header ("degraded for 3m"). The words carry the state, so the icon
// inside is decoration to a screen reader and the pill never reads the
// state twice. The colour comes from style.css's `.pill-<kind>` rules.

import type { StatusKind } from "../lib/status";
import { statusIcon } from "./status-icon";

/// A span.pill.pill-<kind>: the kind's status icon, then span.pill-text
/// holding `text`, which must name the state.
export function pill(kind: StatusKind, text: string): HTMLSpanElement {
  const el = document.createElement("span");
  el.className = `pill pill-${kind}`;
  const icon = statusIcon(kind);
  icon.setAttribute("aria-hidden", "true");
  const words = document.createElement("span");
  words.className = "pill-text";
  words.textContent = text;
  el.append(icon, words);
  return el;
}
