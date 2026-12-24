import { describe, expect, it } from "vitest";
import declaredMetrics from "../generated/metrics.json";
import * as registry from "./registry";
import { METRIC_VIEWS } from "./registry";

describe("plugin UI registry", () => {
  it("there_is_no_panel_registry", () => {
    expect("PANELS" in registry).toBe(false);
  });
});

describe("metric view registry", () => {
  const declaredKeys = (declaredMetrics as Array<{ plugin: string; metric: string }>).map(
    (m) => `${m.plugin}/${m.metric}`,
  );
  it("has a view for every declared metric", () => {
    expect(declaredKeys.filter((key) => !(key in METRIC_VIEWS))).toEqual([]);
  });
  it("registers views only for metrics a plugin declares", () => {
    expect(Object.keys(METRIC_VIEWS).filter((key) => !declaredKeys.includes(key))).toEqual([]);
  });
  it("is checked against a non-empty metrics.json", () => {
    expect(declaredKeys.length).toBeGreaterThan(0);
  });
});
