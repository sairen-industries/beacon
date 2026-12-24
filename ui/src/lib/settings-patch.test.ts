import { describe, expect, it } from "vitest";
import { fieldText, settingsPatch, untouchedValue, urlRequired, urlToSend } from "./settings-patch";

const loaded = { "web-vitals": { tls: { warn_days: 20, critical_days: 5 }, dns: { expected_addresses: ["1.2.3.4"] } } };

describe("settingsPatch", () => {
  it("sends nothing when nothing changed, even for arrays and numbers shown as text", () => {
    const edited = { "web-vitals": { tls: { warn_days: 20, critical_days: 5 }, dns: { expected_addresses: ["1.2.3.4"] } } };
    expect(settingsPatch(loaded, edited, [])).toBeNull();
  });
  it("sends only the changed key", () => {
    const edited = { "web-vitals": { tls: { warn_days: 30, critical_days: 5 } } };
    expect(settingsPatch(loaded, edited, [])).toEqual({ "web-vitals": { tls: { warn_days: 30 } } });
  });
  it("sends null for a blanked key that was set, and nothing for one that was not", () => {
    // `nulls` lists the fields left blank; only a configured one has a key to remove.
    expect(settingsPatch(loaded, {}, [["web-vitals", "tls", "warn_days"], ["web-vitals", "perf", "interval"]])).toEqual({
      "web-vitals": { tls: { warn_days: null } },
    });
  });
  it("sends a newly set key", () => {
    expect(settingsPatch({}, { "web-vitals": { perf: { ttfb_budget: "800ms" } } }, [])).toEqual({
      "web-vitals": { perf: { ttfb_budget: "800ms" } },
    });
  });
});

describe("urlToSend", () => {
  it("omits an untouched redacted URL so its credentials are kept", () => {
    expect(urlToSend("https://example.com/health", " https://example.com/health ")).toBeUndefined();
    expect(urlToSend("https://example.com/health", "https://example.org/")).toBe("https://example.org/");
  });
  it("omits a blank URL when the config could not be loaded, and sends a typed one", () => {
    expect(urlToSend(null, "  ")).toBeUndefined();
    expect(urlToSend(null, " https://example.org/ ")).toBe("https://example.org/");
  });
  it("omits a blank URL when the config loaded too, keeping the configured URL", () => {
    expect(urlToSend("https://example.com/health", "  ")).toBeUndefined();
  });
});

describe("urlRequired", () => {
  it("requires the URL on the add form only, so a blank edit reaches urlToSend", () => {
    expect(urlRequired(undefined, "url")).toBe(true);
    expect(urlRequired("shop", "url", "url")).toBe(false);
  });
  it("never requires a URL for a host, and requires one to switch a host target to a website", () => {
    expect(urlRequired(undefined, "host")).toBe(false);
    expect(urlRequired("db", "host", "host")).toBe(false);
    expect(urlRequired("shop", "host", "url")).toBe(false);
    // A host target has no URL to keep: a blank one would leave it a host.
    expect(urlRequired("db", "url", "host")).toBe(true);
  });
  it("never requires a URL for a heartbeat, and requires one to switch a heartbeat target to a website", () => {
    expect(urlRequired(undefined, "heartbeat")).toBe(false);
    expect(urlRequired("nightly", "heartbeat", "heartbeat")).toBe(false);
    // A heartbeat target has no URL to keep: a blank one would leave it a heartbeat.
    expect(urlRequired("nightly", "url", "heartbeat")).toBe(true);
  });
});

describe("fieldText and untouchedValue", () => {
  it("shows arrays comma-separated and numbers as text, and nothing for an unset key", () => {
    expect(fieldText(["1.2.3.4", "5.6.7.8"])).toBe("1.2.3.4, 5.6.7.8");
    expect(fieldText(20)).toBe("20");
    expect(fieldText("800ms")).toBe("800ms");
    expect(fieldText(undefined)).toBe("");
  });
  it("collects a pre-filled array or number left as text back as the loaded value", () => {
    const warn = untouchedValue(20, ` ${fieldText(20)} `);
    const addresses = untouchedValue(["1.2.3.4"], fieldText(["1.2.3.4"]));
    expect(warn).toBe(20);
    expect(addresses).toEqual(["1.2.3.4"]);
    const edited = { "web-vitals": { tls: { warn_days: warn, critical_days: 5 }, dns: { expected_addresses: addresses } } };
    expect(settingsPatch(loaded, edited, [])).toBeNull();
  });
  it("does not treat edited text or an unset key as untouched", () => {
    expect(untouchedValue(20, "21")).toBeUndefined();
    expect(untouchedValue(["1.2.3.4"], "1.2.3.4, 5.6.7.8")).toBeUndefined();
    expect(untouchedValue(["1.2.3.4"], "")).toBeUndefined();
    expect(untouchedValue(undefined, "")).toBeUndefined();
  });
});
