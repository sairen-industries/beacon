// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { phaseLegend } from "./perf";

/// One fetch over plain http: no TLS phase.
const PLAIN_HTTP = { dns_ms: 12, connect_ms: 20.4, ttfb_ms: 65, transfer_ms: 1234, total_ms: 1331.4 };

describe("phaseLegend", () => {
  it("the_legend_names_each_phase_with_its_time", () => {
    const legend = phaseLegend(PLAIN_HTTP);
    expect(legend).not.toBeNull();
    expect(legend!.tagName).toBe("UL");
    expect(legend!.classList.contains("phase-legend")).toBe(true);
    const items = Array.from(legend!.querySelectorAll("li"));
    // One item per present phase, in fetch order, each in the ms formatter's words.
    expect(items.map((li) => li.textContent)).toEqual(["DNS 12 ms", "connect 20 ms", "first byte 65 ms", "transfer 1.2 s"]);
    // Each carries its phase's swatch, the bar's colour, hidden from screen
    // readers because the text already says it.
    const swatches = items.map((li) => li.querySelector(".legend-swatch"));
    expect(swatches.map((s) => s?.classList.contains("legend-swatch") && Array.from(s.classList).find((c) => c.startsWith("phase-")))).toEqual([
      "phase-dns",
      "phase-connect",
      "phase-ttfb",
      "phase-transfer",
    ]);
    for (const s of swatches) expect(s?.getAttribute("aria-hidden")).toBe("true");
  });

  it("has nothing to show without timings", () => {
    expect(phaseLegend({})).toBeNull();
    expect(phaseLegend({ total_ms: 0 })).toBeNull();
  });
});
