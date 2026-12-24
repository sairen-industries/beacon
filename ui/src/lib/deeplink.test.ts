import { describe, expect, it } from "vitest";
import { parseHash, targetHref } from "./deeplink";

describe("parseHash", () => {
  it("reads plain routes", () => {
    expect(parseHash("#/")).toEqual({ segments: [], metric: null });
    expect(parseHash("#/targets/api")).toEqual({ segments: ["targets", "api"], metric: null });
  });
  it("reads a metric query without it leaking into the segments", () => {
    expect(parseHash("#/targets/api?metric=web-vitals/tls")).toEqual({
      segments: ["targets", "api"],
      metric: { plugin: "web-vitals", metric: "tls" },
    });
  });
  it("decodes names and ignores a malformed metric", () => {
    expect(parseHash("#/targets/my%20site?metric=nonsense").metric).toBeNull();
    expect(parseHash("#/targets/my%20site").segments).toEqual(["targets", "my site"]);
  });
});

describe("targetHref", () => {
  it("round-trips through parseHash", () => {
    const href = targetHref("my site", { plugin: "web-vitals", metric: "tls" });
    expect(parseHash(href)).toEqual({ segments: ["targets", "my site"], metric: { plugin: "web-vitals", metric: "tls" } });
    expect(targetHref("api")).toBe("#/targets/api");
  });
});
