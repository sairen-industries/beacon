// Design-token parsing and WCAG contrast, for the build-time contrast check.
//
// Rationale: tokens.css holds every colour of both themes. A unit test
// parses that file and checks each listed foreground/background pair
// against its WCAG minimum, so a token edit that makes text or a status
// colour unreadable in either theme fails the build instead of shipping.
// The parser is deliberately small: it understands only the shape
// tokens.css uses (top-level `:root` blocks for the dark default, and
// `:root` blocks inside `@media (prefers-color-scheme: light)` for the
// light override), and ignores every other rule.

/** Every token name the UI requires, in both themes. */
export const REQUIRED_TOKENS: readonly string[] = [
  "--bg",
  "--surface",
  "--surface-2",
  "--border",
  "--fg",
  "--muted",
  "--accent",
  "--accent-soft",
  "--up",
  "--degraded",
  "--down",
  "--unknown",
  "--unmeasured",
  "--on-state",
  "--banner-bg",
  "--banner-fg",
  "--radius-sm",
  "--radius",
  "--radius-lg",
  "--shadow-card",
  "--shadow-raised",
  "--space-1",
  "--space-2",
  "--space-3",
  "--space-4",
  "--space-5",
  "--font",
  "--text-sm",
  "--text",
  "--text-md",
  "--text-lg",
  "--text-xl",
];

const STATES = ["--up", "--degraded", "--down", "--unknown", "--unmeasured"] as const;

/** [foreground token, background token, minimum ratio]. */
export const CONTRAST_PAIRS: ReadonlyArray<readonly [string, string, number]> = [
  ...(["--fg", "--muted"] as const).flatMap((fg) =>
    (["--bg", "--surface", "--surface-2"] as const).map((bg) => [fg, bg, 4.5] as const),
  ),
  // The accent colours links and focus rings, so it is held to the text ratio.
  ["--accent", "--surface", 4.5],
  // State colours are non-text marks (icons, bars): WCAG's 3:1.
  ...STATES.map((s) => [s, "--surface", 3.0] as const),
  // The glyph inside a status icon is text on the state colour.
  ...STATES.map((s) => ["--on-state", s, 4.5] as const),
  ["--banner-fg", "--banner-bg", 4.5],
];

/** One parsed rule: its selector or at-rule prelude, and its body. */
interface Block {
  prelude: string;
  body: string;
}

/** The top-level blocks of a stylesheet, by brace matching. */
function blocks(css: string): Block[] {
  const out: Block[] = [];
  let depth = 0;
  let start = 0;
  let open = 0;
  for (let i = 0; i < css.length; i++) {
    const c = css[i];
    if (c === "{") {
      if (depth === 0) open = i;
      depth++;
    } else if (c === "}") {
      depth--;
      if (depth === 0) {
        out.push({ prelude: css.slice(start, open).trim(), body: css.slice(open + 1, i) });
        start = i + 1;
      }
    } else if (c === ";" && depth === 0) {
      // A top-level statement such as @import: not a block.
      start = i + 1;
    }
  }
  return out;
}

/** The custom properties declared in a rule body. */
function declarations(body: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const decl of body.split(";")) {
    const colon = decl.indexOf(":");
    if (colon < 0) continue;
    const name = decl.slice(0, colon).trim();
    if (!name.startsWith("--")) continue;
    out[name] = decl.slice(colon + 1).trim();
  }
  return out;
}

/** Custom properties per theme, from tokens.css: `dark` is the `:root`
 *  default, `light` the `@media (prefers-color-scheme: light)` override
 *  merged over it. */
export function parseTokens(css: string): {
  dark: Record<string, string>;
  light: Record<string, string>;
} {
  const text = css.replace(/\/\*[\s\S]*?\*\//g, "");
  const dark: Record<string, string> = {};
  const lightOverride: Record<string, string> = {};
  for (const { prelude, body } of blocks(text)) {
    if (prelude === ":root") {
      Object.assign(dark, declarations(body));
    } else if (/^@media\b.*\(\s*prefers-color-scheme\s*:\s*light\s*\)/.test(prelude)) {
      for (const inner of blocks(body)) {
        if (inner.prelude === ":root") Object.assign(lightOverride, declarations(inner.body));
      }
    }
  }
  return { dark, light: { ...dark, ...lightOverride } };
}

/** WCAG relative luminance of an opaque `#rrggbb` colour. */
function luminance(hex: string): number {
  const m = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(hex ?? "");
  if (!m) throw new Error(`not an opaque #rrggbb colour: ${String(hex)}`);
  const [r, g, b] = m.slice(1).map((h) => {
    const c = parseInt(h, 16) / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** WCAG 2.x contrast ratio of two `#rrggbb` colours, 1..21. */
export function contrastRatio(a: string, b: string): number {
  const la = luminance(a);
  const lb = luminance(b);
  return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05);
}
