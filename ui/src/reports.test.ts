// @vitest-environment happy-dom
// The Reports page: it asks for the current month's report, draws each
// target with its per-metric rows behind a disclosure, refetches when the
// month changes (ignoring a late answer for an older choice), downloads the
// CSV built from the same JSON, and says so when there are no targets or
// the request fails.
//
// The page is driven through a stubbed global `fetch` answering with the
// generated `ReportResponse` shape, never a mocked api.ts. The clock is
// pinned to 26 September 2026, 12:00 local, and month bounds are compared
// against `new Date(y, m, 1)` built in the same zone, so each expectation
// reads the same in any time zone.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ReportResponse } from "./api";
import { monthOptions, reportCsv } from "./lib/reports";
import { renderReports } from "./reports";

/// 26 September 2026, 12:00 local.
const NOW = new Date(2026, 8, 26, 12, 0);

/// A report for `from`..`to`: "shop" with an outage and two metrics, and
/// "api" with nothing measured.
function report(from: string, to: string, shopUptime = 99.93): ReportResponse {
  return {
    from,
    to,
    targets: [
      {
        name: "shop",
        uptime_pct: shopUptime,
        measured_secs: 2_246_400,
        down_secs: 1500,
        incidents: 2,
        down_incidents: 2,
        mttr_secs: 3900,
        longest_secs: 1500,
        metrics: [
          {
            plugin: "web-vitals",
            metric: "uptime",
            uptime_pct: shopUptime,
            measured_secs: 2_246_400,
            down_secs: 1500,
            incidents: 2,
            down_incidents: 2,
            mttr_secs: 3900,
            longest_secs: 1500,
          },
          {
            plugin: "web-vitals",
            metric: "content",
            uptime_pct: 100,
            measured_secs: 2_246_400,
            down_secs: 0,
            incidents: 0,
            down_incidents: 0,
            mttr_secs: null,
            longest_secs: null,
          },
        ],
      },
      {
        name: "api",
        uptime_pct: null,
        measured_secs: 0,
        down_secs: 0,
        incidents: 0,
        down_incidents: 0,
        mttr_secs: null,
        longest_secs: null,
        metrics: [
          {
            plugin: "web-vitals",
            metric: "uptime",
            uptime_pct: null,
            measured_secs: 0,
            down_secs: 0,
            incidents: 0,
            down_incidents: 0,
            mttr_secs: null,
            longest_secs: null,
          },
        ],
      },
    ],
  };
}

function json(body: unknown): Response {
  return new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
}

/// A fake `/api/reports` behind a stubbed `fetch`. Records each request's
/// URL. `answer` decides each response from the parsed `from` and `to`;
/// by default it serves `report(from, to)`.
function fakeApi(answer?: (from: string, to: string) => Promise<Response>) {
  const urls: string[] = [];
  vi.stubGlobal("fetch", (input: string): Promise<Response> => {
    urls.push(input);
    const url = new URL(input, "http://beacon.test");
    if (url.pathname !== "/api/reports") return Promise.resolve(new Response("not found", { status: 404 }));
    const from = url.searchParams.get("from") ?? "";
    const to = url.searchParams.get("to") ?? "";
    return answer ? answer(from, to) : Promise.resolve(json(report(from, to)));
  });
  return { urls };
}

/// Let every pending fetch settle and the page draw.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// The target rows' first cells' text, top to bottom.
function targetNames(): string[] {
  return Array.from(root.querySelectorAll("button.disclosure")).map((b) => b.textContent?.trim() ?? "");
}

/// The text of every cell in the row whose disclosure names `name`.
function rowCells(name: string): string[] {
  const button = Array.from(root.querySelectorAll<HTMLButtonElement>("button.disclosure")).find(
    (b) => b.textContent?.trim() === name,
  );
  expect(button, `a disclosure button for ${name}`).toBeDefined();
  const row = button!.closest("tr");
  expect(row, `${name}'s button sits in a table row`).not.toBeNull();
  return Array.from(row!.cells).map((c) => c.textContent?.trim() ?? "");
}

