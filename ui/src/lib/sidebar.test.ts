import { describe, expect, it } from "vitest";
import type { MetricStatus, TargetStatus } from "../api";
import { STATUS_ORDER, type StatusKind } from "./status";
import { type SidebarEntry, sidebarEntries, worstEntry, worstFirst } from "./sidebar";

/// A full `MetricStatus` whose kind is `kind`, every field of the generated
/// type set.
function metric(kind: StatusKind): MetricStatus {
  const unmeasured = kind === "unmeasured";
  return {
    plugin: "p",
    metric: "m",
    state: unmeasured ? "up" : kind,
    since: "2026-09-24T00:00:00Z",
    last_probe_at: "2026-09-24T12:00:00Z",
    last_outcome: unmeasured ? "unmeasured" : kind,
    last_latency_ms: 120,
    samples: {},
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [],
  };
}

/// A full `TargetStatus` named `name` whose metrics have `kinds`.
function target(name: string, ...kinds: StatusKind[]): TargetStatus {
  return {
    metrics: kinds.map(metric),
    name,
    address: "https://example.com",
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

/// A hand-built entry, in the order the test lists it.
function entry(name: string, kind: StatusKind): SidebarEntry {
  return { name, href: `#/targets/${name}`, kind, current: false };
}

describe("sidebarEntries, a skipped check", () => {
  it("shows the confirmed state of a target whose only check was skipped", () => {
    const t = target("cron", "up");
    t.metrics[0].last_outcome = "skipped";
    t.metrics[0].last_reason = "BEACON restarted; waiting for the next check-in";
    expect(sidebarEntries([t], null).map((e) => e.kind)).toEqual(["up"]);
  });
});

describe("sidebarEntries", () => {
  it("order_is_by_name_whatever_the_state", () => {
    // Worst-first order would be the reverse: echo, delta, charlie, Bravo, alpha.
    const entries = sidebarEntries(
      [
        target("echo", "down"),
        target("delta", "degraded"),
        target("charlie", "unmeasured"),
        target("Bravo", "unknown"),
        target("alpha", "up"),
      ],
      null,
    );
    expect(entries.map((e) => e.name)).toEqual(["alpha", "Bravo", "charlie", "delta", "echo"]);
  });

  it("the_order_holds_across_a_state_change", () => {
    const before = sidebarEntries([target("alpha", "up"), target("bravo", "up"), target("charlie", "up")], null);
    const after = sidebarEntries([target("alpha", "up"), target("bravo", "up"), target("charlie", "down")], null);
    expect(before.map((e) => e.name)).toEqual(["alpha", "bravo", "charlie"]);
    expect(after.map((e) => [e.name, e.kind])).toEqual([
      ["alpha", "up"],
      ["bravo", "up"],
      ["charlie", "down"],
    ]);
  });

  it("rolls each target up to its worst metric", () => {
    const entries = sidebarEntries([target("x", "up", "up"), target("y", "up", "down", "unmeasured")], null);
    expect(entries.map((e) => [e.name, e.kind])).toEqual([
      ["x", "up"],
      ["y", "down"],
    ]);
  });

  it("counts a target with no metrics as not yet known", () => {
    const entries = sidebarEntries([target("up", "up"), target("empty"), target("fault", "unmeasured")], null);
    expect(entries.map((e) => [e.name, e.kind])).toEqual([
      ["empty", "unknown"],
      ["fault", "unmeasured"],
      ["up", "up"],
    ]);
  });

  it("links each entry to its target page", () => {
    const entries = sidebarEntries([target("shop", "up")], null);
    expect(entries).toHaveLength(1);
    const [e] = entries;
    expect(e.href).toBe("#/targets/shop");
  });

  it("marks only the current target current", () => {
    const entries = sidebarEntries([target("a", "up"), target("b", "up")], "b");
    expect(entries.map((e) => [e.name, e.current])).toEqual([
      ["a", false],
      ["b", true],
    ]);
    expect(sidebarEntries([target("a", "up")], null)[0].current).toBe(false);
  });

  it("names_needing_encoding_link_and_highlight", () => {
    const entries = sidebarEntries([target("a b/c#d")], "a b/c#d");
    expect(entries).toHaveLength(1);
    const [e] = entries;
    expect(e.href).toBe("#/targets/a%20b%2Fc%23d");
    expect(e.current).toBe(true);
  });

  it("does not reorder the caller's list", () => {
    const list = [target("b", "up"), target("a", "down")];
    sidebarEntries(list, null);
    expect(list.map((t) => t.name)).toEqual(["b", "a"]);
  });
});

describe("worstEntry", () => {
  it("worst_entry_is_the_worst_state", () => {
    const entries = sidebarEntries(
      [target("alpha", "up"), target("bravo", "unmeasured"), target("charlie", "down"), target("delta", "degraded")],
      null,
    );
    expect(worstEntry(entries)?.name).toBe("charlie");
    // A BEACON fault ranks below degraded, never with down.
    expect(worstEntry([entry("a", "unmeasured"), entry("b", "degraded"), entry("c", "up")])?.name).toBe("b");
    // Ties go by name.
    expect(worstEntry([entry("bravo", "down"), entry("alpha", "down")])?.name).toBe("alpha");
    expect(worstEntry([])).toBeNull();
  });
});

describe("worstFirst", () => {
  it("orders entries worst first: down, degraded, unmeasured, unknown, up", () => {
    const entries = worstFirst([
      entry("a", "up"),
      entry("b", "unknown"),
      entry("c", "unmeasured"),
      entry("d", "degraded"),
      entry("e", "down"),
    ]);
    expect(entries.map((e) => e.kind)).toEqual([...STATUS_ORDER]);
    expect(entries.map((e) => e.name)).toEqual(["e", "d", "c", "b", "a"]);
  });

  it("breaks ties by name", () => {
    const entries = worstFirst([entry("charlie", "up"), entry("delta", "down"), entry("alpha", "up"), entry("bravo", "down")]);
    expect(entries.map((e) => e.name)).toEqual(["bravo", "delta", "alpha", "charlie"]);
  });

  it("does not reorder the caller's list", () => {
    const list = [entry("b", "up"), entry("a", "down")];
    worstFirst(list);
    expect(list.map((e) => e.name)).toEqual(["b", "a"]);
  });
});
