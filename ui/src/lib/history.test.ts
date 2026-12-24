import { describe, expect, it } from "vitest";
import type { HistoryEntry, SampleView } from "../api";
import { foldHistory, hasMore, mergeNewer, mergeOlder, olderCursor, PAGE, rekeyOpen, runSpan, samplesText } from "./history";

const row = (at: string, outcome = "up", latency: number | null = 100) =>
  ({ at, outcome, status: 200, reason: null, latency_ms: latency, samples: {} });

describe("olderCursor", () => {
  it("is null with no rows, else one second after the oldest row", () => {
    expect(olderCursor([])).toBeNull();
    const c = olderCursor([row("2026-09-24T10:00:05Z"), row("2026-09-24T10:00:02Z")]);
    expect(Date.parse(c!)).toBe(Date.parse("2026-09-24T10:00:03Z"));
  });
});

describe("mergeOlder", () => {
  it("keeps same-second rows the previous page did not hold, and drops repeats", () => {
    const held = [row("2026-09-24T10:00:05Z"), row("2026-09-24T10:00:02Z", "up", 100)];
    // The next page re-includes second :02 (cursor :03): one repeat, one new row in that second, one older row.
    const page = [row("2026-09-24T10:00:02Z", "up", 100), row("2026-09-24T10:00:02Z", "down", null), row("2026-09-24T10:00:01Z")];
    const { rows, added } = mergeOlder(held, page);
    expect(added).toBe(2);
    expect(rows.map((r) => `${r.at} ${r.outcome}`)).toEqual([
      "2026-09-24T10:00:05Z up",
      "2026-09-24T10:00:02Z up",
      "2026-09-24T10:00:02Z down",
      "2026-09-24T10:00:01Z up",
    ]);
  });
});

describe("mergeOlder with identical probes", () => {
  it("keeps a same-second copy the previous page did not hold", () => {
    // Two unmeasured probes in one second are equal on every field; the
    // first page held one of them, and the next page brings both.
    const held = [row("2026-09-24T10:00:05Z"), row("2026-09-24T10:00:02Z", "unmeasured", null)];
    const page = [
      row("2026-09-24T10:00:02Z", "unmeasured", null),
      row("2026-09-24T10:00:02Z", "unmeasured", null),
      row("2026-09-24T10:00:01Z"),
    ];
    const { rows, added } = mergeOlder(held, page);
    expect(added).toBe(2);
    expect(rows.map((r) => `${r.at} ${r.outcome}`)).toEqual([
      "2026-09-24T10:00:05Z up",
      "2026-09-24T10:00:02Z unmeasured",
      "2026-09-24T10:00:02Z unmeasured",
      "2026-09-24T10:00:01Z up",
    ]);
  });
});

describe("hasMore", () => {
  it("is true only for a full page", () => {
    expect(hasMore(PAGE)).toBe(true);
    expect(hasMore(PAGE - 1)).toBe(false);
  });
});

/// Host memory's declarations, as `/api/status` carries them.
const MEMORY: SampleView[] = [
  { name: "used_pct", unit: "percent", label: "Memory used" },
  { name: "available_bytes", unit: "bytes", label: "Memory available" },
];

/// A host memory row at `at`, up, with `samples` and `reason`.
function memoryRow(
  at: string,
  samples: Record<string, number> = { used_pct: 54, available_bytes: 1288490188.8 },
  reason: string | null = null,
  latency: number | null = 3,
): HistoryEntry {
  return { at, outcome: "up", status: null, reason, latency_ms: latency, samples };
}

