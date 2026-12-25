// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  HistoryEntry,
  IncidentView,
  MetricStatus,
  ReportResponse,
  SeriesResponse,
  SettingsResponse,
  SignalEntry,
  TargetConfigView,
  TargetStatus,
  TimelineResponse,
  UiManifest,
} from "./api";
import { renderApp } from "./app";
import { STATUS_GLYPH, type StatusKind } from "./lib/status";
import { navigate } from "./test-hashchange";

/// A full `MetricStatus` whose kind is `kind`, every field of the generated
/// type set.
function metric(kind: StatusKind): MetricStatus {
  const unmeasured = kind === "unmeasured";
  return {
    plugin: "web-vitals",
    metric: "uptime",
    state: unmeasured ? "up" : kind,
    since: "2026-09-24T00:00:00Z",
    last_probe_at: "2026-09-24T12:00:00Z",
    last_outcome: unmeasured ? "unmeasured" : kind,
    last_latency_ms: unmeasured ? null : 120,
    samples: unmeasured ? {} : { latency_ms: 120 },
    last_reason: unmeasured ? "BEACON could not resolve DNS" : null,
    beacon_fault_since: unmeasured ? "2026-09-24T11:00:00Z" : null,
    declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }],
  };
}

/// A full `TargetStatus` named `name` with one metric of `kind`.
function target(name: string, kind: StatusKind): TargetStatus {
  return {
    metrics: [metric(kind)],
    name,
    address: `https://${name}.example.com`,
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

/// Named so alphabetical order differs from worst-first order.
const TARGETS: TargetStatus[] = [target("alpha", "up"), target("bravo", "unmeasured"), target("charlie", "down")];

/// One plugin, as /api/plugins serves it.
const MANIFESTS: UiManifest[] = [
  {
    plugin_id: "web-vitals",
    nav_label: "Web vitals",
    settings_schema: [],
    target_kinds: ["url"],
  },
];

const SETTINGS: SettingsResponse = {
  defaults: {
    interval: "30s",
    timeout: "10s",
    connect_timeout: "5s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
  },
  notifiers: [],
  webhook_follow_ups: false,
  email: null,
};

const EMPTY_SERIES: SeriesResponse = { range: "24h", bucket_secs: 300, points: [] };

/// Two buckets, so the home page's sparklines draw a line.
const TWO_POINTS: SeriesResponse = {
  range: "24h",
  bucket_secs: 300,
  points: [
    { at: "2026-09-24T10:00:00Z", min: 60, avg: 65, max: 70, count: 10 },
    { at: "2026-09-24T11:00:00Z", min: 80, avg: 95, max: 120, count: 10 },
  ],
};

/// One probe, so the target page draws its history table.
const HISTORY: HistoryEntry[] = [
  { at: "2026-09-24T12:00:00Z", outcome: "down", status: null, reason: "connection refused", latency_ms: null, samples: {} },
];

/// The home page's timeline: every target in its state all day, and bravo's
/// BEACON fault over the last hour.
const TIMELINE: TimelineResponse = {
  range: "24h",
  from: "2026-09-23T12:00:00Z",
  to: "2026-09-24T12:00:00Z",
  targets: TARGETS.map((t) => ({
    name: t.name,
    metrics: t.metrics.map((m) => ({
      plugin: m.plugin,
      metric: m.metric,
      segments: [{ from: "2026-09-23T12:00:00Z", to: "2026-09-24T12:00:00Z", state: m.state }],
      faults: m.beacon_fault_since === null ? [] : [{ from: m.beacon_fault_since, to: "2026-09-24T12:00:00Z" }],
      incidents: [],
    })),
  })),
};

/// charlie's outage and bravo's BEACON fault, both ongoing.
const INCIDENTS: IncidentView[] = [
  {
    kind: "incident",
    target: "charlie",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: "2026-09-24T11:00:00Z",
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
    started_at: "2026-09-24T11:00:00Z",
    ended_at: null,
    worst: null,
    reason: "BEACON could not resolve DNS",
    cause: null,
  },
];

const SIGNALS: SignalEntry[] = [
  {
    target: "charlie",
    first_at: "2026-09-24T10:00:00Z",
    last_at: "2026-09-24T11:00:00Z",
    count: 3,
    plugin: "web-vitals",
    analyst: "latency-drift",
    severity: "warning",
    summary: "Latency has been rising for an hour",
    detail: null,
  },
];

/// The Reports page's answer: every target with its one metric, charlie
/// with an outage.
function report(from: string, to: string): ReportResponse {
  return {
    from,
    to,
    targets: TARGETS.map((t) => {
      const down = t.name === "charlie";
      const figures = {
        uptime_pct: down ? 99.5 : 100,
        measured_secs: 86_400,
        down_secs: down ? 432 : 0,
        incidents: down ? 1 : 0,
        down_incidents: down ? 1 : 0,
        mttr_secs: down ? 432 : null,
        longest_secs: down ? 432 : null,
      };
      return {
        name: t.name,
        ...figures,
        metrics: t.metrics.map((m) => ({ plugin: m.plugin, metric: m.metric, ...figures })),
      };
    }),
  };
}

/// A fake BEACON API behind a stubbed global `fetch`, answering every path
/// the app's screens call with the real API's JSON shape. `targets` is what
/// `/api/status` returns and `series` what every series request does.
function fakeApi(targets: TargetStatus[] = TARGETS, series: SeriesResponse = EMPTY_SERIES): void {
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    const method = init?.method ?? "GET";
    if (path === "/api/status") return Promise.resolve(json(targets));
    if (path === "/api/plugins") return Promise.resolve(json(MANIFESTS));
    if (path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
    if (path === "/api/timeline") return Promise.resolve(json(TIMELINE));
    if (path === "/api/incidents") return Promise.resolve(json(INCIDENTS));
    if (path === "/api/signals") return Promise.resolve(json(SIGNALS));
    if (path === "/api/reports") {
      const url = new URL(input, "http://beacon.test");
      return Promise.resolve(json(report(url.searchParams.get("from") ?? "", url.searchParams.get("to") ?? "")));
    }
    if (path === "/api/settings" && method === "GET") return Promise.resolve(json(SETTINGS));
    if (path === "/api/targets/nightly/config") return Promise.resolve(json(NIGHTLY_CONFIG));
    if (/^\/api\/targets\/[^/]+\/history$/.test(path)) return Promise.resolve(json(HISTORY));
    if (/^\/api\/targets\/[^/]+\/(signals|analysts)$/.test(path)) return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) return Promise.resolve(json(series));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
}

/// The heartbeat target "nightly", with its one check-in metric.
const NIGHTLY: TargetStatus = {
  ...target("nightly", "up"),
  metrics: [{ ...metric("up"), plugin: "heartbeat", metric: "checkin", declared_samples: [], samples: {} }],
  address: "heartbeat",
  kind: "heartbeat",
};

/// "nightly" as `GET /api/targets/nightly/config` answers it.
const NIGHTLY_CONFIG: TargetConfigView = {
  name: "nightly",
  url: "",
  url_redacted: false,
  kind: "heartbeat",
  host: null,
  port: null,
  ping_path: "/ping/q3M1x0y7Vb2dQeFhK9sTzA",
  interval: null,
  timeout: null,
  connect_timeout: null,
  degraded_above: null,
  expect_status: null,
  failure_threshold: null,
  recovery_threshold: null,
  degraded_threshold: null,
  alert_cooldown: null,
  scope: null,
  settings: {},
};

/// happy-dom has no `Option` constructor, which the home screen's silence
/// menus use; this one behaves as the browser's `new Option(text, value)`.
function OptionShim(text = "", value?: string): HTMLOptionElement {
  const option = document.createElement("option");
  option.text = text;
  if (value !== undefined) option.value = value;
  return option;
}

/// Let every pending fetch settle and the screen render, without moving
/// the clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

let root: HTMLElement;
let teardown: (() => void) | undefined;

/// Mount the full app on `hash`.
async function open(hash: string): Promise<void> {
  window.location.hash = hash;
  vi.useFakeTimers();
  teardown = renderApp(root);
  await flush();
}

/// The topbar's menu button; fails the test when there is none.
function menuButton(): HTMLButtonElement {
  const button = document.querySelector<HTMLButtonElement>(".topbar button.menu-button");
  expect(button, "a menu button in the topbar").not.toBeNull();
  return button!;
}

/// The sidebar the menu button controls.
function sidebar(): HTMLElement {
  const el = document.getElementById("sidebar");
  expect(el, "an element with id sidebar").not.toBeNull();
  return el!;
}

/// Whether the sidebar is open, checked from both sides: the button's
/// aria-expanded and the sidebar's class must agree.
function isOpen(): boolean {
  const expanded = menuButton().getAttribute("aria-expanded");
  const open = sidebar().classList.contains("open");
  expect(expanded, "aria-expanded matches the sidebar's .open").toBe(String(open));
  return open;
}

beforeEach(() => {
  vi.stubGlobal("Option", OptionShim);
  // The target page records its selection with replaceState, which
  // happy-dom turns into a hashchange a browser never fires.
  vi.spyOn(window.history, "replaceState").mockImplementation(() => {});
  localStorage.clear();
  root = document.createElement("div");
  root.id = "app";
  document.body.appendChild(root);
});

afterEach(() => {
  teardown?.();
  teardown = undefined;
  root.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("at phone width", () => {
  it("has a menu button that toggles the sidebar and says so", async () => {
    fakeApi();
    await open("#/");

    const button = menuButton();
    expect(button.getAttribute("aria-controls")).toBe("sidebar");
    expect(sidebar().tagName).toBe("ASIDE");
    expect(isOpen()).toBe(false);

    button.click();
    expect(isOpen()).toBe(true);

    button.click();
    expect(isOpen()).toBe(false);
  });

  it("closes the open sidebar on Escape and puts focus back on the menu button", async () => {
    fakeApi();
    await open("#/");

    menuButton().click();
    const link = sidebar().querySelector<HTMLAnchorElement>("a.sidebar-target")!;
    link.focus();
    link.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));

    expect(isOpen()).toBe(false);
    expect(document.activeElement).toBe(menuButton());
  });

  it("closes the open sidebar when an entry is chosen", async () => {
    fakeApi();
    await open("#/");

    menuButton().click();
    sidebar().querySelector<HTMLAnchorElement>("a.sidebar-target")!.click();

    expect(isOpen()).toBe(false);
    expect(document.activeElement).toBe(menuButton());
  });

  it("closes the open sidebar on a click outside it", async () => {
    fakeApi();
    await open("#/");

    menuButton().click();
    sidebar().click();
    expect(isOpen(), "a click inside keeps it open").toBe(true);

    document.getElementById("main")!.click();
    expect(isOpen()).toBe(false);
    expect(document.activeElement).toBe(menuButton());
  });

  it("shows the worst state across every target in the topbar", async () => {
    fakeApi();
    await open("#/");

    const icon = document.querySelector(".topbar .status-icon");
    expect(icon, "a status icon in the topbar").not.toBeNull();
    expect(icon!.classList.contains("status-down")).toBe(true);
    expect(icon!.getAttribute("aria-label")).toContain(STATUS_GLYPH.down.label);
  });

  it("never shows a BEACON fault as down in the topbar", async () => {
    fakeApi([target("alpha", "up"), target("bravo", "unmeasured")]);
    await open("#/");

    const icon = document.querySelector(".topbar .status-icon");
    expect(icon, "a status icon in the topbar").not.toBeNull();
    expect(icon!.classList.contains("status-unmeasured")).toBe(true);
  });
});

describe("tables", () => {
  it("sit in a focusable, labelled scrolling region on the home page, a target page, settings and reports", async () => {
    for (const [hash, least] of [
      // The home page has had no tables since slice 9; any it gains must
      // scroll in a region too.
      ["#/", 0],
      ["#/targets/charlie", 1],
      ["#/settings", 0],
      ["#/reports", 1],
    ] as const) {
      fakeApi();
      await open(hash);

      const tables = Array.from(document.querySelectorAll("main table"));
      expect(tables.length, `tables on ${hash}`).toBeGreaterThanOrEqual(least);
      for (const table of tables) {
        const wrap = table.parentElement!;
        expect(wrap.classList.contains("table-scroll"), `${hash}: a table's parent is .table-scroll`).toBe(true);
        expect(wrap.getAttribute("tabindex")).toBe("0");
        expect(wrap.getAttribute("role")).toBe("region");
        expect(wrap.getAttribute("aria-label") ?? "", `${hash}: the region has a name`).not.toBe("");
      }

      teardown?.();
      teardown = undefined;
      vi.useRealTimers();
    }
  });
});

describe("the home page", () => {
  it("names every section, and every trend and timeline bar is a labelled image", async () => {
    fakeApi(TARGETS, TWO_POINTS);
    await open("#/");

    for (const selector of [
      "section.summary",
      "section.problems",
      "section.timeline",
      "section.incidents",
      "section.signals",
    ]) {
      const section = document.querySelector(`#screen ${selector}`);
      expect(section, selector).not.toBeNull();
      const heading = document.getElementById(section!.getAttribute("aria-labelledby") ?? "");
      expect(heading?.tagName, `${selector} is labelled by a heading`).toBe("H2");
      expect(heading!.textContent ?? "").not.toBe("");
    }

    // The words name each tile's state; its icon must not say it twice.
    const icons = Array.from(document.querySelectorAll("#screen section.summary .status-icon"));
    expect(icons.length).toBeGreaterThan(0);
    for (const icon of icons) expect(icon.getAttribute("aria-hidden")).toBe("true");

    // charlie is down and bravo not measured: two cards, each with a trend.
    const trends = Array.from(document.querySelectorAll("#screen section.problems svg"));
    expect(trends).toHaveLength(2);
    for (const svg of trends) {
      expect(svg.getAttribute("role")).toBe("img");
      expect(svg.getAttribute("aria-label") ?? "").not.toBe("");
    }

    // One bar per target, each with its text alternative.
    const bars = Array.from(document.querySelectorAll("#screen section.timeline .timeline-bar"));
    expect(bars).toHaveLength(TARGETS.length);
    for (const bar of bars) {
      expect(bar.getAttribute("role")).toBe("img");
      expect(bar.getAttribute("aria-label") ?? "").toMatch(/^(alpha|bravo|charlie): ./);
    }

    // Nothing on home sets an inline style attribute (the strict CSP). The
    // timeline places its bands and ticks through the CSSOM
    // (element.style.left/width), which the CSP allows and which happy-dom
    // reflects as a style attribute (through setAttribute, so a spy cannot
    // tell the two apart; the_gui_runs_under_a_strict_csp bans
    // setAttribute("style" in the bundle). Those are the only ones, and they
    // carry a position and nothing else.
    const styled = Array.from(document.querySelectorAll<HTMLElement>("#screen [style]"));
    expect(styled.length).toBeGreaterThan(0);
    for (const el of styled) {
      expect(el.closest("section.timeline"), el.className).not.toBeNull();
      const props = Array.from({ length: el.style.length }, (_, i) => el.style.item(i));
      expect(props.filter((p) => p !== "left" && p !== "width"), el.className).toEqual([]);
    }
  });
});

describe("the alerts banner and the Warnings card", () => {
  it("heads the Warnings card and gives the alerts banner a live role", async () => {
    // No channel in SETTINGS, so the banner shows; delta is degraded.
    fakeApi([...TARGETS, target("delta", "degraded")]);
    await open("#/");

    const warnings = document.querySelector("#screen section.warnings");
    expect(warnings, "a Warnings section").not.toBeNull();
    const heading = document.getElementById(warnings!.getAttribute("aria-labelledby") ?? "");
    expect(heading?.tagName).toBe("H2");
    expect(heading?.textContent).toBe("Warnings");
    // The status icon on each line is a labelled image.
    const icons = Array.from(warnings!.querySelectorAll(".status-icon"));
    expect(icons).toHaveLength(1);
    expect(icons[0].getAttribute("role")).toBe("img");
    expect(icons[0].getAttribute("aria-label")).toBe("degraded");

    for (const where of ["#/", "#/settings"]) {
      if (where !== "#/") {
        navigate(where);
        await flush();
      }
      const banner = document.querySelector("#screen .banner-warning");
      expect(banner, `${where} has the alerts banner`).not.toBeNull();
      expect(["status", "alert"], where).toContain(banner!.getAttribute("role"));
    }
  });
});

describe("the Reports page", () => {
  it("labels its month picker, names every button, heads every column and ties each disclosure to its rows", async () => {
    fakeApi();
    await open("#/reports");

    const screen = document.getElementById("screen")!;
    expect(screen.querySelectorAll("h1")).toHaveLength(1);
    expect(screen.querySelector("h1")!.textContent).toBe("Reports");

    // The month picker has a visible label.
    const select = screen.querySelector<HTMLSelectElement>("select#report-month");
    expect(select, "a select#report-month").not.toBeNull();
    const label = screen.querySelector<HTMLLabelElement>('label[for="report-month"]');
    expect(label?.textContent?.trim() ?? "", "the select's label").not.toBe("");

    // Every button says what it does.
    const buttons = Array.from(screen.querySelectorAll<HTMLButtonElement>("button"));
    expect(buttons.length).toBeGreaterThan(TARGETS.length);
    for (const b of buttons) {
      const name = (b.getAttribute("aria-label") ?? b.textContent ?? "").trim();
      expect(name, b.outerHTML).not.toBe("");
      expect(b.getAttribute("type")).toBe("button");
    }

    // Every column has a header cell with a scope, and each target row is
    // headed by its name.
    const table = screen.querySelector("table")!;
    const heads = Array.from(table.querySelectorAll("thead th"));
    expect(heads).toHaveLength(6);
    for (const th of heads) {
      expect(th.getAttribute("scope")).toBe("col");
      expect(th.textContent?.trim() ?? "").not.toBe("");
    }

    // Each disclosure controls an element on the page, and says whether it
    // is open.
    const disclosures = Array.from(screen.querySelectorAll<HTMLButtonElement>("button.disclosure"));
    expect(disclosures).toHaveLength(TARGETS.length);
    for (const b of disclosures) {
      expect(b.getAttribute("aria-expanded")).toMatch(/^(true|false)$/);
      const controlled = document.getElementById(b.getAttribute("aria-controls") ?? "");
      expect(controlled, `${b.textContent} controls an element`).not.toBeNull();
      expect(table.contains(controlled)).toBe(true);
    }
  });
});

describe("the target form", () => {
  it("groups its What to check choice under a legend, and labels each radio and field", async () => {
    fakeApi();
    await open("#/targets/new");

    const form = document.querySelector<HTMLFormElement>("main form.target-form");
    expect(form, "the target form").not.toBeNull();

    const fieldset = form!.querySelector("fieldset");
    expect(fieldset, "a fieldset for the kind choice").not.toBeNull();
    expect(fieldset!.querySelector(":scope > legend")?.textContent).toBe("What to check");

    const radios = Array.from(fieldset!.querySelectorAll<HTMLInputElement>('input[type="radio"]'));
    expect(radios.map((r) => r.value)).toEqual(["url", "host", "heartbeat"]);
    const labels = radios.map((r) => {
      expect(r.id, "each radio has an id").not.toBe("");
      expect(new Set(radios.map((x) => x.name)).size, "one radio group").toBe(1);
      return form!.querySelector(`label[for="${r.id}"]`)?.textContent ?? "";
    });
    expect(labels).toEqual(["Website (URL)", "Host", "Heartbeat (a job checks in)"]);

    // Every text input on the form has a visible label, shown or not.
    for (const input of Array.from(form!.querySelectorAll<HTMLInputElement>('input:not([type="radio"])'))) {
      const label = form!.querySelector(`label[for="${input.id}"]`);
      expect(label?.textContent?.trim() ?? "", `#${input.id}'s label`).not.toBe("");
    }
  });
});

describe("the target form's What stands behind it", () => {
  it("is a section its heading labels, and ties each field's note to its input", async () => {
    fakeApi();
    await open("#/targets/new");

    const form = document.querySelector<HTMLFormElement>("main form.target-form");
    expect(form, "the target form").not.toBeNull();
    const heading = Array.from(form!.querySelectorAll("h3")).find((h) => h.textContent === "What stands behind it");
    expect(heading, 'a "What stands behind it" heading').toBeDefined();
    expect(heading!.id, "the heading has an id").not.toBe("");
    const group = heading!.parentElement!;
    expect(group.tagName).toBe("SECTION");
    expect(group.getAttribute("aria-labelledby")).toBe(heading!.id);

    const inputs = Array.from(group.querySelectorAll<HTMLInputElement>("input"));
    expect(inputs.map((i) => i.id)).toEqual([
      "field-scope-guest",
      "field-scope-node",
      "field-scope-exporter",
      "field-scope-units",
      "field-scope-containers",
    ]);
    for (const input of inputs) {
      const label = form!.querySelector(`label[for="${input.id}"]`);
      expect(label?.textContent?.trim() ?? "", `#${input.id}'s label`).not.toBe("");
      // A field's error line is announced when it appears.
      const error = document.getElementById(`${input.id}-error`);
      if (error !== null) expect(error.getAttribute("role"), `#${error.id}`).toBe("alert");
    }
    // The fields with a note are described by it.
    for (const id of ["field-scope-guest", "field-scope-node", "field-scope-exporter"]) {
      const note = document.getElementById(`${id}-note`);
      expect(note, `#${id}-note`).not.toBeNull();
      expect(note!.textContent?.trim() ?? "").not.toBe("");
      expect(document.getElementById(id)?.getAttribute("aria-describedby")).toBe(`${id}-note`);
    }
  });
});

describe("a heartbeat target's Ping URL card", () => {
  it("labels its URL input and names its Copy button", async () => {
    fakeApi([NIGHTLY]);
    await open("#/targets/nightly");

    const card = document.querySelector<HTMLElement>("main .ping-card");
    expect(card, "a Ping URL card").not.toBeNull();
    const input = card!.querySelector<HTMLInputElement>("input");
    expect(input, "the URL input").not.toBeNull();
    expect(input!.id, "the URL input has an id").not.toBe("");
    const label = card!.querySelector(`label[for="${input!.id}"]`);
    expect(label?.textContent?.trim() ?? "", "the URL input's label").not.toBe("");

    const copy = Array.from(card!.querySelectorAll("button")).find((b) => b.textContent === "Copy URL");
    expect(copy, "a Copy URL button").toBeDefined();
    expect(copy!.type).toBe("button");
    // The copy result is announced.
    expect(card!.querySelector('[role="status"]'), "a status region for the copy result").not.toBeNull();
  });

  it("the_check_in_commands_are_keyboard_reachable", async () => {
    fakeApi([NIGHTLY]);
    await open("#/targets/nightly");

    // The commands scroll sideways on a phone: a keyboard user must be able
    // to reach the block to scroll it, and a screen reader must hear its name.
    const pre = document.querySelector<HTMLPreElement>("main .ping-card pre.ping-examples");
    expect(pre, "the check-in commands").not.toBeNull();
    expect(pre!.tabIndex).toBe(0);
    expect(pre!.getAttribute("tabindex")).toBe("0");
    expect(pre!.getAttribute("role")).toBe("region");
    expect(pre!.getAttribute("aria-label")).toBe("Example check-in commands");
  });
});
