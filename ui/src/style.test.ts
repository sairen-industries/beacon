// style.css's layout rules, read as the text the browser loads.
//
// Rationale: happy-dom does not apply media queries by viewport width, so a
// phone-only rule cannot be checked through getComputedStyle. These tests
// read style.css itself (`?raw`, which vite.config.ts lets through) and
// check what a phone and a keyboard user get: the declarations each media
// block gives a selector, and which selector lists share a rule.

import { describe, expect, it } from "vitest";
import styleCss from "./style.css?raw";

/// One rule: its selector list (split, trimmed) and its declarations.
interface Rule {
  selectors: string[];
  declarations: Map<string, string>;
}

/// The text between `open` (an index just past a `{`) and its matching `}`.
function block(css: string, open: number): { body: string; end: number } {
  let depth = 1;
  let i = open;
  while (i < css.length && depth > 0) {
    if (css[i] === "{") depth += 1;
    else if (css[i] === "}") depth -= 1;
    i += 1;
  }
  return { body: css.slice(open, i - 1), end: i };
}

/// The plain rules in `css` (no nested at-rules), in order.
function rules(css: string): Rule[] {
  const out: Rule[] = [];
  let i = 0;
  while (i < css.length) {
    const brace = css.indexOf("{", i);
    if (brace === -1) break;
    const head = css.slice(i, brace).trim();
    const { body, end } = block(css, brace + 1);
    if (!head.startsWith("@")) {
      const declarations = new Map<string, string>();
      for (const decl of body.split(";")) {
        const colon = decl.indexOf(":");
        if (colon === -1) continue;
        declarations.set(decl.slice(0, colon).trim(), decl.slice(colon + 1).trim().replace(/\s+/g, " "));
      }
      out.push({ selectors: head.split(",").map((s) => s.trim()), declarations });
    }
    i = end;
  }
  return out;
}

/// style.css with its comments removed.
const CSS = styleCss.replace(/\/\*[\s\S]*?\*\//g, "");

/// Every `@media <query>` block, in file order: where it starts and its rules.
function mediaBlocks(query: string): { at: number; rules: Rule[] }[] {
  const out: { at: number; rules: Rule[] }[] = [];
  const head = `@media ${query}`;
  let at = CSS.indexOf(head);
  while (at !== -1) {
    const brace = CSS.indexOf("{", at);
    const { body, end } = block(CSS, brace + 1);
    out.push({ at, rules: rules(body) });
    at = CSS.indexOf(head, end);
  }
  return out;
}

/// The rules inside every `@media <query>` block, in file order.
function mediaRules(query: string): Rule[] {
  return mediaBlocks(query).flatMap((b) => b.rules);
}

/// Where the last `@media <query>` block that sets `property` on
/// `selector` starts, or -1.
function lastBlockSetting(query: string, selector: string, property: string): number {
  const found = mediaBlocks(query).filter((b) => lastValue(b.rules, selector, property) !== undefined);
  return found.length === 0 ? -1 : found[found.length - 1].at;
}

/// The last value `property` gets for `selector` among `list`, as the
/// cascade would pick it, or undefined.
function lastValue(list: Rule[], selector: string, property: string): string | undefined {
  let value: string | undefined;
  for (const r of list) {
    if (r.selectors.includes(selector) && r.declarations.has(property)) value = r.declarations.get(property);
  }
  return value;
}

describe("style.css", () => {
  it("phone_cards_are_two_columns_then_one", () => {
    expect(lastValue(mediaRules("(max-width: 720px)"), ".metric-cards", "grid-template-columns")).toBe(
      "repeat(2, minmax(0, 1fr))",
    );
    expect(lastValue(mediaRules("(max-width: 359px)"), ".metric-cards", "grid-template-columns")).toBe("1fr");
    // The 359 px rule comes after the 720 px one, so it wins below 360 px.
    const narrow = lastBlockSetting("(max-width: 359px)", ".metric-cards", "grid-template-columns");
    const phone = lastBlockSetting("(max-width: 720px)", ".metric-cards", "grid-template-columns");
    expect(phone).toBeGreaterThan(-1);
    expect(narrow).toBeGreaterThan(phone);
  });

  it("the_check_in_commands_share_the_focus_ring", () => {
    const ring = rules(CSS).find((r) => r.selectors.includes(".table-scroll:focus-visible"));
    expect(ring, "the shared focus ring rule").toBeDefined();
    expect(ring!.selectors).toContain(".ping-examples:focus-visible");
  });

  it("the_notices_about_beacon_stay_in_view_while_the_page_scrolls", () => {
    // "Can't reach BEACON" and BEACON's own trouble sit at the top of the
    // main pane, which scrolls: they stick there, opaque, above the page
    // and under the phone's top bar and its menu, and stay in the flow, so
    // unscrolled they cover nothing.
    const plain = rules(CSS);
    expect(lastValue(plain, ".app-notices", "position")).toBe("sticky");
    expect(lastValue(plain, ".app-notices", "top")).toBe("0");
    expect(lastValue(plain, ".app-notices", "background")).toBe("var(--bg)");
    const z = Number(lastValue(plain, ".app-notices", "z-index"));
    expect(z).toBeGreaterThan(3); // the map's own layers
    expect(z).toBeLessThan(Number(lastValue(mediaRules("(max-width: 720px)"), ".topbar", "z-index")));

    // At phone width: below the 56 px top bar, and nothing turns it off.
    const phone = mediaRules("(max-width: 720px)");
    expect(lastValue(phone, ".topbar", "height")).toBe("56px");
    expect(lastValue(phone, ".app-notices", "top")).toBe("56px");
    for (const query of ["(max-width: 720px)", "(max-width: 359px)"]) {
      for (const property of ["position", "display", "visibility"]) {
        expect(lastValue(mediaRules(query), ".app-notices", property), `${query} ${property}`).toBeUndefined();
      }
    }
  });

  it("the_phase_legend_shares_the_timeline_legends_rules", () => {
    for (const selector of [".timeline-legend", ".timeline-legend li"]) {
      const rule = rules(CSS).find((r) => r.selectors.includes(selector));
      expect(rule, `the ${selector} rule`).toBeDefined();
      expect(rule!.selectors).toContain(selector.replace("timeline-legend", "phase-legend"));
    }
  });
});
