// @vitest-environment happy-dom
// The home page: the silences strip, the health summary, the problem cards
// with their sparklines, the 24-hour timeline, the incidents and the
// signals, driven through the real app (the shared poll, the real API
// client) against a stubbed `fetch` that answers with the generated API
// shapes.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  IncidentView,
  MetricStatus,
  SeriesPointView,
  SeriesResponse,
  SettingsResponse,
  SignalEntry,
  SilenceView,
  TargetStatus,
  TimelineResponse,
} from "./api";
import { renderApp } from "./app";
import { incidentLines } from "./lib/incidents";
import { badgeText } from "./lib/silences";
import { rollup, timelineLabel } from "./lib/timeline";
import styleCss from "./style.css?raw";
import tokensCss from "./tokens.css?raw";
import { navigate } from "./test-hashchange";

const NOW = Date.parse("2026-09-24T12:00:00Z");

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// A full web-vitals `MetricStatus` for `name`, every field of the
/// generated type set, up unless `overrides` say otherwise.
function metric(name: string, overrides: Partial<MetricStatus> = {}): MetricStatus {
  return {
    plugin: "web-vitals",
    metric: name,
    state: "up",
    since: ago(86_400),
    last_probe_at: ago(8),
    last_outcome: "up",
    last_latency_ms: 172,
    samples: {},
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }],
    ...overrides,
  };
}

