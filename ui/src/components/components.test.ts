// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { banner, saveBanner } from "./banner";
import { button } from "./button";
import { card, setCardHighlight } from "./card";
import { emptyState } from "./empty-state";
import { fieldError, showFieldError } from "./field-error";
import { pageHeader } from "./page-header";
import { pill } from "./pill";

describe("card", () => {
  it("is a .card with no highlight by default", () => {
    const el = card();
    expect(el.classList.contains("card")).toBe(true);
    expect(Array.from(el.classList).some((c) => c.startsWith("card-highlight"))).toBe(false);
  });

  it("takes extra classes, and setCardHighlight gives it a state's edge", () => {
    const el = card({ className: "metric-card wide" });
    setCardHighlight(el, "down");
    expect(Array.from(el.classList)).toEqual(
      expect.arrayContaining(["card", "card-highlight", "card-highlight-down", "metric-card", "wide"]),
    );
  });

  it("setCardHighlight replaces an earlier edge, and null removes it", () => {
    const el = card({ className: "metric-card" });
    setCardHighlight(el, "down");
    setCardHighlight(el, "degraded");
    expect(Array.from(el.classList)).toEqual(
      expect.arrayContaining(["card", "metric-card", "card-highlight", "card-highlight-degraded"]),
    );
    expect(el.classList.contains("card-highlight-down")).toBe(false);

    setCardHighlight(el, null);
    expect(Array.from(el.classList).some((c) => c.startsWith("card-highlight"))).toBe(false);
    expect(Array.from(el.classList)).toEqual(expect.arrayContaining(["card", "metric-card"]));
  });
});

describe("banner", () => {
  it("shows its text with its kind's class", () => {
    const el = banner("error", "Can't reach BEACON");
    expect(el.tagName).toBe("DIV");
    expect(Array.from(el.classList)).toEqual(expect.arrayContaining(["banner", "banner-error"]));
    expect(el.textContent).toBe("Can't reach BEACON");
    expect(el.hidden).toBe(false);
  });

  it("is hidden when it has no text", () => {
    expect(banner("info").hidden).toBe(true);
    expect(banner("info", "").hidden).toBe(true);
    expect(banner("info").classList.contains("banner-info")).toBe(true);
  });
});

describe("saveBanner", () => {
  it("a_save_banner_is_an_alert_and_starts_hidden", () => {
    const el = saveBanner();
    expect(el.getAttribute("role")).toBe("alert");
    expect(el.hidden).toBe(true);
    expect(el.className).toBe("banner banner-error form-save-banner");
    expect(el.textContent).toBe("");
  });
});

describe("button", () => {
  it.each(["primary", "secondary", "danger"] as const)("draws a %s button that never submits a form", (variant) => {
    const el = button("Save", variant);
    expect(el.tagName).toBe("BUTTON");
    expect(el.type).toBe("button");
    expect(el.textContent).toBe("Save");
    expect(Array.from(el.classList)).toEqual(expect.arrayContaining(["btn", `btn-${variant}`]));
  });
});

describe("pageHeader", () => {
  it("puts the title in an h1", () => {
    const el = pageHeader("Settings");
    expect(el.classList.contains("page-header")).toBe(true);
    expect(el.querySelector("h1")?.textContent).toBe("Settings");
    expect(el.querySelector(".page-meta")).toBeNull();
    expect(el.querySelector(".page-actions")).toBeNull();
  });

  it("puts the meta elements under the title in order, then the actions", () => {
    const state = document.createElement("span");
    const url = document.createElement("p");
    const action = document.createElement("button");
    const el = pageHeader("shop", { meta: [state, url], actions: [action] });
    const h1 = el.querySelector("h1")!;
    expect(h1.textContent).toBe("shop");
    expect(h1.nextElementSibling).toBe(state);
    expect(state.nextElementSibling).toBe(url);
    expect(el.querySelector(".page-actions")?.contains(action)).toBe(true);
  });
});

describe("pill", () => {
  it("holds the kind's icon, hidden from a screen reader, then the words", () => {
    const el = pill("degraded", "degraded for 3m");
    expect(el.tagName).toBe("SPAN");
    expect(Array.from(el.classList)).toEqual(expect.arrayContaining(["pill", "pill-degraded"]));
    const icon = el.firstElementChild;
    expect(icon?.classList.contains("status-icon")).toBe(true);
    expect(icon?.classList.contains("status-degraded")).toBe(true);
    // The words name the state; the icon must not say it a second time.
    expect(icon?.getAttribute("aria-hidden")).toBe("true");
    expect(el.querySelector(".pill-text")?.textContent).toBe("degraded for 3m");
  });
});

describe("fieldError", () => {
  it("is a hidden p.field-error named for its input, tied to it only while shown", () => {
    const input = document.createElement("input");
    input.id = "timeout";
    const error = fieldError(input.id);
    expect(error.tagName).toBe("P");
    expect(error.classList.contains("field-error")).toBe(true);
    expect(error.id).toBe("timeout-error");
    expect(error.getAttribute("role")).toBe("alert");
    expect(error.hidden).toBe(true);

    showFieldError(input, error, "must be greater than zero");
    expect(error.hidden).toBe(false);
    expect(error.textContent).toBe("must be greater than zero");
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(input.getAttribute("aria-describedby")).toBe("timeout-error");

    showFieldError(input, error, null);
    expect(error.hidden).toBe(true);
    expect(error.textContent).toBe("");
    expect(input.hasAttribute("aria-invalid")).toBe(false);
    expect(input.hasAttribute("aria-describedby")).toBe(false);
  });
});

describe("emptyState", () => {
  it("is a p.empty-state with its text", () => {
    const el = emptyState("No targets yet.");
    expect(el.tagName).toBe("P");
    expect(el.classList.contains("empty-state")).toBe(true);
    expect(el.textContent).toBe("No targets yet.");
  });
});