describe("samplesText", () => {
  it("samples_read_label_and_unit_in_declared_order", () => {
    // Stored key order is not declared order: available_bytes first.
    expect(samplesText({ available_bytes: 1288490188.8, used_pct: 54 }, MEMORY)).toBe(
      "Memory used 54% · Memory available 1.2 GiB",
    );
  });

  it("undeclared_samples_still_show_after_declared_ones", () => {
    // A row stored before the metric stopped declaring `swap_pct` and
    // `cached_bytes`: they follow the declared ones, by raw name.
    expect(samplesText({ swap_pct: 2.25, used_pct: 54, cached_bytes: 1024 }, MEMORY)).toBe(
      "Memory used 54% · cached_bytes 1024 · swap_pct 2.3",
    );
    // A row with only undeclared samples, and one with none at all.
    expect(samplesText({ swap_pct: 2 }, MEMORY)).toBe("swap_pct 2");
    expect(samplesText({}, MEMORY)).toBe("-");
    expect(samplesText({ used_pct: 54 }, [])).toBe("used_pct 54");
  });
});

describe("foldHistory", () => {
  it("identical_rows_fold_into_one_run", () => {
    const rows = [
      memoryRow("2026-09-24T10:00:30Z", { used_pct: 60, available_bytes: 1073741824 }),
      memoryRow("2026-09-24T10:00:20Z"),
      memoryRow("2026-09-24T10:00:10Z"),
      memoryRow("2026-09-24T10:00:00Z"),
    ];
    const runs = foldHistory(rows, MEMORY);
    expect(runs.map((r) => r.rows.length)).toEqual([1, 3]);
    expect(runs[1].rows).toEqual(rows.slice(1));
    expect(new Set(runs.map((r) => r.key)).size).toBe(2);

    // A run's key is its newest row's: an older identical row joining it
    // at its oldest end (a "Load older") keeps the key.
    const longer = foldHistory([...rows, memoryRow("2026-09-24T09:59:50Z")], MEMORY);
    expect(longer.map((r) => r.rows.length)).toEqual([1, 4]);
    expect(longer[1].key).toBe(runs[1].key);
  });

  it("rows_differing_only_in_reason_never_fold", () => {
    const rows = [
      memoryRow("2026-09-24T10:00:30Z", undefined, "swap in use"),
      memoryRow("2026-09-24T10:00:20Z", undefined, "swap in use"),
      memoryRow("2026-09-24T10:00:10Z"),
      memoryRow("2026-09-24T10:00:00Z"),
    ];
    expect(foldHistory(rows, MEMORY).map((r) => r.rows.length)).toEqual([2, 2]);
  });

  it("rows differing only in status or outcome never fold", () => {
    const rows = [
      { ...memoryRow("2026-09-24T10:00:30Z"), status: 200 },
      { ...memoryRow("2026-09-24T10:00:20Z"), status: 200 },
      { ...memoryRow("2026-09-24T10:00:10Z"), status: 503 },
      { ...memoryRow("2026-09-24T10:00:00Z"), status: 503, outcome: "degraded" },
    ];
    expect(foldHistory(rows, MEMORY).map((r) => r.rows.length)).toEqual([2, 1, 1]);
  });

  it("a_one_ms_change_breaks_the_run", () => {
    const rows = [
      memoryRow("2026-09-24T10:00:30Z", undefined, null, 101),
      memoryRow("2026-09-24T10:00:20Z", undefined, null, 101),
      memoryRow("2026-09-24T10:00:10Z", undefined, null, 100),
      memoryRow("2026-09-24T10:00:00Z", undefined, null, 100),
    ];
    expect(foldHistory(rows, MEMORY).map((r) => r.rows.length)).toEqual([2, 2]);
  });

  it("every_row_is_in_exactly_one_run", () => {
    const a = memoryRow("2026-09-24T10:00:00Z");
    const b = memoryRow("2026-09-24T10:00:00Z", { used_pct: 61 });
    const rows = [a, a, b, a, b, b, b, a].map((r, i) => ({ ...r, at: `2026-09-24T10:00:${String(59 - i).padStart(2, "0")}Z` }));
    const runs = foldHistory(rows, MEMORY);
    expect(runs.flatMap((r) => r.rows)).toEqual(rows);
    expect(runs.map((r) => r.rows.length)).toEqual([2, 1, 1, 3, 1]);
    expect(foldHistory([], MEMORY)).toEqual([]);
  });
});