/// A full `TargetStatus` named `name` holding `metrics`.
function target(name: string, metrics: MetricStatus[]): TargetStatus {
  return {
    metrics,
    name,
    address: `https://${name.replace(/[^a-z]/g, "")}.example.com`,
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

function up(name: string): TargetStatus {
  return target(name, [metric("uptime")]);
}

/// Unmeasured: BEACON could not resolve DNS for the last 10 minutes.
function bravo(): TargetStatus {
  return target("bravo", [
    metric("uptime", {
      last_outcome: "unmeasured",
      last_latency_ms: null,
      last_reason: "BEACON could not resolve DNS",
      beacon_fault_since: ago(600),
    }),
  ]);
}

/// Degraded uptime for an hour, and perf (listed second) down for 12 minutes.
function charlie(): TargetStatus {
  return target("charlie", [
    metric("uptime", { state: "degraded", last_outcome: "degraded", since: ago(3600), last_reason: "slow" }),
    metric("perf", {
      state: "down",
      last_outcome: "down",
      since: ago(720),
      last_latency_ms: null,
      last_reason: "connection refused",
      declared_samples: [{ name: "ttfb_ms", unit: "ms", label: "First byte" }, { name: "total_ms", unit: "ms", label: "Total" }],
    }),
  ]);
}

/// Degraded tls for two hours; the metric declares no samples. Degraded
/// is a warning, so delta makes no problem card.
function delta(): TargetStatus {
  return target("delta", [
    metric("tls", {
      state: "degraded",
      last_outcome: "degraded",
      since: ago(7200),
      last_reason: "certificate expires in 5 days",
      declared_samples: [],
    }),
  ]);
}

/// Two up, one down, one degraded, one not measured, none not yet known:
/// cards for charlie (down) and bravo (not measured) only.
function mixed(): TargetStatus[] {
  return [up("alpha"), bravo(), charlie(), delta(), up("foxtrot")];
}

/// Two buckets, so a sparkline has a line to draw.
const TWO_POINTS: SeriesPointView[] = [
  { at: ago(7200), min: 60, avg: 65, max: 70, count: 10 },
  { at: ago(3600), min: 80, avg: 95, max: 120, count: 10 },
];

/// The server's 24 h timeline for `targets` as `/api/status` shows them:
/// each metric in its state since `since` (up before), and in a BEACON
/// fault from `beacon_fault_since`, over the window ending at NOW.
function timelineFor(targets: TargetStatus[]): TimelineResponse {
  const from = ago(86_400);
  const to = ago(0);
  return {
    range: "24h",
    from,
    to,
    targets: targets.map((t) => ({
      name: t.name,
      metrics: t.metrics.map((m) => {
        const since = m.since !== null && m.since > from ? m.since : null;
        const segments =
          since === null
            ? [{ from, to, state: m.state }]
            : [
                { from, to: since, state: "up" },
                { from: since, to, state: m.state },
              ];
        const faults = m.beacon_fault_since === null ? [] : [{ from: m.beacon_fault_since, to }];
        return { plugin: m.plugin, metric: m.metric, segments, faults, incidents: [] };
      }),
    })),
  };
}

/// The last 7 days, in no particular order: an outage of alpha's two days
/// ago that lasted 30 minutes, charlie's ongoing perf outage and bravo's
/// ongoing BEACON fault.
const INCIDENTS: IncidentView[] = [
  {
    kind: "incident",
    target: "alpha",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: ago(2 * 86_400),
    ended_at: ago(2 * 86_400 - 1_800),
    worst: "down",
    reason: "HTTP 503",
    cause: null,
  },
  {
    kind: "incident",
    target: "charlie",
    plugin: "web-vitals",
    metric: "perf",
    started_at: ago(720),
    ended_at: null,
    worst: "down",
    reason: "connection refused",
    cause: null,
  },
  {
    kind: "beacon_fault",
    target: "bravo",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: ago(600),
    ended_at: null,
    worst: null,
    reason: "BEACON could not resolve DNS",
    cause: null,
  },
];

/// One more, from three weeks ago: only the 30-day range holds it.
const OLD_INCIDENT: IncidentView = {
  kind: "incident",
  target: "delta",
  plugin: "web-vitals",
  metric: "tls",
  started_at: ago(21 * 86_400),
  ended_at: ago(21 * 86_400 - 7_200),
  worst: "down",
  reason: "certificate expires in 5 days",
  cause: null,
};

/// A signal episode about `target`, last seen `seconds` ago.
function signal(target: string, summary: string, seconds: number, count = 1): SignalEntry {
  return {
    target,
    first_at: ago(seconds + 600),
    last_at: ago(seconds),
    count,
    plugin: "web-vitals",
    analyst: "latency-drift",
    severity: "warning",
    summary,
    detail: null,
  };
}

/// Saved settings with `notifiers` and `email` as given: a webhook and no
/// email by default, so alerts go somewhere.
function settingsWith(channels: Partial<Pick<SettingsResponse, "notifiers" | "email">> = {}): SettingsResponse {
  return {
    defaults: {
      interval: "30s",
      timeout: "10s",
      connect_timeout: "5s",
      failure_threshold: 3,
      recovery_threshold: 2,
      degraded_threshold: 3,
      alert_cooldown: "5m",
    },
    notifiers: [{ kind: "webhook", configured: true, host: "hooks.example.com" }],
    webhook_follow_ups: false,
    email: null,
    ...channels,
  };
}

/// A fake BEACON API behind a stubbed global `fetch`, answering every path
/// the app calls with the real API's JSON shape. `targets` is what
/// `/api/status` returns (a 500 carrying `statusError` when that is set);
/// `silences` is what `/api/silences` lists, and a POST there adds one.
/// `series[name]` is the points a target's series answers with (two by
/// default); a name in `seriesFail` gets a 500. `timeline` is what
/// `/api/timeline` answers (built from `targets` when null), `incidents`
/// what `/api/incidents` answers per range, and `signals` the newest-first
/// episodes `/api/signals` cuts to its `limit`; a path in `fail` gets a
/// 500 "database is locked", and a path in `unauthorized` a 401.
/// `settings` is what `/api/settings` answers. A `"<METHOD> <path>"` in
/// `hang` never answers. Records every call.
function fakeApi(targets: TargetStatus[] = mixed()) {
  const calls: { method: string; path: string; query: URLSearchParams; body: unknown }[] = [];
  const api = {
    hang: new Set<string>(),
    targets,
    statusError: null as string | null,
    silences: [] as SilenceView[],
    series: {} as Record<string, SeriesPointView[]>,
    seriesFail: new Set<string>(),
    timeline: null as TimelineResponse | null,
    incidents: { "7d": INCIDENTS, "30d": [...INCIDENTS, OLD_INCIDENT] } as Record<string, IncidentView[]>,
    signals: [
      signal("charlie", "Latency has been rising for an hour", 300, 4),
      signal("alpha", "Time to first byte doubled", 7_200),
    ] as SignalEntry[],
    settings: settingsWith(),
    fail: new Set<string>(),
    unauthorized: new Set<string>(),
    calls,
    /// The GET calls to `path`.
    count: (path: string) => calls.filter((c) => c.path === path && c.method === "GET").length,
    /// The series requests for target `name`.
    seriesCalls: (name: string) => calls.filter((c) => c.path === `/api/targets/${encodeURIComponent(name)}/series`),
    /// Every series request.
    allSeriesCalls: () => calls.filter((c) => /^\/api\/targets\/[^/]+\/series$/.test(c.path)),
  };

  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const url = new URL(input, "http://beacon.test");
    const path = url.pathname;
    const method = init?.method ?? "GET";
    const body: unknown = typeof init?.body === "string" ? JSON.parse(init.body) : undefined;
    calls.push({ method, path, query: url.searchParams, body });
    if (api.hang.has(`${method} ${path}`)) return new Promise<Response>(() => {});

    if (api.unauthorized.has(path)) return Promise.resolve(new Response("unauthorized", { status: 401 }));
    if (path === "/api/status") {
      if (api.statusError !== null) return Promise.resolve(new Response(api.statusError, { status: 500 }));
      return Promise.resolve(json(api.targets));
    }
    if (path === "/api/silences" && method === "GET") return Promise.resolve(json(api.silences));
    if (path === "/api/silences" && method === "POST") {
      const input = body as { target?: string; duration?: string };
      const created: SilenceView = {
        id: 100 + api.silences.length,
        target: input.target ?? null,
        starts_at: new Date(NOW).toISOString(),
        ends_at: new Date(NOW + 3_600_000).toISOString(),
        reason: null,
        status: "active",
      };
      api.silences = [...api.silences, created];
      return Promise.resolve(json(created));
    }
    const series = /^\/api\/targets\/([^/]+)\/series$/.exec(path);
    if (series) {
      const name = decodeURIComponent(series[1]);
      if (api.seriesFail.has(name)) return Promise.resolve(new Response("database is locked", { status: 500 }));
      const response: SeriesResponse = { range: "24h", bucket_secs: 300, points: api.series[name] ?? TWO_POINTS };
      return Promise.resolve(json(response));
    }
    if (api.fail.has(path)) return Promise.resolve(new Response("database is locked", { status: 500 }));
    if (path === "/api/settings" && method === "GET") return Promise.resolve(json(api.settings));
    if (path === "/api/timeline") return Promise.resolve(json(api.timeline ?? timelineFor(api.targets)));
    if (path === "/api/incidents") return Promise.resolve(json(api.incidents[url.searchParams.get("range") ?? "7d"]));
    if (path === "/api/signals") {
      const limit = Number(url.searchParams.get("limit") ?? "50");
      return Promise.resolve(json(api.signals.slice(0, limit)));
    }
    if (path === "/api/uptime" || path === "/api/plugins") return Promise.resolve(json([]));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return api;
}

/// Let every pending fetch settle and the screen render, without moving
/// the clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// Whether `el` exists and nothing hides it.
function visible(el: Element | null): boolean {
  return el !== null && el.closest("[hidden]") === null;
}

/// Each summary tile as [label, count, dimmed].
function tiles(): [string, string, boolean][] {
  return Array.from(document.querySelectorAll("#screen section.summary .summary-tile")).map((t) => [
    t.querySelector(".summary-label")?.textContent ?? "",
    t.querySelector(".summary-count")?.textContent ?? "",
    t.classList.contains("zero"),
  ]);
}

/// The problem cards, in page order.
function cards(): HTMLAnchorElement[] {
  return Array.from(document.querySelectorAll<HTMLAnchorElement>("#screen section.problems a.problem-card")).filter(
    (c) => visible(c),
  );
}

/// The problem card for target `name`.
function cardFor(name: string): HTMLAnchorElement {
  const found = cards().find((c) => c.querySelector(".problem-name")?.textContent === name);
  if (!found) throw new Error(`no problem card for ${name}`);
  return found;
}

/// The text of the notices about all of BEACON, above the screen.
function appNoticesText(): string {
  return document.querySelector("main .app-notices")?.textContent ?? "";
}

/// The screen's own visible banners' texts.
function screenBanners(): string[] {
  return Array.from(document.querySelectorAll<HTMLElement>("#screen .banner"))
    .filter((b) => visible(b))
    .map((b) => b.textContent ?? "");
}

/// The all-clear card, when one is on screen.
function allClear(): Element | null {
  const el = document.querySelector("#screen .all-clear");
  return visible(el) ? el : null;
}

let root: HTMLElement;
let teardown: (() => void) | undefined;

beforeEach(async () => {
  window.location.hash = "#/";
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  localStorage.clear();
  root = document.createElement("div");
  root.id = "app";
  document.body.appendChild(root);
});

afterEach(() => {
  teardown?.();
  teardown = undefined;
  root.remove();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("the home page", () => {
  it("the_summary_counts_targets_by_worst_state", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    expect(document.querySelector("#screen h1")?.textContent).toBe("Overview");
    expect(tiles()).toEqual([
      ["targets", "5", false],
      ["down", "1", false],
      ["degraded", "1", false],
      ["not measured", "1", false],
      // A zero is dimmed, never hidden, so the row does not jump.
      ["not yet known", "0", true],
      ["up", "2", false],
    ]);
    const kinds = Array.from(document.querySelectorAll("#screen section.summary .summary-tile .status-icon")).map(
      (i) => Array.from(i.classList).find((c) => c.startsWith("status-") && c !== "status-icon"),
    );
    expect(kinds).toEqual(["status-down", "status-degraded", "status-unmeasured", "status-unknown", "status-up"]);
  });

  it("each_problem_target_gets_a_card_worst_first", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    // delta is only Degraded: a warning, not a card.
    expect(cards().map((c) => c.querySelector(".problem-name")?.textContent)).toEqual(["charlie", "bravo"]);
    expect(cards().map((c) => c.classList.contains(`card-highlight`))).toEqual([true, true]);
    expect(cardFor("charlie").classList.contains("card-highlight-down")).toBe(true);
    expect(cardFor("bravo").classList.contains("card-highlight-unmeasured")).toBe(true);
    expect(cardFor("charlie").querySelector(".status-icon")?.getAttribute("aria-label")).toBe("down");

    // Every down or not-measured metric, in registry order, with how long it
    // has been so; charlie's degraded uptime is not listed.
    const lines = Array.from(cardFor("charlie").querySelectorAll(".problem-metric")).map((l) => l.textContent);
    expect(lines).toEqual(["web-vitals / perf · down for 12m"]);
    expect(cardFor("charlie").querySelector(".problem-reason")?.textContent).toBe("connection refused");
    expect(cardFor("bravo").querySelector(".problem-metric")?.textContent).toBe(
      "web-vitals / uptime · not measured for 10m",
    );
    expect(cardFor("bravo").querySelector(".problem-reason")?.textContent).toBe("BEACON could not resolve DNS");
  });

  it("a_card_links_to_its_worst_metric", async () => {
    const api = fakeApi();
    api.targets = [...mixed(), target("shop eu/#1", [metric("dns", { state: "down", last_outcome: "down" })])];
    teardown = renderApp(root);
    await flush();

    expect(cardFor("charlie").getAttribute("href")).toBe("#/targets/charlie?metric=web-vitals/perf");
    expect(cardFor("bravo").getAttribute("href")).toBe("#/targets/bravo?metric=web-vitals/uptime");
    expect(cardFor("shop eu/#1").getAttribute("href")).toBe("#/targets/shop%20eu%2F%231?metric=web-vitals/dns");
  });

  it("a_cards_sparkline_opens_on_a_sample_with_data_as_the_target_page_does", async () => {
    // A plain-http site's headers metric never stores hsts, though it is
    // declared first: the card must chart (and name) csp, as the target
    // page's chart does, not ask /series for an empty hsts.
    const plain = target("plain", [
      metric("headers", {
        state: "down",
        last_outcome: "down",
        since: ago(600),
        last_latency_ms: null,
        last_reason: "security header score 40 is under the floor of 50",
        samples: { csp: 1, nosniff: 0, score: 40 },
        declared_samples: [
          { name: "hsts", unit: "check", label: "Strict-Transport-Security" },
          { name: "csp", unit: "check", label: "Content-Security-Policy" },
          { name: "nosniff", unit: "check", label: "X-Content-Type-Options" },
          { name: "score", unit: "percent", label: "Score" },
        ],
      }),
    ]);
    const api = fakeApi([plain]);
    teardown = renderApp(root);
    await flush();

    const calls = api.seriesCalls("plain");
    expect(calls).toHaveLength(1);
    expect(calls[0].query.get("sample")).toBe("csp");
    const svg = cardFor("plain").querySelector('svg[role="img"]');
    expect(svg!.getAttribute("aria-label")).toBe("web-vitals / headers Content-Security-Policy over the last 24 h");
  });

  it("a_card_draws_a_sparkline_of_its_worst_metric", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    const calls = api.seriesCalls("charlie");
    expect(calls).toHaveLength(1);
    expect(Object.fromEntries(calls[0].query)).toEqual({
      plugin: "web-vitals",
      metric: "perf",
      sample: "ttfb_ms",
      range: "24h",
    });
    const svg = cardFor("charlie").querySelector('svg[role="img"]');
    expect(svg).not.toBeNull();
    // Named by the sample's label, as the target page's chart is; the raw
    // name stays only in the /series request above.
    expect(svg!.getAttribute("aria-label")).toBe("web-vitals / perf First byte over the last 24 h");
    const points = svg!.querySelector("polyline")?.getAttribute("points") ?? "";
    expect(points.trim().split(/\s+/)).toHaveLength(2);
    expect(points).not.toContain("NaN");
    // Up targets get no card and so no trend request.
    expect(api.seriesCalls("alpha")).toHaveLength(0);
  });

  it.each([
    ["behind", -2 * 3_600_000],
    ["ahead_of", 30 * 3_600_000],
  ])("a_browser_clock_%s_the_server_never_squashes_a_sparkline", async (_, skew) => {
    // TWO_POINTS are an hour apart by the server's clock: a twenty-fourth
    // of the 120-unit line, whatever the browser's clock says.
    vi.setSystemTime(NOW + skew);
    fakeApi();
    teardown = renderApp(root);
    await flush();

    const points = cardFor("charlie").querySelector("polyline")?.getAttribute("points") ?? "";
    const xs = points
      .trim()
      .split(/\s+/)
      .map((p) => Number(p.split(",")[0]));
    expect(xs).toHaveLength(2);
    expect(xs[1] - xs[0]).toBeCloseTo(5, 0);
    expect(xs.every((x) => x >= 0 && x <= 120)).toBe(true);
  });

  it("a_card_with_no_readings_says_so", async () => {
    const api = fakeApi();
    // echo is down on a metric that declares no samples.
    const echo = target("echo", [
      metric("tls", { state: "down", last_outcome: "down", since: ago(600), last_reason: "expired", declared_samples: [] }),
    ]);
    api.targets = [...mixed(), echo];
    api.series.bravo = [];
    api.series.charlie = [TWO_POINTS[0]];
    teardown = renderApp(root);
    await flush();

    for (const name of ["bravo", "echo"]) {
      expect(cardFor(name).querySelector(".problem-trend")?.textContent, name).toBe("No readings in the last 24 h");
      expect(cardFor(name).querySelector("svg"), name).toBeNull();
    }
    // One reading is a reading, just not yet a trend.
    expect(cardFor("charlie").querySelector(".problem-trend")?.textContent).toBe("Not enough readings for a trend yet");
    expect(cardFor("charlie").querySelector("svg")).toBeNull();
    // echo's metric declares no samples: nothing to ask for.
    expect(api.seriesCalls("echo")).toHaveLength(0);
    expect(document.querySelectorAll("#screen polyline")).toHaveLength(0);
  });

  it("a_failed_sparkline_fetch_leaves_the_card_readable", async () => {
    const api = fakeApi();
    api.seriesFail.add("charlie");
    teardown = renderApp(root);
    await flush();

    const charlieCard = cardFor("charlie");
    expect(charlieCard.querySelector(".problem-trend")?.textContent).toBe("Trend unavailable");
    expect(charlieCard.querySelector(".problem-name")?.textContent).toBe("charlie");
    expect(charlieCard.querySelectorAll(".problem-metric")).toHaveLength(1);
    expect(charlieCard.querySelector(".problem-reason")?.textContent).toBe("connection refused");
    // The other cards and the page are untouched.
    expect(cardFor("bravo").querySelector('svg[role="img"]')).not.toBeNull();
    const banners = Array.from(document.querySelectorAll("#screen .banner")).filter((b) => visible(b));
    expect(banners).toEqual([]);
  });

  it("all_up_shows_the_all_clear_card", async () => {
    fakeApi([up("alpha"), up("foxtrot")]);
    teardown = renderApp(root);
    await flush();

    expect(allClear()?.textContent).toContain("All 2 targets are up");
    expect(allClear()?.querySelector(".status-icon.status-up")).not.toBeNull();
    expect(cards()).toHaveLength(0);
  });

  it("a_target_not_yet_known_is_never_counted_as_up", async () => {
    // Never probed: no card (nothing is wrong yet), but not up either.
    const fresh = target("echo", [
      metric("uptime", { state: "unknown", since: null, last_probe_at: null, last_outcome: null, last_latency_ms: null }),
    ]);
    fakeApi([up("alpha"), fresh]);
    teardown = renderApp(root);
    await flush();

    expect(cards()).toHaveLength(0);
    expect(allClear()).toBeNull();
    const quiet = Array.from(document.querySelectorAll("#screen section.problems .empty-state")).filter((e) =>
      visible(e),
    );
    expect(quiet.map((e) => e.textContent)).toEqual(["No target is down; 1 not yet known"]);
  });

  it("a_degraded_only_fleet_says_no_target_is_down", async () => {
    fakeApi([up("alpha"), delta()]);
    teardown = renderApp(root);
    await flush();

    expect(cards()).toHaveLength(0);
    expect(allClear()).toBeNull();
    const quiet = Array.from(document.querySelectorAll("#screen section.problems .empty-state")).filter((e) =>
      visible(e),
    );
    expect(quiet.map((e) => e.textContent)).toEqual(["No target is down; 1 has a warning"]);
  });

  it("a_stale_poll_never_shows_the_all_clear", async () => {
    const api = fakeApi([up("alpha"), up("foxtrot")]);
    teardown = renderApp(root);
    await flush();
    expect(allClear()).not.toBeNull();

    api.statusError = "database is locked";
    await vi.advanceTimersByTimeAsync(5_000);

    expect(allClear()).toBeNull();
    expect(appNoticesText()).toContain("Can't reach BEACON: database is locked.");
    expect(screenBanners().some((t) => t.startsWith("Could not reach"))).toBe(false);

    api.statusError = null;
    await vi.advanceTimersByTimeAsync(5_000);
    expect(allClear()).not.toBeNull();
    expect(appNoticesText()).not.toContain("Can't reach BEACON");
  });

  it("a_first_poll_that_fails_shows_neither_an_all_clear_nor_no_targets", async () => {
    const api = fakeApi([]);
    api.statusError = "database is locked";
    teardown = renderApp(root);
    await flush();

    expect(allClear()).toBeNull();
    expect(document.querySelector("#screen")?.textContent).not.toMatch(/no targets/i);
    expect(appNoticesText()).toContain("Can't reach BEACON: database is locked.");
    expect(screenBanners().some((t) => t.startsWith("Could not reach"))).toBe(false);
  });

  it("a_stale_poll_keeps_the_last_cards", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    expect(cards()).toHaveLength(2);

    api.statusError = "database is locked";
    await vi.advanceTimersByTimeAsync(5_000);

    expect(cards().map((c) => c.querySelector(".problem-name")?.textContent)).toEqual(["charlie", "bravo"]);
    expect(appNoticesText()).toMatch(/Showing data from .* ago\./);
  });

  it("a_silenced_target_card_has_its_badge", async () => {
    const api = fakeApi();
    const held: SilenceView = {
      id: 7,
      target: "charlie",
      starts_at: ago(60),
      ends_at: new Date(NOW + 7_200_000).toISOString(),
      reason: "deploy",
      status: "active",
    };
    api.silences = [held];
    teardown = renderApp(root);
    await flush();

    expect(cardFor("charlie").querySelector(".silence-badge")?.textContent).toBe(badgeText(held, new Date(NOW)));
    expect(cardFor("bravo").querySelector(".silence-badge")).toBeNull();

    // A silence on every target badges every card.
    const all: SilenceView = { ...held, id: 8, target: null, reason: null };
    api.silences = [all];
    await vi.advanceTimersByTimeAsync(5_000);
    for (const name of ["charlie", "bravo"]) {
      expect(cardFor(name).querySelector(".silence-badge")?.textContent, name).toBe(badgeText(all, new Date(NOW)));
    }
  });

  it("silence_all_still_works_from_home", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    const menu = document.querySelector<HTMLSelectElement>(
      '#screen .page-header select[aria-label="Silence all targets"]',
    );
    expect(menu).not.toBeNull();
    menu!.value = "1h";
    menu!.dispatchEvent(new Event("change"));
    await flush();

    const posts = api.calls.filter((c) => c.path === "/api/silences" && c.method === "POST");
    expect(posts.map((c) => c.body)).toEqual([{ duration: "1h" }]);
    // The strip shows it: the all-targets banner and the list.
    const bannerEl = document.querySelector("#screen .silence-banner");
    expect(visible(bannerEl)).toBe(true);
    expect(bannerEl!.textContent).toContain("All targets:");
    expect(document.querySelectorAll("#screen .silence-list li")).toHaveLength(1);
  });

  it("no_targets_offers_to_add_one", async () => {
    fakeApi([]);
    teardown = renderApp(root);
    await flush();

    const empty = document.querySelector("#screen .empty-state");
    expect(visible(empty)).toBe(true);
    expect(empty!.textContent).toContain("No targets yet.");
    expect(visible(document.querySelector('#screen a[href="#/targets/new"]'))).toBe(true);
    expect(allClear()).toBeNull();
    expect(cards()).toHaveLength(0);
  });

  it("sparklines_refresh_every_minute_and_when_a_state_changes", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    expect(api.seriesCalls("charlie")).toHaveLength(1);

    // A poll that changes nothing asks for nothing.
    await vi.advanceTimersByTimeAsync(5_000);
    expect(api.seriesCalls("charlie")).toHaveLength(1);

    // A new `since` refetches at once.
    const next = mixed();
    next[3].metrics[0].since = ago(30);
    api.targets = next;
    await vi.advanceTimersByTimeAsync(5_000);
    expect(api.seriesCalls("charlie")).toHaveLength(2);

    // And the minute's refresh comes regardless.
    await vi.advanceTimersByTimeAsync(50_000);
    expect(api.seriesCalls("charlie")).toHaveLength(3);
  });

  it("leaving_home_stops_its_fetches", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    expect(api.count("/api/silences")).toBeGreaterThan(0);
    expect(api.allSeriesCalls().length).toBeGreaterThan(0);

    const sections = ["/api/timeline", "/api/incidents", "/api/signals"];
    for (const path of sections) expect(api.count(path), path).toBeGreaterThan(0);

    navigate("#/settings");
    await flush();
    const silences = api.count("/api/silences");
    const series = api.allSeriesCalls().length;
    const loaded = sections.map((path) => api.count(path));

    await vi.advanceTimersByTimeAsync(120_000);

    expect(api.count("/api/silences")).toBe(silences);
    expect(api.allSeriesCalls()).toHaveLength(series);
    expect(sections.map((path) => api.count(path))).toEqual(loaded);
  });
});

