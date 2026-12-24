// The example metric view: the template metric's card and detail on the
// target page.
//
// Rationale: a metric view is a plugin's only UI contract. It answers "how
// is this site doing on this metric?" on a target's page; the home page is
// core's and draws every metric from its state and declared samples, with
// nothing for a plugin to register. The target page draws one card per metric
// the target has, above one big chart, and under the chart the selected
// metric's detail, if its view has one. The view reads only the one
// `MetricStatus` it is handed, taken from the app's shared `/api/status`
// poll, so it never fetches and never polls. `card` must be pure;
// `detail` builds DOM and is rebuilt on every poll tick (5 s), so keep it
// cheap.
//
// Register it in `ui/src/panels/registry.ts` under `"<plugin>/<metric>"`,
// the plugin's `Plugin::id()` and the metric's `Metric::id()`. For this
// template that is:
//
//     import { exampleView } from "../../plugins/<name>/view-<metric>";
//     export const METRIC_VIEWS: Record<string, () => MetricView> = {
//       ...
//       "template/example": exampleView,
//     };
//
// `ui/src/panels/panels.test.ts` checks `METRIC_VIEWS` against
// `ui/src/generated/metrics.json` both ways (see README.md, "Metric views:
// your plugin's UI"), so `npm run build` fails for a declared metric with no
// view and for a view no plugin declares.
//
// This file is illustrative: no test or build compiles it, because
// `docs/plugin-template/` is not inside `ui/` (whose tsconfig covers `src`
// and `plugins` only). The types it needs are copied inline below so it
// still type-checks on its own (from this directory, after `npm ci` in
// `ui/`:
// `../../../ui/node_modules/.bin/tsc --noEmit --strict --lib ES2022,DOM view-example.ts`). Once it
// lives at `ui/plugins/<name>/view-<metric>.ts`, delete the inline copies
// and use the real imports named beside each one, as
// `ui/plugins/web-vitals/views.ts` does.

// --- Inline copies; delete once this file lives under ui/plugins/<name>/. ---

// import type { MetricStatus, SampleView, Unit } from "../../src/api";
// A sample's unit, as `plugin::Unit` declares it (`ui/src/generated/api.ts`).
type Unit = "ms" | "seconds" | "hours" | "bytes" | "percent" | "per_second" | "days" | "count" | "check";
// One declared sample: its stored name, unit and the label a person reads.
interface SampleView {
  name: string;
  unit: Unit;
  label: string;
}
// The fields of /api/status's MetricStatus this view reads.
interface MetricStatus {
  plugin: string;
  metric: string;
  state: string;
  last_probe_at: string | null;
  last_outcome: string | null;
  last_reason: string | null;
  samples: Record<string, number>;
  declared_samples: SampleView[];
}

// import type { MetricCard, MetricView } from "../../src/panels/types";
interface MetricCard {
  headline: string;
  sub?: string;
}
interface MetricView {
  card(m: MetricStatus): MetricCard;
  detail?(m: MetricStatus): HTMLElement;
}

// import { fallbackCard } from "../../src/lib/metric-card";
// Core's fallback card: "not measured yet" before the first probe, "not
// measured" or "no response" with the reason for a probe BEACON could not
// take, else the first declared sample and its unit.
declare function fallbackCard(m: MetricStatus): MetricCard;

// import { formatValue } from "../../src/lib/format";
// The one value formatter every view uses: "12 ms", "1.2 s", "1.0 KiB",
// "54%". Never format a value by hand, so it reads the same on every screen.
declare function formatValue(value: number, unit: Unit): string;

// import { sampleLabel } from "../../src/lib/metrics";
// The label `name` is declared with among `metrics`, else `name` itself.
declare function sampleLabel(name: string, metrics: MetricStatus[]): string;

// --- end inline copies ---

/// The one sample `ExampleMetric::samples()` declares, by its stored name
/// (`Sample::new("connect_ms", Unit::Ms, "Connect time")`). Rename both for
/// your metric. The view shows it by its declared label, never this name.
const SAMPLE = "connect_ms";

export function exampleView(): MetricView {
  return {
    card(m) {
      // Before the first probe, and for a probe BEACON could not take
      // (unmeasured) or that had no response to judge (skipped), read
      // exactly as core's fallback does: grey text, never a number or a
      // verdict. Never "undefined ms" and never an empty headline (an empty
      // one is replaced by the fallback anyway).
      if (m.last_probe_at === null || m.last_outcome === "unmeasured" || m.last_outcome === "skipped") {
        return fallbackCard(m);
      }
      const connect = m.samples[SAMPLE];
      // A measured probe without the sample (a refused connection): the
      // state, and the probe's reason when it has one.
      if (connect === undefined) {
        return m.last_reason ? { headline: m.state, sub: m.last_reason } : { headline: m.state };
      }
      // The value alone: the page's status icon carries the verdict. Add a
      // `sub` only for a second value worth reading (see web-vitals' TTFB
      // card: "total 232 ms · 0.5 KiB"). Pass the unit the sample declares.
      return { headline: `${sampleLabel(SAMPLE, [m])} ${formatValue(connect, "ms")}` };
    },

    // Optional. Omit `detail` and the page shows nothing under the chart.
    //
    // The page runs under BEACON's strict Content-Security-Policy: build the
    // element with `document.createElement` and `textContent`; never assign
    // markup to `innerHTML` (only `""`), and never use `insertAdjacentHTML`,
    // `outerHTML`, a `style` attribute or a `<style>` element. Style it with
    // classes whose rules in `ui/src/style.css` read `var(--token)` colours
    // from `ui/src/tokens.css`; set a computed size through CSSOM
    // (`el.style.width = ...`), as `phaseBar` in
    // `ui/plugins/web-vitals/perf.ts` does.
    detail(m) {
      const root = document.createElement("div");
      root.className = "metric-detail";
      const p = document.createElement("p");
      const connect = m.samples[SAMPLE];
      p.textContent =
        m.last_probe_at === null
          ? "Not checked yet"
          : connect === undefined
            ? (m.last_reason ?? `No ${sampleLabel(SAMPLE, [m]).toLowerCase()} recorded`)
            : `${sampleLabel(SAMPLE, [m])} on the last probe: ${formatValue(connect, "ms")}.`;
      root.appendChild(p);
      return root;
    },
  };
}
