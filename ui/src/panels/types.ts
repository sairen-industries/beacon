// The contract every plugin's metric view implements.
//
// Rationale: a plugin draws each of its metrics on the target page through
// a MetricView, registered in METRIC_VIEWS (registry.ts). A view reads only
// the MetricStatus the target page's shared poll already fetched, so no view
// fetches or polls, and a metric with no view still gets core's fallback
// card (src/lib/metric-card.ts), never a blank one.

import type { MetricStatus } from "../api";

/// What one metric's card on the target page reads: a headline ("172 ms",
/// "32 days left") and an optional line under it.
export interface MetricCard {
  headline: string;
  sub?: string;
  /// A tooltip for `sub`: the exact time behind a local time it shows.
  subTitle?: string;
  /// Optional 0–100 usage share to draw as a subtle horizontal bar under the headline.
  meter?: number;
  /// True when `sub` is a high-signal forecast callout (e.g., disk "fills in 14h").
  subCallout?: boolean;
}

/// How one `(plugin, metric)` is drawn on the target page, registered in
/// `METRIC_VIEWS` under `"<plugin>/<metric>"`. A metric with no view gets
/// core's fallback card (src/lib/metric-card.ts).
export interface MetricView {
  /** Card content for one target's metric. Pure: no DOM, no fetches. */
  card(m: MetricStatus): MetricCard;
  /** Optional detail under the big chart, for one target's metric. */
  detail?(m: MetricStatus): HTMLElement;
}
