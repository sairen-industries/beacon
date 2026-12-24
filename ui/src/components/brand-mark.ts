// SAIREN BEACON Hex + ECG Pulse SVG mark built purely via createElementNS
// so it obeys the strict CSP (no innerHTML, no inline styles).

const SVG_NS = "http://www.w3.org/2000/svg";

function svgEl<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs: Record<string, string>,
): SVGElementTagNameMap[K] {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
}

/// Decorative SAIREN Hex + ECG Pulse mark (exact paths from sairen.co.uk/beacon).
/// Always aria-hidden because the adjacent "BEACON" wordmark carries the accessible name.
export function brandMark(size = 22): SVGSVGElement {
  const svg = svgEl("svg", {
    class: "brand-mark",
    viewBox: "0 0 64 64",
    width: String(size),
    height: String(size),
    "aria-hidden": "true",
    focusable: "false",
  });

  // Outer architectural hexagon
  svg.appendChild(
    svgEl("path", {
      class: "brand-mark-hex",
      d: "M32 4 L55 17 V47 L32 60 L9 47 V17 Z",
      fill: "none",
      "stroke-width": "3.2",
      "stroke-linejoin": "round",
    }),
  );

  // Inner telemetry ECG pulse accented in SAIREN Electric Cyan
  svg.appendChild(
    svgEl("path", {
      class: "brand-mark-pulse",
      d: "M14 32 H24 L28 22 L34 42 L38 28 L41 32 H50",
      fill: "none",
      "stroke-width": "3.4",
      "stroke-linecap": "round",
      "stroke-linejoin": "round",
    }),
  );

  return svg;
}

/// Crisp brand lockup: Hex + ECG mark paired with tracked uppercase BEACON
/// in Space Grotesk and subtle SAIREN mono micro-label.
export function brandLockup(size = 24, showSub = true): DocumentFragment {
  const frag = document.createDocumentFragment();
  frag.appendChild(brandMark(size));
  const text = document.createElement("span");
  text.className = "brand-lockup-text";
  const name = document.createElement("span");
  name.className = "brand-lockup-name";
  name.textContent = "BEACON";
  text.appendChild(name);
  if (showSub) {
    const sub = document.createElement("span");
    sub.className = "brand-lockup-sub";
    sub.setAttribute("aria-hidden", "true");
    sub.textContent = "SAIREN";
    text.appendChild(sub);
  }
  frag.appendChild(text);
  return frag;
}
