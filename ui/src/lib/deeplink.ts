// Deep links to one metric's history: `#/targets/<name>?metric=<plugin>/<metric>`.
//
// Rationale: the router, the target page's picker and every link to a target
// page (home, incidents) have to agree on one hash shape, so the reading and
// the writing live together and round-trip in a test. The query sits inside
// the hash (not the page's own `?query`) because the router is hash-based:
// the daemon serves the same index.html for every path, and a reload keeps
// everything after `#`. A `metric` that is not `<plugin>/<metric>` with both
// parts non-empty reads as no request at all, so the page falls back to its
// first metric.

/// One metric, named by its plugin and metric ids.
export interface MetricRef {
  plugin: string;
  metric: string;
}

/// Decode one path segment, keeping it verbatim when it is not valid
/// percent-encoding (a hand-typed `%` must not crash the router).
function decodeSegment(s: string): string {
  try {
    return decodeURIComponent(s);
  } catch {
    return s;
  }
}

/// `plugin/metric`, split on the first `/`, both parts non-empty.
function parseMetric(value: string | null): MetricRef | null {
  if (value === null) return null;
  const slash = value.indexOf("/");
  if (slash <= 0 || slash === value.length - 1) return null;
  return { plugin: value.slice(0, slash), metric: value.slice(slash + 1) };
}

/// The route's path segments and the requested metric, if any.
export function parseHash(hash: string): { segments: string[]; metric: MetricRef | null } {
  const body = hash.replace(/^#/, "");
  const q = body.indexOf("?");
  const path = q === -1 ? body : body.slice(0, q);
  const query = q === -1 ? "" : body.slice(q + 1);
  const segments = path.split("/").filter(Boolean).map(decodeSegment);
  const metric = parseMetric(new URLSearchParams(query).get("metric"));
  return { segments, metric };
}

/// The target page's hash, selecting `ref` when it is set. Each id is
/// encoded on its own, so the `/` between them stays literal.
export function targetHref(name: string, ref?: MetricRef): string {
  const base = `#/targets/${encodeURIComponent(name)}`;
  if (!ref) return base;
  return `${base}?metric=${encodeURIComponent(ref.plugin)}/${encodeURIComponent(ref.metric)}`;
}
