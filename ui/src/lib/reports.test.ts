import { describe, expect, it } from "vitest";
import type { ReportMetric, ReportResponse, ReportTarget } from "../api";
import { durationText, incidentsCell, monthOptions, reportCsv, uptimeCell } from "./reports";

// Month bounds are built in the machine's local zone and compared against
// `new Date(y, m, 1)` built the same way, so each expectation reads the same
// in any time zone. The one test that needs a particular zone (a daylight-
// saving month) sets `process.env.TZ` before it builds any date and puts it
// back afterwards. The locale is passed explicitly for the labels.

/// With the clock at 26 September 2026, 12:00 local.
const NOW = new Date(2026, 8, 26, 12, 0);

describe("monthOptions", () => {
  it("offers_the_current_month_so_far_and_the_eleven_before_it", () => {
    const options = monthOptions(NOW, 12, "en-GB");
    expect(options).toHaveLength(12);
    const first = options[0];
    expect(first.key).toBe("2026-09");
    expect(first.label).toBe("September 2026 (so far)");
    expect(first.from).toBe(new Date(2026, 8, 1).toISOString());
    // The current month's end is next month's start; the server clips it.
    expect(first.to).toBe(new Date(2026, 9, 1).toISOString());
    expect(options[1].key).toBe("2026-08");
    expect(options[1].label).toBe("August 2026");
    expect(options[1].to).toBe(first.from);
    const last = options[options.length - 1];
    expect(last.key).toBe("2025-10");
    expect(last.label).toBe("October 2025");
    expect(last.from).toBe(new Date(2025, 9, 1).toISOString());
  });

  it("a_daylight_saving_month_is_an_hour_short", () => {
    const zone = process.env.TZ;
    process.env.TZ = "Europe/London";
    try {
      const march = monthOptions(new Date(2026, 8, 26, 12, 0), 12, "en-GB").find((o) => o.key === "2026-03");
      expect(march).toBeDefined();
      const span = Date.parse(march!.to) - Date.parse(march!.from);
      expect(span).toBe(31 * 86_400_000 - 3_600_000);
      // Local midnight in London on 1 March is 00:00 UTC (GMT).
      expect(march!.from).toBe("2026-03-01T00:00:00.000Z");
      // Local midnight on 1 April is 23:00 UTC the day before (BST).
      expect(march!.to).toBe("2026-03-31T23:00:00.000Z");
    } finally {
      if (zone === undefined) delete process.env.TZ;
      else process.env.TZ = zone;
    }
  });
});

describe("durationText", () => {
  it("reads_as_the_largest_units_that_fit", () => {
    expect(durationText(null)).toBe("—");
    expect(durationText(45)).toBe("45 s");
    expect(durationText(1500)).toBe("25 min");
    expect(durationText(3900)).toBe("1 h 5 min");
    expect(durationText(183600)).toBe("2 d 3 h");
  });
});

describe("uptimeCell", () => {
  it("shows_two_decimals_or_no_data", () => {
    expect(uptimeCell(99.93)).toBe("99.93 %");
    expect(uptimeCell(100)).toBe("100.00 %");
    // Rounded down, so any downtime never reads as perfect.
    expect(uptimeCell(99.999)).toBe("99.99 %");
    expect(uptimeCell(null)).toBe("No data");
  });
});

describe("incidentsCell", () => {
  it("is_the_count_alone_since_every_incident_is_an_outage", () => {
    expect(incidentsCell(3)).toBe("3");
    expect(incidentsCell(1)).toBe("1");
    expect(incidentsCell(0)).toBe("0");
  });
});

/// A metric report line, every field of the generated type set.
function metric(overrides: Partial<ReportMetric> = {}): ReportMetric {
  return {
    plugin: "web-vitals",
    metric: "uptime",
    uptime_pct: 99.5,
    measured_secs: 2_246_400,
    down_secs: 600,
    incidents: 2,
    down_incidents: 1,
    mttr_secs: 300,
    longest_secs: 420,
    ...overrides,
  };
}

/// A target report, every field of the generated type set.
function target(name: string, overrides: Partial<ReportTarget> = {}): ReportTarget {
  return {
    name,
    uptime_pct: 99.5,
    measured_secs: 2_246_400,
    down_secs: 600,
    incidents: 2,
    down_incidents: 1,
    mttr_secs: 300,
    longest_secs: 420,
    metrics: [metric()],
    ...overrides,
  };
}

const SEPTEMBER = monthOptions(NOW, 1, "en-GB")[0];

function report(targets: ReportTarget[]): ReportResponse {
  return { from: "2026-09-01T00:00:00Z", to: "2026-09-26T12:00:00Z", targets };
}

/// The CSV's lines, checking it ends every line (the last included) with CRLF.
function lines(csv: string): string[] {
  expect(csv.endsWith("\r\n")).toBe(true);
  return csv.slice(0, -2).split("\r\n");
}

describe("reportCsv", () => {
  it("writes_a_header_then_each_target_and_its_metrics", () => {
    const csv = reportCsv(report([target("api"), target("shop")]), SEPTEMBER);
    const rows = lines(csv);
    expect(rows).toHaveLength(5);
    expect(rows[0]).toBe(
      "month,from,to,target,plugin,metric,uptime_pct,measured_secs,down_secs,incidents,down_incidents,mttr_secs,longest_secs",
    );
    expect(rows[1]).toBe("2026-09,2026-09-01T00:00:00Z,2026-09-26T12:00:00Z,api,,,99.5,2246400,600,2,1,300,420");
    expect(rows[2]).toBe(
      "2026-09,2026-09-01T00:00:00Z,2026-09-26T12:00:00Z,api,web-vitals,uptime,99.5,2246400,600,2,1,300,420",
    );
    expect(rows[3].split(",")[3]).toBe("shop");
    expect(rows[4].split(",").slice(3, 6)).toEqual(["shop", "web-vitals", "uptime"]);
  });

  it("a_formula_is_defused_and_quoted", () => {
    const rows = lines(reportCsv(report([target('=HYPERLINK("x")', { metrics: [] })]), SEPTEMBER));
    expect(rows[1]).toContain(`,"'=HYPERLINK(""x"")",`);
    for (const lead of ["+", "-", "@"]) {
      const row = lines(reportCsv(report([target(`${lead}cmd`, { metrics: [] })]), SEPTEMBER))[1];
      expect(row).toContain(`,'${lead}cmd,`);
    }
  });

  it("a_comma_or_line_break_in_a_name_is_quoted", () => {
    const rows = lines(reportCsv(report([target("shop, EU", { metrics: [] })]), SEPTEMBER));
    expect(rows[1]).toContain(`,"shop, EU",`);
    const broken = reportCsv(report([target("a\nb", { metrics: [] })]), SEPTEMBER);
    expect(broken).toContain(`,"a\nb",`);
  });

  it("null_is_an_empty_cell_and_numbers_are_never_prefixed", () => {
    const t = target("api", { uptime_pct: null, mttr_secs: null, longest_secs: null, down_secs: -5, metrics: [] });
    const cells = lines(reportCsv(report([t]), SEPTEMBER))[1].split(",");
    expect(cells.slice(6)).toEqual(["", "2246400", "-5", "2", "1", "", ""]);
  });
});