/// A probe at second `n` of 10:00 with `outcome`, `status`, `reason`, a
/// latency and `samples`.
function probe(
  n: number,
  outcome: string,
  rest: Partial<HistoryEntry> = {},
): HistoryEntry {
  return {
    at: `2026-09-24T10:00:${String(59 - n).padStart(2, "0")}Z`,
    outcome,
    status: null,
    reason: null,
    latency_ms: null,
    samples: {},
    ...rest,
  };
}

const NO_ROUTE = "could not connect: No route to host (os error 113)";

describe("foldHistory, failures", () => {
  it("folds down rows that differ only in latency", () => {
    const rows = [3107, 3104, 3110].map((ms, i) => probe(i, "down", { reason: NO_ROUTE, latency_ms: ms }));
    expect(foldHistory(rows, MEMORY).map((r) => r.rows.length)).toEqual([3]);
  });

  it("folds unmeasured and skipped rows that differ only in latency or samples", () => {
    for (const outcome of ["unmeasured", "skipped"]) {
      const rows = [
        probe(0, outcome, { reason: "r", latency_ms: 5, samples: { used_pct: 1 } }),
        probe(1, outcome, { reason: "r", latency_ms: 9, samples: { used_pct: 2 } }),
        probe(2, outcome, { reason: "r", latency_ms: null, samples: {} }),
      ];
      expect(foldHistory(rows, MEMORY).map((r) => r.rows.length), outcome).toEqual([3]);
    }
  });

  it("a change of reason starts a new row", () => {
    const rows = [
      probe(0, "down", { reason: NO_ROUTE }),
      probe(1, "down", { reason: NO_ROUTE }),
      probe(2, "down", { reason: "connection refused" }),
    ];
    expect(foldHistory(rows, MEMORY).map((r) => r.rows.length)).toEqual([2, 1]);
  });

  it("a change of outcome starts a new row", () => {
    const rows = [
      probe(0, "down", { reason: "x" }),
      probe(1, "down", { reason: "x" }),
      probe(2, "unmeasured", { reason: "x" }),
      probe(3, "down", { reason: "x" }),
    ];
    expect(foldHistory(rows, MEMORY).map((r) => r.rows.length)).toEqual([2, 1, 1]);
  });

  it("a change of status starts a new row", () => {
    const rows = [
      probe(0, "down", { status: 502 }),
      probe(1, "down", { status: 503 }),
      probe(2, "down", { status: 0 }),
      probe(3, "down", { status: null }),
    ];
    expect(foldHistory(rows, MEMORY).map((r) => r.rows.length)).toEqual([1, 1, 1, 1]);
  });

  it("a healthy run with differing latency folds as today", () => {
    const up = (n: number, ms: number) => probe(n, "up", { status: 200, latency_ms: ms });
    expect(foldHistory([up(0, 172), up(1, 168)], MEMORY).map((r) => r.rows.length)).toEqual([1, 1]);
    expect(foldHistory([up(0, 172), up(1, 172), up(2, 168)], MEMORY).map((r) => r.rows.length)).toEqual([2, 1]);
    const slow = (n: number, ms: number) => probe(n, "degraded", { status: 200, latency_ms: ms, reason: "slow" });
    expect(foldHistory([slow(0, 900), slow(1, 901)], MEMORY).map((r) => r.rows.length)).toEqual([1, 1]);
  });
});