/// A home section by its class; fails the test when there is none.
function section(name: "timeline" | "incidents" | "signals"): HTMLElement {
  const el = document.querySelector<HTMLElement>(`#screen section.${name}`);
  if (el === null) throw new Error(`no ${name} section`);
  return el;
}

/// The heading that names a section, by its aria-labelledby.
function headingOf(el: HTMLElement): string | null {
  const id = el.getAttribute("aria-labelledby");
  return id === null ? null : (document.getElementById(id)?.textContent ?? null);
}

/// A section's visible error banners' texts.
function sectionBanners(el: HTMLElement): string[] {
  return Array.from(el.querySelectorAll(".banner"))
    .filter((b) => visible(b))
    .map((b) => b.textContent ?? "");
}

/// The GET calls to `path`, with their query.
function queries(api: ReturnType<typeof fakeApi>, path: string): Record<string, string>[] {
  return api.calls.filter((c) => c.path === path && c.method === "GET").map((c) => Object.fromEntries(c.query));
}

/// The button in `el` whose text is `text`; fails the test when there is none.
function buttonIn(el: HTMLElement, text: string): HTMLButtonElement {
  const found = Array.from(el.querySelectorAll<HTMLButtonElement>("button")).find(
    (b) => b.textContent === text && visible(b),
  );
  if (!found) throw new Error(`no visible "${text}" button`);
  return found;
}

