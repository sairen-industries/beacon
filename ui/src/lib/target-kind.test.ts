import { describe, expect, it } from "vitest";
import type { UiManifest } from "../api";
import { hostError, manifestsFor, portError } from "./target-kind";

describe("hostError", () => {
  it("says to use the Port field for a host written with its port", () => {
    expect(hostError("db.internal:5432")).toMatch(/Port/);
    expect(hostError("[2001:db8::1]:22")).toMatch(/Port/);
  });
  it("says a URL is not a host", () => {
    expect(hostError("https://x")).toMatch(/not a URL/);
  });
  it("rejects a path, whitespace and an empty host", () => {
    expect(hostError("a/b")).toMatch(/\//);
    expect(hostError("db internal")).toMatch(/spaces/);
    expect(hostError("")).toMatch(/empty/);
    expect(hostError("   ")).toMatch(/empty/);
  });
  it("accepts a name, an IPv4 address and an IPv6 address bare or bracketed", () => {
    for (const ok of ["db.internal", "10.0.0.5", "2001:db8::1", "[2001:db8::1]", "::1", " db.internal "]) {
      expect(hostError(ok), ok).toBeNull();
    }
  });
});

describe("portError", () => {
  it("rejects a port outside 1-65535 or not a whole number", () => {
    for (const bad of ["0", "70000", "65536", "abc", "22.5", "-1"]) {
      expect(portError(bad), bad).toMatch(/1-65535/);
    }
  });
  it("accepts a port in range, and a blank one: the port is optional", () => {
    for (const ok of ["1", "22", "5432", "65535", " 443 ", "", "  "]) {
      expect(portError(ok), ok).toBeNull();
    }
  });
});

describe("manifestsFor", () => {
  const manifest = (plugin_id: string, target_kinds: string[]): UiManifest => ({
    plugin_id,
    nav_label: plugin_id,
    settings_schema: [],
    target_kinds,
  });
  const all = [manifest("web-vitals", ["url"]), manifest("network", ["host"]), manifest("both", ["url", "host"])];

  it("keeps the plugins whose target_kinds include the kind, in order", () => {
    expect(manifestsFor("url", all).map((m) => m.plugin_id)).toEqual(["web-vitals", "both"]);
    expect(manifestsFor("host", all).map((m) => m.plugin_id)).toEqual(["network", "both"]);
  });
  it("keeps only the heartbeat plugin for a heartbeat target", () => {
    const withHeartbeat = [...all, manifest("heartbeat", ["heartbeat"])];
    expect(manifestsFor("heartbeat", withHeartbeat).map((m) => m.plugin_id)).toEqual(["heartbeat"]);
    expect(manifestsFor("url", withHeartbeat).map((m) => m.plugin_id)).toEqual(["web-vitals", "both"]);
  });
  it("keeps none for a plugin that declares no kinds", () => {
    expect(manifestsFor("url", [manifest("none", [])])).toEqual([]);
  });
});