describe("mergeNewer", () => {
  it("puts the new rows first and drops the ones already held", () => {
    const [r1, r2, r3, r4, r5] = [1, 2, 3, 4, 5].map((n) => row(`2026-09-24T10:00:0${n}Z`));
    const merged = mergeNewer([r3, r2, r1], [r5, r4, r3, r2]);
    expect(merged.rows).toEqual([r5, r4, r3, r2, r1]);
    expect(merged.overlap).toBe(true);
  });

  it("counts equal rows, so two identical probes stay two", () => {
    const a = row("2026-09-24T10:00:01Z");
    const b = row("2026-09-24T10:00:02Z");
    expect(mergeNewer([a, a], [b, a, a]).rows).toEqual([b, a, a]);
    expect(mergeNewer([a, a], [a, a, a]).rows).toEqual([a, a, a]);
  });

  it("reports no overlap when a full page shares no row with what is held", () => {
    const held = [row("2026-09-24T09:00:01Z"), row("2026-09-24T09:00:00Z")];
    const page = Array.from({ length: PAGE }, (_, i) => row(`2026-09-24T10:${String(i % 60).padStart(2, "0")}:00Z`, "up", i));
    expect(mergeNewer(held, page).overlap).toBe(false);
  });

  it("counts nothing held as an overlap", () => {
    const page = [row("2026-09-24T10:00:01Z")];
    expect(mergeNewer([], page)).toEqual({ rows: page, overlap: true });
  });
});

describe("rekeyOpen", () => {
  it("keeps an open run open after a newer row joins it", () => {
    const rows = [30, 20, 10].map((n) => memoryRow(`2026-09-24T10:00:${n}Z`));
    const before = foldHistory(rows, MEMORY);
    expect(before).toHaveLength(1);
    const grown = [memoryRow("2026-09-24T10:00:40Z"), ...rows];
    const after = foldHistory(grown, MEMORY);
    expect(after[0].key).not.toBe(before[0].key);
    expect(rekeyOpen(new Set([before[0].key]), before, after)).toEqual(new Set([after[0].key]));
  });

  it("leaves a closed run closed and drops a key that is no longer a run", () => {
    const rows = [
      memoryRow("2026-09-24T10:00:30Z"),
      memoryRow("2026-09-24T10:00:20Z"),
      memoryRow("2026-09-24T10:00:10Z", { used_pct: 80 }),
      memoryRow("2026-09-24T10:00:00Z", { used_pct: 80 }),
    ];
    const before = foldHistory(rows, MEMORY);
    const after = foldHistory([memoryRow("2026-09-24T10:00:40Z", { used_pct: 99 }), ...rows], MEMORY);
    const open = rekeyOpen(new Set([before[1].key]), before, after);
    expect(open).toEqual(new Set([after[2].key]));
    expect(rekeyOpen(new Set(), before, after)).toEqual(new Set());
  });
});

describe("runSpan", () => {
  const time = (iso: string) => new Date(iso).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const day = (iso: string) => new Date(iso).toLocaleDateString([], { day: "numeric", month: "short" });

  it("a run within one day shows its local times without seconds, oldest first", () => {
    // 40 s apart inside one minute: never across a local midnight.
    const run = { rows: [memoryRow("2026-09-24T10:00:50Z"), memoryRow("2026-09-24T10:00:10Z")], key: "k" };
    expect(runSpan(run)).toBe(`${time("2026-09-24T10:00:10Z")}–${time("2026-09-24T10:00:50Z")}`);
  });

  it("a_run_across_days_shows_its_dates", () => {
    // 36 hours apart: always two local dates.
    const newest = "2026-09-25T22:00:00Z";
    const oldest = "2026-09-24T10:00:00Z";
    const run = { rows: [memoryRow(newest), memoryRow(oldest)], key: "k" };
    // `now` pinned in the same year, so neither end adds a year.
    expect(runSpan(run, new Date("2026-09-28T12:00:00Z"))).toBe(`${day(oldest)} ${time(oldest)}–${day(newest)} ${time(newest)}`);
  });

  it("a_run_from_another_year_shows_that_year", () => {
    // 30 Dec 2025 12:00 UTC is 30 or 31 Dec 2025 in every zone, and 2 Jan
    // 2026 12:00 UTC is 2 or 3 Jan 2026: only the end is in `now`'s year.
    const now = new Date("2026-06-01T12:00:00Z");
    const run = { rows: [memoryRow("2026-01-02T12:00:00Z"), memoryRow("2025-12-30T12:00:00Z")], key: "k" };
    const span = runSpan(run, now);
    expect(span).toContain("2025");
    expect(span).not.toContain("2026");
  });
});