describe("the home page's timeline, incidents and signals", () => {
  it("the_timeline_has_a_row_and_labelled_bar_per_target", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    expect(queries(api, "/api/timeline")).toEqual([{ range: "24h" }]);
    const timeline = section("timeline");
    expect(headingOf(timeline)).toBe("Last 24 hours");

    // One row per target, in sidebar order (worst first, then by name),
    // not the response's order.
    const rows = Array.from(timeline.querySelectorAll(".timeline-row"));
    const names = rows.map((r) => r.querySelector("a.timeline-name")?.textContent);
    expect(names).toEqual(["charlie", "delta", "bravo", "alpha", "foxtrot"]);
    expect(rows.map((r) => r.querySelector("a.timeline-name")?.getAttribute("href"))).toEqual(
      names.map((n) => `#/targets/${n}`),
    );

    // Each bar reads as its text alternative, placed in the response's window.
    const response = timelineFor(api.targets);
    const from = Date.parse(response.from);
    const to = Date.parse(response.to);
    for (const row of rows) {
      const name = row.querySelector("a.timeline-name")!.textContent!;
      const bar = row.querySelector(".timeline-bar");
      expect(bar?.getAttribute("role"), name).toBe("img");
      const t = response.targets.find((x) => x.name === name)!;
      expect(bar?.getAttribute("aria-label"), name).toBe(timelineLabel(name, rollup(t, from, to)));
    }
    expect(rows[3].querySelector(".timeline-bar")?.getAttribute("aria-label")).toBe("alpha: up for the whole window");

    // Hour ticks every 3 h and every 6 h (CSS shows one set by width), and
    // a legend of the five kinds, each with its icon.
    const every3 = timeline.querySelectorAll(".timeline-ticks.ticks-3h .timeline-tick").length;
    const every6 = timeline.querySelectorAll(".timeline-ticks.ticks-6h .timeline-tick").length;
    expect(every6).toBeGreaterThanOrEqual(4);
    expect(every3).toBeGreaterThan(every6);
    // Labels are the hour alone ("3 PM", "15"), short enough that four fit
    // under a phone-width bar without running together.
    for (const tick of Array.from(timeline.querySelectorAll(".timeline-tick"))) expect(tick.textContent).not.toContain(":");
    const legend = Array.from(timeline.querySelectorAll(".timeline-legend li")).map((li) => [
      Array.from(li.querySelector(".status-icon")?.classList ?? []).find((c) => c.startsWith("status-") && c !== "status-icon"),
      li.querySelector(".legend-label")?.textContent,
    ]);
    expect(legend).toEqual([
      ["status-down", "down"],
      ["status-degraded", "degraded"],
      ["status-unmeasured", "not measured"],
      ["status-unknown", "not yet known"],
      ["status-up", "up"],
    ]);
  });

  it("a_down_segment_draws_a_down_band", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    const bar = section("timeline").querySelector(".timeline-row .timeline-bar")!;
    // charlie: up, then perf down for the last 12 minutes.
    const bands = Array.from(bar.querySelectorAll<HTMLElement>(".band"));
    expect(bands.map((b) => Array.from(b.classList).find((c) => c.startsWith("band-")))).toEqual([
      "band-up",
      "band-degraded",
      "band-down",
    ]);
    const down = bands[2];
    expect(parseFloat(down.style.width)).toBeGreaterThan(0);
    expect(parseFloat(down.style.left)).toBeGreaterThan(90);
    expect(parseFloat(down.style.left) + parseFloat(down.style.width)).toBeCloseTo(100, 5);

    // bravo's fault reads as not measured, never down.
    const bravo = section("timeline").querySelectorAll(".timeline-row .timeline-bar")[2];
    expect(bravo.querySelector(".band-unmeasured")).not.toBeNull();
    expect(bravo.querySelector(".band-down")).toBeNull();
  });

  it("incidents_list_ongoing_first_with_beacon_faults_in_grey_wording", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    expect(queries(api, "/api/incidents")).toEqual([{ range: "7d" }]);
    const incidents = section("incidents");
    expect(headingOf(incidents)).toBe("Incidents");

    const rows = Array.from(incidents.querySelectorAll<HTMLElement>("li.incident-row"));
    const expected = incidentLines(INCIDENTS, NOW);
    expect(rows.map((r) => r.querySelector("a.incident-title")?.textContent)).toEqual([
      "BEACON couldn't measure bravo · web-vitals / uptime",
      "charlie · web-vitals / perf",
      "alpha · web-vitals / uptime",
    ]);
    rows.forEach((row, i) => {
      const line = expected[i];
      expect(row.querySelector("a.incident-title")?.getAttribute("href")).toBe(line.href);
      expect(row.querySelector(".status-icon")?.classList.contains(`status-${line.kind}`)).toBe(true);
      expect(row.querySelector(".incident-started")?.textContent).toContain(line.started);
      // The short local time's full date and zone, on hover.
      expect(row.querySelector(".incident-started")?.getAttribute("title")).toBe(INCIDENTS.find((v) => line.title.includes(v.target))?.started_at);
      expect(row.querySelector(".incident-duration")?.textContent).toBe(line.duration);
      expect(row.querySelector(".incident-reason")?.textContent).toBe(line.reason);
    });

    // The BEACON fault is BEACON's, never the site's: a grey row, not down.
    expect(rows[0].classList.contains("incident-fault")).toBe(true);
    expect(rows[0].querySelector(".status-icon")?.getAttribute("aria-label")).toBe("not measured");
    expect(rows[0].querySelector(".status-down")).toBeNull();
    expect(rows.slice(1).map((r) => r.classList.contains("incident-fault"))).toEqual([false, false]);
    expect(rows.map((r) => r.querySelector(".incident-duration")?.textContent)).toEqual(["ongoing", "ongoing", "30m"]);
  });

  it("show_30_days_asks_for_30_days", async () => {
    const api = fakeApi();
    api.incidents = { "7d": [], "30d": [OLD_INCIDENT] };
    teardown = renderApp(root);
    await flush();

    const incidents = section("incidents");
    expect(incidents.querySelector(".empty-state")?.textContent).toBe("No incidents in the last 7 days");
    expect(incidents.querySelectorAll("li.incident-row")).toHaveLength(0);

    buttonIn(incidents, "Show 30 days").click();
    await flush();

    expect(queries(api, "/api/incidents").at(-1)).toEqual({ range: "30d" });
    expect(Array.from(incidents.querySelectorAll("li.incident-row a.incident-title")).map((a) => a.textContent)).toEqual([
      "delta · web-vitals / tls",
    ]);

    // And back; with nothing in 30 days either, it says so for 30 days.
    api.incidents = { "7d": [], "30d": [] };
    buttonIn(incidents, "Show 7 days").click();
    await flush();
    expect(queries(api, "/api/incidents").at(-1)).toEqual({ range: "7d" });
    buttonIn(incidents, "Show 30 days").click();
    await flush();
    expect(incidents.querySelector(".empty-state")?.textContent).toBe("No incidents in the last 30 days");
  });

  it("signals_are_labelled_advisory_and_use_no_state_colour", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    expect(queries(api, "/api/signals")).toEqual([{ limit: "20" }]);
    const signals = section("signals");
    expect(headingOf(signals)).toBe("Advisory trends");
    expect(signals.textContent).toContain(
      "Automatically learned response-time baselines. Advisory only — never triggers downtime alerts.",
    );

    const rows = Array.from(signals.querySelectorAll("li.signal-row"));
    expect(rows.map((r) => r.querySelector("a.signal-target")?.textContent)).toEqual(["charlie", "alpha"]);
    expect(rows[0].querySelector("a.signal-target")?.getAttribute("href")).toBe("#/targets/charlie");
    expect(rows[0].querySelector(".signal-summary")?.textContent).toBe("Latency has been rising for an hour");
    expect(rows[0].querySelector(".signal-meta")?.textContent).toBe("warning · 4 times · 5m ago");
    expect(rows[1].querySelector(".signal-meta")?.textContent).toBe("warning · once · 2h ago");

    // A signal is not a verdict: no state icon, band or highlight.
    expect(signals.querySelectorAll(".status-icon")).toHaveLength(0);
    expect(signals.querySelectorAll('[class*="band"], [class*="card-highlight"], [class*="status-"]')).toHaveLength(0);
  });

  it("signal_rows_take_no_style_from_the_target_page", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();
    const sheet = document.createElement("style");
    sheet.textContent = tokensCss + styleCss;
    document.head.appendChild(sheet);
    try {
      const signals = section("signals");
      const rows = Array.from(signals.querySelectorAll<HTMLElement>("ul.signal-list > li.signal-row"));
      expect(rows).toHaveLength(2);
      // The target page's signal list (a spaced list of left-ruled items)
      // is its own: here rows are ruled only between each other.
      for (const row of rows) {
        const cs = getComputedStyle(row);
        expect(cs.borderLeftStyle).not.toBe("solid");
        expect(parseFloat(cs.marginBottom || "0")).toBe(0);
        expect(parseFloat(cs.paddingLeft || "0")).toBe(0);
        expect(cs.paddingTop).toBe("8px"); // --space-2
      }
      expect(getComputedStyle(rows[1]).borderTopStyle).toBe("solid");
    } finally {
      sheet.remove();
    }
  });

  it("no_signals_hides_the_section", async () => {
    const api = fakeApi();
    api.signals = [];
    teardown = renderApp(root);
    await flush();

    expect(section("signals").hidden).toBe(true);
  });

  it("show_more_asks_for_more_signals", async () => {
    const api = fakeApi();
    api.signals = Array.from({ length: 30 }, (_, i) => signal(i % 2 ? "alpha" : "charlie", `pattern ${i}`, 60 * (i + 1)));
    teardown = renderApp(root);
    await flush();

    const signals = section("signals");
    expect(signals.querySelectorAll("li.signal-row")).toHaveLength(20);
    buttonIn(signals, "Show more").click();
    await flush();

    expect(queries(api, "/api/signals").at(-1)).toEqual({ limit: "100" });
    expect(signals.querySelectorAll("li.signal-row")).toHaveLength(30);
    // Everything is on screen: nothing more to show.
    expect(Array.from(signals.querySelectorAll("button")).filter((b) => visible(b))).toEqual([]);

    // The minute's refresh keeps the wider limit.
    await vi.advanceTimersByTimeAsync(60_000);
    expect(queries(api, "/api/signals").at(-1)).toEqual({ limit: "100" });
  });

  it("sections_refresh_every_minute", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    const sections = ["/api/timeline", "/api/incidents", "/api/signals"];
    expect(sections.map((p) => api.count(p))).toEqual([1, 1, 1]);

    // Polls that change nothing ask for nothing, the first one included.
    await vi.advanceTimersByTimeAsync(55_000);
    expect(sections.map((p) => api.count(p))).toEqual([1, 1, 1]);

    await vi.advanceTimersByTimeAsync(5_000);
    expect(sections.map((p) => api.count(p))).toEqual([2, 2, 2]);

    // What the minute brought is drawn.
    api.incidents = { "7d": [OLD_INCIDENT], "30d": [OLD_INCIDENT] };
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sections.map((p) => api.count(p))).toEqual([3, 3, 3]);
    expect(
      Array.from(section("incidents").querySelectorAll("li.incident-row a.incident-title")).map((a) => a.textContent),
    ).toEqual(["delta · web-vitals / tls"]);
  });

  it("while_beacon_cannot_be_reached_nothing_reloads_and_each_section_loads_on_the_first_good_tick", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    const sections = ["/api/timeline", "/api/incidents", "/api/signals"];
    expect(sections.map((p) => api.count(p))).toEqual([1, 1, 1]);
    const sparklines = api.allSeriesCalls().length;

    // BEACON stops answering for two minutes: the poll goes stale, and any
    // other read would fail too. "Can't reach BEACON" is the one thing said.
    api.statusError = "no answer within 15 s";
    for (const p of sections) api.fail.add(p);
    await vi.advanceTimersByTimeAsync(120_000);
    expect(sections.map((p) => api.count(p))).toEqual([1, 1, 1]);
    expect(api.allSeriesCalls()).toHaveLength(sparklines);
    expect(screenBanners()).toEqual([]);
    expect(appNoticesText()).toMatch(/^Can't reach BEACON: /);

    // The first good tick loads what the minute would have.
    api.statusError = null;
    api.fail.clear();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(sections.map((p) => api.count(p))).toEqual([2, 2, 2]);
    expect(api.allSeriesCalls().length).toBeGreaterThan(sparklines);
    expect(screenBanners()).toEqual([]);
  });

  it("an_overview_opened_while_beacon_is_not_answering_recovers_every_section (trace)", async () => {
    const api = fakeApi();
    const sections = ["/api/timeline", "/api/incidents", "/api/signals"] as const;
    api.statusError = "connection refused";
    for (const p of sections) api.fail.add(p);
    teardown = renderApp(root);
    await flush();
    expect(screenBanners().map((b) => b.split(":")[0])).toEqual([
      "Could not load the timeline",
      "Could not load incidents",
      "Could not load signals",
    ]);

    // BEACON answers again: one poll later each section is drawn and no
    // banner is left, without waiting for the minute.
    api.statusError = null;
    api.fail.clear();
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(screenBanners()).toEqual([]);
    expect(sections.map((p) => api.count(p))).toEqual([2, 2, 2]);
    expect(section("timeline").querySelectorAll(".timeline-row").length).toBeGreaterThan(0);
    expect(section("incidents").querySelectorAll("li.incident-row").length).toBeGreaterThan(0);
    expect(section("signals").querySelectorAll("li.signal-row").length).toBeGreaterThan(0);
  });

  it("a_new_outage_on_the_poll_refetches_at_once", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(api.count("/api/incidents")).toBe(1);
    expect(api.count("/api/timeline")).toBe(1);

    // foxtrot goes down: the next poll shows a new `since`.
    const next = mixed();
    next[4].metrics[0] = metric("uptime", { state: "down", last_outcome: "down", since: ago(20) });
    api.targets = next;
    api.incidents = {
      "7d": [
        ...INCIDENTS,
        {
          kind: "incident",
          target: "foxtrot",
          plugin: "web-vitals",
          metric: "uptime",
          started_at: ago(20),
          ended_at: null,
          worst: "down",
          reason: "connection refused",
          cause: null,
        },
      ],
      "30d": [],
    };
    await vi.advanceTimersByTimeAsync(5_000);

    expect(api.count("/api/incidents")).toBe(2);
    expect(api.count("/api/timeline")).toBe(2);
    const titles = Array.from(section("incidents").querySelectorAll("a.incident-title")).map((a) => a.textContent);
    expect(titles[0]).toBe("foxtrot · web-vitals / uptime");
    const foxtrot = Array.from(section("timeline").querySelectorAll(".timeline-row")).find(
      (r) => r.querySelector("a.timeline-name")?.textContent === "foxtrot",
    );
    expect(foxtrot?.querySelector(".band-down")).not.toBeNull();
  });

  it("a_failing_section_keeps_its_data_and_spares_the_others", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    expect(section("timeline").querySelectorAll(".timeline-row")).toHaveLength(5);

    api.fail.add("/api/timeline");
    await vi.advanceTimersByTimeAsync(60_000);

    const timeline = section("timeline");
    expect(sectionBanners(timeline)).toEqual([
      "Could not load the timeline: database is locked. Showing the last loaded; retrying.",
    ]);
    expect(timeline.querySelectorAll(".timeline-row")).toHaveLength(5);
    expect(sectionBanners(section("incidents"))).toEqual([]);
    expect(sectionBanners(section("signals"))).toEqual([]);
    expect(section("incidents").querySelectorAll("li.incident-row")).toHaveLength(3);
    expect(section("signals").querySelectorAll("li.signal-row")).toHaveLength(2);
    expect(cards()).toHaveLength(2);

    // The others fail on their own too, each saying which.
    api.fail.add("/api/incidents");
    api.fail.add("/api/signals");
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sectionBanners(section("incidents"))).toEqual([
      "Could not load incidents: database is locked. Showing the last loaded; retrying.",
    ]);
    expect(sectionBanners(section("signals"))).toEqual([
      "Could not load signals: database is locked. Showing the last loaded; retrying.",
    ]);
    expect(section("incidents").querySelectorAll("li.incident-row")).toHaveLength(3);
    expect(section("signals").querySelectorAll("li.signal-row")).toHaveLength(2);

    // Recovered: the banners go.
    api.fail.clear();
    await vi.advanceTimersByTimeAsync(60_000);
    for (const name of ["timeline", "incidents", "signals"] as const) expect(sectionBanners(section(name))).toEqual([]);
  });

  it("a_401_from_a_section_stops_the_screen_behind_one_prompt", async () => {
    const api = fakeApi();
    // Only the incidents are refused: the poll keeps its access, so no
    // app-level prompt tears the screen down for the section.
    api.unauthorized.add("/api/incidents");
    teardown = renderApp(root);
    await flush();

    expect(document.querySelectorAll("form.token-form")).toHaveLength(1);
    const sections = ["/api/timeline", "/api/incidents", "/api/signals"];
    const before = sections.map((p) => api.count(p));
    const seriesBefore = api.allSeriesCalls().length;

    // A minute on, nothing behind the prompt asks again.
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sections.map((p) => api.count(p))).toEqual(before);
    expect(api.allSeriesCalls()).toHaveLength(seriesBefore);
    expect(document.querySelectorAll("form.token-form")).toHaveLength(1);
  });

  it("a_section_that_never_loaded_says_it_is_retrying", async () => {
    const api = fakeApi();
    api.fail.add("/api/incidents");
    teardown = renderApp(root);
    await flush();

    expect(sectionBanners(section("incidents"))).toEqual(["Could not load incidents: database is locked. Retrying."]);
    // Nothing was loaded, so nothing claims there were no incidents.
    expect(section("incidents").textContent).not.toContain("No incidents");
    expect(section("timeline").querySelectorAll(".timeline-row")).toHaveLength(5);
  });
});

