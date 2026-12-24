// One metric's card on the target page: the registered view's, or core's
// fallback.
//
// Rationale: the target page shows a card for every metric a target has,
// including metrics whose plugin ships no view and metrics that have never
// been probed. Core cannot know what a plugin's metric means, so its
// fallback reads only generic fields (state, outcome, the first declared
// sample and its unit). It must still never be empty or print "undefined":
// a blank card on a monitoring page reads as a fault.

import type { MetricStatus } from "../api";
import type { MetricCard, MetricView } from "../panels/types";
import { formatValue } from "./format";
import { metricDisplay } from "./metrics";
import { notRunningReason } from "./target-page";

/** The registered view's card, or the core fallback. Never an empty headline. */
export function cardFor(m: MetricStatus, views: Record<string, () => MetricView>): MetricCard {
  const view = views[`${m.plugin}/${m.metric}`];
  const card = view ? view().card(m) : null;
  return card && card.headline !== "" ? card : fallbackCard(m);
}

/** The fallback: a target BEACON could not start "not running" with its
 *  reason; before the first probe "not measured yet"; an unmeasured or
 *  skipped latest probe gives metricDisplay's label and detail; else the
 *  first declared sample's value in its declared unit ("172 ms", "1.2 GiB"),
 *  or the state label when there is none. */
export function fallbackCard(m: MetricStatus): MetricCard {
  const notRunning = notRunningReason(m);
  if (notRunning !== null) return { headline: "not running", sub: notRunning };
  if (m.last_probe_at === null) return { headline: "not measured yet" };
  const display = metricDisplay(m);
  if (m.last_outcome === "unmeasured" || m.last_outcome === "skipped") {
    if (!display.detail) return { headline: display.label };
    return display.detailTitle
      ? { headline: display.label, sub: display.detail, subTitle: display.detailTitle }
      : { headline: display.label, sub: display.detail };
  }
  const first = m.declared_samples[0];
  const value = first === undefined ? undefined : m.samples[first.name];
  if (first === undefined || value === undefined || !Number.isFinite(value)) return { headline: display.label };
  return { headline: formatValue(value, first.unit) };
}
