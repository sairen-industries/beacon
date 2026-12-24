// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { STATUS_GLYPH, STATUS_ORDER } from "../lib/status";
import { statusIcon } from "./status-icon";

describe("statusIcon", () => {
  it.each(STATUS_ORDER)("draws %s with its glyph, class, role and label", (kind) => {
    const icon = statusIcon(kind);
    expect(icon.tagName).toBe("SPAN");
    expect(icon.textContent).toBe(STATUS_GLYPH[kind].glyph);
    expect(icon.classList.contains("status-icon")).toBe(true);
    expect(icon.classList.contains(`status-${kind}`)).toBe(true);
    expect(icon.getAttribute("role")).toBe("img");
    expect(icon.getAttribute("aria-label")).toBe(STATUS_GLYPH[kind].label);
  });

  it("uses a passed label in place of the kind's", () => {
    const icon = statusIcon("down", "down for 5 minutes");
    expect(icon.getAttribute("aria-label")).toBe("down for 5 minutes");
    expect(icon.textContent).toBe(STATUS_GLYPH.down.glyph);
  });

  it("gives every kind its own glyph", () => {
    const glyphs = STATUS_ORDER.map((k) => statusIcon(k).textContent);
    expect(new Set(glyphs).size).toBe(STATUS_ORDER.length);
  });
});