/// The overview's alerts banner, when one is on screen.
function alertsBanner(): HTMLElement | null {
  const el = document.querySelector<HTMLElement>("#screen .banner-warning");
  return visible(el) ? el : null;
}

/// The Warnings section; fails the test when there is none.
function warningsSection(): HTMLElement {
  const el = document.querySelector<HTMLElement>("#screen section.warnings");
  if (el === null) throw new Error("no warnings section");
  return el;
}

/// Each Warnings line as [icon kind, target link, metric link, reason, duration].
function warningRows(): [string, string, string, string, string][] {
  return Array.from(warningsSection().querySelectorAll("li.warning-row")).map((li) => {
    const icon = li.querySelector(".status-icon");
    const [targetLink, metricLink] = Array.from(li.querySelectorAll<HTMLAnchorElement>("a"));
    return [
      icon?.getAttribute("aria-label") ?? "",
      `${targetLink?.textContent} -> ${targetLink?.getAttribute("href")}`,
      `${metricLink?.textContent} -> ${metricLink?.getAttribute("href")}`,
      li.querySelector(".warning-reason")?.textContent ?? "",
      li.querySelector(".warning-duration")?.textContent ?? "",
    ];
  });
}

describe("the home page's alerts banner and warnings", () => {
  it("the_banner_shows_with_no_channel_and_links_to_settings", async () => {
    const api = fakeApi();
    api.settings = settingsWith({ notifiers: [], email: null });
    teardown = renderApp(root);
    await flush();

    const banner = alertsBanner();
    expect(banner).not.toBeNull();
    expect(banner!.textContent).toBe("Alerts go nowhere: no email or webhook is set up. Set one up in Settings");
    const link = banner!.querySelector("a");
    expect(link?.textContent).toBe("Set one up in Settings");
    expect(link?.getAttribute("href")).toBe("#/settings");
    // Above the summary.
    const summary = document.querySelector("#screen section.summary")!;
    expect(banner!.compareDocumentPosition(summary) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    // The rest of the page is there too.
    expect(cards()).toHaveLength(2);
  });

  it("the_banner_hides_with_a_channel", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    expect(alertsBanner()).toBeNull();

    // Email alone is a channel too.
    teardown();
    root.innerHTML = "";
    api.settings = settingsWith({
      notifiers: [],
      email: {
        host: "smtp.example.com",
        port: 587,
        security: "starttls",
        username: null,
        from: "beacon@example.com",
        to: ["ops@example.com"],
        password_set: false,
      },
    });
    teardown = renderApp(root);
    await flush();
    expect(alertsBanner()).toBeNull();
  });

  it("a_failed_settings_fetch_shows_no_banner", async () => {
    for (const refuse of ["fail", "unauthorized"] as const) {
      const api = fakeApi();
      api.settings = settingsWith({ notifiers: [], email: null });
      api[refuse].add("/api/settings");
      teardown = renderApp(root);
      await flush();

      // The overview asked, once per load, and could not read the answer.
      expect(api.count("/api/settings"), refuse).toBe(1);
      expect(alertsBanner(), refuse).toBeNull();
      // A refused settings read is not the whole screen refused.
      expect(document.querySelectorAll("form.token-form"), refuse).toHaveLength(0);
      expect(cards(), refuse).toHaveLength(2);
      expect(section("incidents").querySelectorAll("li.incident-row"), refuse).toHaveLength(3);

      // Polls do not ask again.
      await vi.advanceTimersByTimeAsync(60_000);
      expect(api.count("/api/settings"), refuse).toBe(1);
      teardown();
      teardown = undefined;
      root.innerHTML = "";
    }
  });

  it("warnings_list_each_degraded_check_with_its_reason_and_link", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    const warnings = warningsSection();
    expect(visible(warnings)).toBe(true);
    expect(headingOf(warnings)).toBe("Warnings");
    expect(warnings.querySelector("h2")?.textContent).toBe("Warnings");
    // Below Incidents, above Signals.
    const incidents = section("incidents");
    const signals = section("signals");
    expect(incidents.compareDocumentPosition(warnings) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(warnings.compareDocumentPosition(signals) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // delta's tls has been degraded for 2 h, charlie's uptime for 1 h.
    expect(warningRows()).toEqual([
      [
        "degraded",
        "delta -> #/targets/delta",
        "web-vitals / tls -> #/targets/delta?metric=web-vitals/tls",
        "certificate expires in 5 days",
        "for 2h",
      ],
      ["degraded", "charlie -> #/targets/charlie", "web-vitals / uptime -> #/targets/charlie?metric=web-vitals/uptime", "slow", "for 1h"],
    ]);
  });

  it("no_degraded_check_hides_warnings", async () => {
    const api = fakeApi([up("alpha"), bravo()]);
    teardown = renderApp(root);
    await flush();
    expect(visible(warningsSection())).toBe(false);
    expect(warningsSection().querySelectorAll("li.warning-row")).toHaveLength(0);

    // A check turns degraded: the next poll lists it.
    api.targets = [up("alpha"), bravo(), delta()];
    await vi.advanceTimersByTimeAsync(5_000);
    expect(visible(warningsSection())).toBe(true);
    expect(warningRows().map((r) => r[1])).toEqual(["delta -> #/targets/delta"]);

    // It recovers: the card goes again.
    api.targets = [up("alpha"), bravo(), up("delta")];
    await vi.advanceTimersByTimeAsync(5_000);
    expect(visible(warningsSection())).toBe(false);
  });
});

const UNANSWERED =
  "BEACON did not answer within 60 s. The change may or may not have been applied: check before trying again.";

/// The silences strip's banner on the overview.
function stripBanner(): HTMLElement {
  const el = document.querySelector<HTMLElement>("#screen section.silences .banner");
  expect(el, "the silences strip's banner").not.toBeNull();
  return el!;
}

describe("an overview change BEACON does not answer", () => {
  it("a_silence_with_no_answer_says_it_may_have_been_applied", async () => {
    const api = fakeApi();
    api.hang.add("POST /api/silences");
    teardown = renderApp(root);
    await flush();

    const menu = document.querySelector<HTMLSelectElement>(
      '#screen .page-header select[aria-label="Silence all targets"]',
    )!;
    menu.value = "1h";
    menu.dispatchEvent(new Event("change"));
    await flush();
    // Off while its write is in flight, so a second choice sends nothing.
    expect(menu.disabled).toBe(true);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(menu.disabled).toBe(false);

    expect(visible(stripBanner())).toBe(true);
    expect(stripBanner().textContent).toBe(UNANSWERED);
    expect(stripBanner().getAttribute("role")).toBe("alert");

    await vi.advanceTimersByTimeAsync(60_000);
    expect(api.calls.filter((c) => c.method === "POST" && c.path === "/api/silences")).toHaveLength(1);
  });

  it("ending_a_silence_with_no_answer_says_it_may_have_been_applied", async () => {
    const api = fakeApi();
    api.silences = [
      {
        id: 7,
        target: null,
        starts_at: new Date(NOW - 600_000).toISOString(),
        ends_at: new Date(NOW + 3_600_000).toISOString(),
        reason: null,
        status: "active",
      },
    ];
    api.hang.add("DELETE /api/silences/7");
    teardown = renderApp(root);
    await flush();

    const endButton = (): HTMLButtonElement | null =>
      document.querySelector<HTMLButtonElement>("#screen .silence-list li button");
    expect(endButton()).not.toBeNull();
    endButton()!.click();
    await flush();
    // Off while its write is in flight, and still off once a poll has
    // redrawn the list.
    expect(endButton()?.disabled).toBe(true);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(endButton()?.disabled).toBe(true);
    await vi.advanceTimersByTimeAsync(50_000);
    expect(endButton()?.disabled).toBe(false);

    expect(visible(stripBanner())).toBe(true);
    expect(stripBanner().textContent).toBe(UNANSWERED);
    expect(stripBanner().getAttribute("role")).toBe("alert");

    await vi.advanceTimersByTimeAsync(60_000);
    expect(api.calls.filter((c) => c.method === "DELETE" && c.path === "/api/silences/7")).toHaveLength(1);
  });

  it("an_answer_with_no_reply_says_it_may_have_been_saved", async () => {
    const api = fakeApi();
    const stop: IncidentView = {
      ...INCIDENTS[1],
      cause: { cause: "clean_stop", pending: false, evidence: [], changes: [], also_down: [], answer: null },
    };
    api.incidents = { "7d": [stop], "30d": [stop] };
    api.hang.add("POST /api/incidents/answer");
    teardown = renderApp(root);
    await flush();

    const buttons = Array.from(document.querySelectorAll<HTMLButtonElement>("#screen .incident-answer button"));
    expect(buttons.map((b) => b.textContent)).toEqual(["Planned", "Not planned"]);
    buttons[0].click();
    await flush();
    // Off while the answer is in flight.
    expect(buttons.map((b) => b.disabled)).toEqual([true, true]);
    await vi.advanceTimersByTimeAsync(60_000);

    const error = document.querySelector<HTMLElement>("#screen .incident-answer-error");
    expect(error).not.toBeNull();
    expect(error!.hidden).toBe(false);
    expect(error!.textContent).toBe(UNANSWERED);
    expect(error!.getAttribute("role")).toBe("alert");
    expect(buttons.map((b) => b.disabled)).toEqual([false, false]);

    await vi.advanceTimersByTimeAsync(60_000);
    expect(api.calls.filter((c) => c.method === "POST" && c.path === "/api/incidents/answer")).toHaveLength(1);
  });
});
