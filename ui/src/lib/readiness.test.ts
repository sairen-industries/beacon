import { describe, expect, it } from "vitest";
import type { Readiness, TargetStatus } from "../api";
import { notRunningTargets, readinessNotice, STORE_CONFIRM, type NoticeLine } from "./readiness";

/// A readiness answer: everything fine, with `overrides` on top. `status`
/// follows the server's rule unless given.
function ready(overrides: Partial<Readiness> = {}): Readiness {
  const r: Readiness = {
    status: "ready",
    store: "ok",
    tasks: { running: 40, stopped: 0 },
    targets_not_running: 0,
    ...overrides,
  };
  if (overrides.status === undefined) {
    const fine = r.store === "ok" && (r.tasks === null || r.tasks.stopped === 0) && r.targets_not_running === 0;
    r.status = fine ? "ready" : "not_ready";
  }
  return r;
}

/// A target named `name` with one metric that reads unmeasured for
/// `reason`.
function t(name: string, reason: string): TargetStatus {
  return {
    metrics: [
      {
        plugin: "network",
        metric: "ping",
        state: "unknown",
        since: "2026-11-12T00:00:00Z",
        last_probe_at: null,
        last_outcome: "unmeasured",
        last_latency_ms: null,
        samples: {},
        last_reason: reason,
        beacon_fault_since: null,
        declared_samples: [],
      },
    ],
    name,
    address: `${name}.internal`,
    kind: "host",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

const DATABASE = (store: string): string =>
  `BEACON cannot write its database (${store}). Alerts are still sent, but nothing new is being recorded: ` +
  "what the dashboard shows is each check's last saved state, not what the probes see now. " +
  "This is BEACON's own problem, not any target's: check the disk and the data volume.";

const ONE_TASK =
  "1 of BEACON's probe tasks has stopped, so one check is not being watched and its last state stays on screen. " +
  "A target or settings save, or a restart of BEACON, starts it again.";

const THREE_TASKS =
  "3 of BEACON's probe tasks have stopped, so 3 checks are not being watched and their last states stay on screen. " +
  "A target or settings save, or a restart of BEACON, starts them again.";

const TWO_NAMED =
  "2 configured targets are not running: BEACON could not start their checks, so nothing is watching them. " +
  "Each one's page says why: ";

const ONE_NAMED =
  "1 configured target is not running: BEACON could not start its checks, so nothing is watching it. " +
  "Its page says why: ";

/// A line with no links.
function plain(text: string): NoticeLine {
  return { text, links: [], after: "" };
}

const SHOP = t("shop", "not running: ping count 500 is above 100");
const API = t("api", "BEACON could not resolve DNS");
const BLOG = t("blog", "not running: exporter url must start with http:// or https://");

/// Every case below, for the guard on wording: the answer, the status
/// list, and the store's non-ok answers in a row.
const CASES: [Readiness | null, TargetStatus[] | null, number][] = [
  [null, null, 0],
  [ready(), [SHOP], 0],
  [ready({ store: "write failed" }), [], 3],
  [ready({ store: "read failed" }), [], 3],
  [ready({ store: "timed out" }), [], 4],
  [ready({ tasks: { running: 39, stopped: 1 } }), [], 0],
  [ready({ tasks: { running: 37, stopped: 3 } }), [], 0],
  [ready({ tasks: null }), [], 0],
  [ready({ targets_not_running: 2 }), [SHOP, API, BLOG], 0],
  [ready({ targets_not_running: 1 }), [SHOP], 0],
  [ready({ targets_not_running: 1 }), [API], 0],
  [ready({ targets_not_running: 2 }), null, 0],
  [ready({ store: "write failed", tasks: { running: 1, stopped: 1 }, targets_not_running: 1 }), [SHOP], 3],
  [ready({ store: "write failed", tasks: { running: 1, stopped: 1 } }), [], 1],
  [{ status: "not_ready", store: "ok", tasks: null, targets_not_running: 0 }, [], 0],
];

describe("readinessNotice", () => {
  it("nothing_to_say_before_an_answer_or_when_ready", () => {
    expect(readinessNotice(null, null, 0)).toBeNull();
    expect(readinessNotice(null, [SHOP], 0)).toBeNull();
    expect(readinessNotice(ready(), [SHOP, API], 0)).toBeNull();
  });

  it("a_database_that_cannot_be_written_says_alerts_still_go_and_the_page_shows_saved_state", () => {
    expect(readinessNotice(ready({ store: "write failed" }), [], 3)).toEqual([plain(DATABASE("write failed"))]);
  });

  it("the_database_paragraph_waits_for_three_non_ok_answers_in_a_row", () => {
    // BEACON's own watch (crates/core/src/store/watch.rs) waits for three
    // failed checks in a row, so a slow prune or one busy write is not
    // announced; the dashboard waits for the same.
    expect(readinessNotice(ready({ store: "write failed" }), [], 1)).toBeNull();
    expect(readinessNotice(ready({ store: "write failed" }), [], 2)).toBeNull();
    expect(readinessNotice(ready({ store: "write failed" }), [], 3)).toEqual([plain(DATABASE("write failed"))]);
    expect(readinessNotice(ready({ store: "timed out" }), [], 7)).toEqual([plain(DATABASE("timed out"))]);
    expect(STORE_CONFIRM).toBe(3);
  });

  it("an_unannounced_store_failure_holds_back_nothing_else", () => {
    // The other troubles are not flappy: they show at once.
    expect(readinessNotice(ready({ store: "write failed", tasks: { running: 1, stopped: 1 } }), [], 1)).toEqual([
      plain(ONE_TASK),
    ]);
    expect(readinessNotice(ready({ store: "write failed", targets_not_running: 1 }), [SHOP], 2)).toEqual([
      { text: ONE_NAMED, links: [{ name: "shop", href: "#/targets/shop" }], after: "." },
    ]);
  });

  it("each_store_failure_names_itself", () => {
    expect(readinessNotice(ready({ store: "read failed" }), [], 3)).toEqual([plain(DATABASE("read failed"))]);
    expect(readinessNotice(ready({ store: "timed out" }), [], 3)).toEqual([plain(DATABASE("timed out"))]);
  });

  it("stopped_tasks_are_counted_in_words", () => {
    expect(readinessNotice(ready({ tasks: { running: 39, stopped: 1 } }), [], 0)).toEqual([plain(ONE_TASK)]);
    expect(readinessNotice(ready({ tasks: { running: 37, stopped: 3 } }), [], 0)).toEqual([plain(THREE_TASKS)]);
  });

  it("tasks_unknown_during_a_reload_say_nothing", () => {
    expect(readinessNotice(ready({ tasks: null }), [SHOP], 0)).toBeNull();
  });

  it("targets_not_running_are_counted_and_linked", () => {
    expect(readinessNotice(ready({ targets_not_running: 2 }), [SHOP, API, BLOG], 0)).toEqual([
      {
        text: TWO_NAMED,
        links: [
          { name: "shop", href: "#/targets/shop" },
          { name: "blog", href: "#/targets/blog" },
        ],
        after: ".",
      },
    ]);
    expect(readinessNotice(ready({ targets_not_running: 1 }), [SHOP], 0)).toEqual([
      { text: ONE_NAMED, links: [{ name: "shop", href: "#/targets/shop" }], after: "." },
    ]);
  });

  it("a_count_with_no_named_target_points_to_the_log", () => {
    expect(readinessNotice(ready({ targets_not_running: 1 }), [API], 0)).toEqual([
      plain(
        "1 configured target is not running: BEACON could not start its checks, so nothing is watching it. " +
          "BEACON's log names it and says why.",
      ),
    ]);
    expect(readinessNotice(ready({ targets_not_running: 2 }), null, 0)).toEqual([
      plain(
        "2 configured targets are not running: BEACON could not start their checks, so nothing is watching them. " +
          "BEACON's log names them and says why.",
      ),
    ]);
  });

  it("the_troubles_come_in_order", () => {
    const lines = readinessNotice(
      ready({ store: "write failed", tasks: { running: 1, stopped: 1 }, targets_not_running: 1 }),
      [SHOP],
      3,
    );
    expect(lines?.map((l) => l.text)).toEqual([DATABASE("write failed"), ONE_TASK, ONE_NAMED]);
  });

  it("not_ready_with_no_known_cause_still_says_so", () => {
    expect(readinessNotice({ status: "not_ready", store: "ok", tasks: null, targets_not_running: 0 }, [], 0)).toEqual([
      plain("BEACON reports that it is not ready. Its log says why."),
    ]);
  });

  it("nothing_in_the_notice_reads_as_a_target_down", () => {
    for (const [r, targets, storeFailures] of CASES) {
      for (const line of readinessNotice(r, targets, storeFailures) ?? []) {
        expect(line.text).not.toMatch(/\bdown\b/i);
        expect(line.after).not.toMatch(/\bdown\b/i);
      }
    }
  });
});

describe("notRunningTargets", () => {
  it("names_the_targets_whose_metrics_read_not_running_in_list_order", () => {
    expect(notRunningTargets([SHOP, API, BLOG])).toEqual(["shop", "blog"]);
    expect(notRunningTargets([API])).toEqual([]);
  });
});