function monthSelect(): HTMLSelectElement {
  const select = root.querySelector<HTMLSelectElement>("select#report-month");
  expect(select, "a select#report-month").not.toBeNull();
  return select!;
}

function buttonNamed(text: string): HTMLButtonElement {
  const found = Array.from(root.querySelectorAll<HTMLButtonElement>("button")).find(
    (b) => b.textContent?.trim() === text,
  );
  expect(found, `a "${text}" button`).toBeDefined();
  return found!;
}

let root: HTMLElement;
let dispose: (() => void) | undefined;

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  localStorage.clear();
  root = document.createElement("div");
  document.body.appendChild(root);
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  root.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("the Reports page", () => {
  it("the_page_asks_for_the_current_month_and_draws_each_target", async () => {
    const api = fakeApi();
    dispose = renderReports(root);
    await flush();

    const from = new Date(2026, 8, 1).toISOString();
    const to = new Date(2026, 9, 1).toISOString();
    expect(api.urls[0]).toBe(`/api/reports?from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`);
    expect(api.urls).toHaveLength(1);

    expect(root.querySelector("h1")?.textContent).toBe("Reports");
    expect(monthSelect().options).toHaveLength(12);
    expect(monthSelect().value).toBe("2026-09");
    expect(root.textContent).toContain(
      "History older than the store's retention (90 days by default) has been pruned, so earlier months show No data.",
    );

    const headers = Array.from(root.querySelectorAll("thead th")).map((th) => th.textContent?.trim());
    expect(headers).toEqual(["Target", "Uptime", "Downtime", "Incidents", "MTTR", "Longest"]);
    expect(targetNames()).toEqual(["shop", "api"]);
    // Every incident is an outage (down_incidents equals incidents), so the
    // cell is the count alone, not "2, 2 down".
    expect(rowCells("shop")).toEqual(["shop", "99.93 %", "25 min", "2", "1 h 5 min", "25 min"]);
    expect(rowCells("api")).toEqual(["api", "No data", "—", "0", "—", "—"]);
    expect(buttonNamed("Download CSV").disabled).toBe(false);
  });

  it("choosing_a_month_refetches_and_a_late_answer_is_ignored", async () => {
    // September's answer is held back until after August's.
    let releaseSeptember: (() => void) | undefined;
    const api = fakeApi((from, to) => {
      if (from === new Date(2026, 8, 1).toISOString()) {
        return new Promise((resolve) => {
          releaseSeptember = () => resolve(json(report(from, to, 11.11)));
        });
      }
      return Promise.resolve(json(report(from, to, 88.88)));
    });
    dispose = renderReports(root);
    await flush();
    expect(buttonNamed("Download CSV").disabled, "nothing has loaded yet").toBe(true);

    const select = monthSelect();
    select.value = "2026-08";
    select.dispatchEvent(new Event("change"));
    await flush();

    expect(api.urls).toHaveLength(2);
    const august = new URL(api.urls[1], "http://beacon.test");
    expect(august.searchParams.get("from")).toBe(new Date(2026, 7, 1).toISOString());
    expect(august.searchParams.get("to")).toBe(new Date(2026, 8, 1).toISOString());
    expect(rowCells("shop")[1]).toBe("88.88 %");

    expect(releaseSeptember, "September was asked for first").toBeDefined();
    releaseSeptember!();
    await flush();

    expect(rowCells("shop")[1], "the late September answer is ignored").toBe("88.88 %");
    expect(monthSelect().value).toBe("2026-08");
  });

  it("the_disclosure_toggles_metric_rows_and_announces", async () => {
    fakeApi();
    dispose = renderReports(root);
    await flush();

    const button = root.querySelector<HTMLButtonElement>("button.disclosure");
    expect(button).not.toBeNull();
    const controls = button!.getAttribute("aria-controls") ?? "";
    expect(controls).toBe("report-0-metrics");
    const body = document.getElementById(controls) as HTMLTableSectionElement | null;
    expect(body?.tagName).toBe("TBODY");
    expect(root.contains(body)).toBe(true);

    expect(button!.getAttribute("aria-expanded")).toBe("false");
    expect(body!.hidden).toBe(true);
    // happy-dom has no HTMLTableSectionElement.rows; the rows are its <tr>s.
    const rows = Array.from(body!.querySelectorAll("tr"));
    const labels = rows.map((r) => r.cells[0].textContent?.trim());
    expect(labels).toEqual(["web-vitals / uptime", "web-vitals / content"]);
    expect(Array.from(rows[0].cells).map((c) => c.textContent?.trim())).toEqual([
      "web-vitals / uptime",
      "99.93 %",
      "25 min",
      "2",
      "1 h 5 min",
      "25 min",
    ]);

    button!.click();
    expect(button!.getAttribute("aria-expanded")).toBe("true");
    expect(body!.hidden).toBe(false);

    button!.click();
    expect(button!.getAttribute("aria-expanded")).toBe("false");
    expect(body!.hidden).toBe(true);
  });

  it("download_builds_the_csv", async () => {
    fakeApi();
    dispose = renderReports(root);
    await flush();

    const blobs: Blob[] = [];
    vi.spyOn(URL, "createObjectURL").mockImplementation((blob: Blob | MediaSource) => {
      blobs.push(blob as Blob);
      return "blob:beacon-test";
    });
    const revoke = vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
    const clicked: HTMLAnchorElement[] = [];
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
      clicked.push(this);
    });

    buttonNamed("Download CSV").click();
    await flush();

    const month = monthOptions(NOW)[0];
    const expected = reportCsv(report(month.from, month.to), month);
    expect(blobs).toHaveLength(1);
    expect(blobs[0].type).toBe("text/csv");
    expect(await blobs[0].text()).toBe(expected);

    expect(clicked).toHaveLength(1);
    expect(clicked[0].getAttribute("download")).toBe("beacon-report-2026-09.csv");
    expect(clicked[0].getAttribute("href")).toBe("blob:beacon-test");
    expect(revoke).toHaveBeenCalledWith("blob:beacon-test");
    expect(root.contains(clicked[0]), "the temporary link is gone").toBe(false);
  });

  it("no_targets_and_errors", async () => {
    // No targets: the empty state, and no table.
    fakeApi((from, to) => Promise.resolve(json({ from, to, targets: [] } satisfies ReportResponse)));
    dispose = renderReports(root);
    await flush();

    const empty = root.querySelector(".empty-state");
    expect(empty?.textContent).toBe("No targets yet: add one to see reports.");
    expect(root.querySelector("table")).toBeNull();
    dispose();
    dispose = undefined;
    root.innerHTML = "";

    // A 500: the error banner with Retry, which refetches and draws.
    let fail = true;
    const api = fakeApi((from, to) =>
      Promise.resolve(fail ? new Response("database is locked", { status: 500 }) : json(report(from, to))),
    );
    dispose = renderReports(root);
    await flush();

    const banner = root.querySelector<HTMLElement>(".banner-error");
    expect(banner, "an error banner").not.toBeNull();
    expect(banner!.hidden).toBe(false);
    expect(banner!.textContent).toContain("database is locked");
    expect(root.querySelector("table")).toBeNull();
    expect(buttonNamed("Download CSV").disabled).toBe(true);

    fail = false;
    buttonNamed("Retry").click();
    await flush();

    expect(api.urls).toHaveLength(2);
    expect(api.urls[1]).toBe(api.urls[0]);
    expect(root.querySelector<HTMLElement>(".banner-error")?.hidden ?? true).toBe(true);
    expect(targetNames()).toEqual(["shop", "api"]);
    expect(buttonNamed("Download CSV").disabled).toBe(false);
  });
});
