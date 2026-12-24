import { describe, expect, it } from "vitest";
import styleCss from "../style.css?raw";
import tokensCss from "../tokens.css?raw";
import { CONTRAST_PAIRS, contrastRatio, parseTokens, REQUIRED_TOKENS } from "./contrast";

const themes = parseTokens(tokensCss);
for (const theme of ["dark", "light"] as const) {
  describe(`${theme} theme`, () => {
    it("defines every required token", () => {
      expect(REQUIRED_TOKENS.filter((t) => !(t in themes[theme]))).toEqual([]);
    });
    it.each(CONTRAST_PAIRS)("%s on %s meets %s:1", (fg, bg, min) => {
      expect(contrastRatio(themes[theme][fg], themes[theme][bg])).toBeGreaterThanOrEqual(min);
    });
  });
}
it("computes known ratios", () => {
  expect(contrastRatio("#000000", "#ffffff")).toBeCloseTo(21, 1);
  expect(contrastRatio("#777777", "#ffffff")).toBeCloseTo(4.48, 1);
});

// State colours are only held to 3:1 (non-text marks) by CONTRAST_PAIRS. A
// style.css rule that draws text in one must still meet the text ratio on
// the page background it sits on.
const STATE_TOKENS = ["--up", "--degraded", "--down", "--unknown", "--unmeasured"];
const stateTextTokens = [
  ...new Set(
    [...styleCss.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/(?<![\w-])color\s*:\s*var\((--[\w-]+)\)/g)]
      .map((m) => m[1])
      .filter((t) => STATE_TOKENS.includes(t)),
  ),
];
describe("text drawn in a state colour", () => {
  it("is found in style.css", () => {
    expect(stateTextTokens.length).toBeGreaterThan(0);
  });
  for (const theme of ["dark", "light"] as const) {
    it.each(stateTextTokens)(`%s on --bg meets 4.5:1 (${theme})`, (fg) => {
      expect(contrastRatio(themes[theme][fg], themes[theme]["--bg"])).toBeGreaterThanOrEqual(4.5);
    });
  }
});

// A zero tile on the home page's health summary is dimmed so the row keeps
// its shape without drawing the eye. Opacity on the whole tile fades its
// count and label below the text ratio (--muted at 45% on white is about
// 2.4:1), so only the icon may fade; the text takes a colour that is held
// to 4.5:1 above.
describe("a zero summary tile", () => {
  const rules = [...styleCss.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .map((m) => ({ selectors: m[1].split(",").map((s) => s.trim()), body: m[2] }))
    .filter((r) => r.selectors.some((s) => s.includes(".summary-tile.zero")));
  it("is styled in style.css", () => {
    expect(rules.length).toBeGreaterThan(0);
  });
  it("fades only its icon, never its text", () => {
    const faded = rules
      .filter((r) => /(?<![\w-])opacity\s*:/.test(r.body))
      .flatMap((r) => r.selectors)
      .filter((s) => !s.endsWith(".status-icon"));
    expect(faded).toEqual([]);
  });
  it("draws its text in a colour held to the text ratio", () => {
    const colours = rules.flatMap((r) => [...r.body.matchAll(/(?<![\w-])color\s*:\s*var\((--[\w-]+)\)/g)].map((m) => m[1]));
    expect(colours.filter((c) => c !== "--fg" && c !== "--muted")).toEqual([]);
  });
});
