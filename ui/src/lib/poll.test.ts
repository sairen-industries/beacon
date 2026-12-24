import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Readiness, TargetStatus } from "../api";
import { createPoller, type PollState } from "./poll";

/// A full `TargetStatus` named `name`, every field of the generated type set.
function t(name: string): TargetStatus {
  return {
    metrics: [],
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

/// A listener that records every state it is handed.
function recorder(): { states: PollState[]; listener: (s: PollState) => void } {
  const states: PollState[] = [];
  return { states, listener: (s) => states.push(s) };
}

/// Let a tick's fetch settle and its listeners run, without moving the clock.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("createPoller", () => {
  it("runs the first tick at start() and every 5 s after", async () => {
    const fetch = vi.fn().mockResolvedValue([t("a")]);
    const poller = createPoller(fetch);
    await vi.advanceTimersByTimeAsync(20_000);
    expect(fetch).toHaveBeenCalledTimes(0);

    poller.start();
    expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(4_999);
    expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(fetch).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(fetch).toHaveBeenCalledTimes(3);
    poller.stop();
  });

  it("start() is idempotent", async () => {
    const fetch = vi.fn().mockResolvedValue([t("a")]);
    const poller = createPoller(fetch);
    poller.start();
    poller.start();
    await flush();
    poller.start();
    expect(fetch).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(fetch).toHaveBeenCalledTimes(2);
    poller.stop();
  });

  it("stop() stops ticking and start() resumes", async () => {
    const fetch = vi.fn().mockResolvedValue([t("a")]);
    const poller = createPoller(fetch);
    poller.start();
    await flush();
    poller.stop();
    await vi.advanceTimersByTimeAsync(20_000);
    expect(fetch).toHaveBeenCalledTimes(1);

    poller.start();
    expect(fetch).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(fetch).toHaveBeenCalledTimes(3);
    poller.stop();
  });

  it("hands every subscriber each state", async () => {
    const fetch = vi.fn().mockResolvedValueOnce([t("a")]).mockResolvedValue([t("a"), t("b")]);
    const poller = createPoller(fetch);
    const one = recorder();
    const two = recorder();
    poller.subscribe(one.listener);
    poller.subscribe(two.listener);

    poller.start();
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    poller.stop();

    for (const r of [one, two]) {
      expect(r.states.map((s) => s.targets?.map((x) => x.name))).toEqual([["a"], ["a", "b"]]);
      expect(r.states.every((s) => !s.stale && s.error === null && s.lastOk instanceof Date)).toBe(true);
    }
  });

  it("hands a late subscriber the current state at once", async () => {
    const fetch = vi.fn().mockResolvedValue([t("a")]);
    const poller = createPoller(fetch);

    const early = recorder();
    poller.subscribe(early.listener);
    expect(early.states).toEqual([]);

    poller.start();
    await flush();
    poller.stop();

    const late = recorder();
    poller.subscribe(late.listener);
    expect(late.states).toHaveLength(1);
    expect(late.states[0]).toEqual(early.states[0]);
    expect(late.states[0].targets?.map((x) => x.name)).toEqual(["a"]);
  });

  it("keeps the last good list on a failure, marks it stale, and clears that on the next success", async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce([t("a")])
      .mockRejectedValueOnce(new Error("HTTP 502"))
      .mockResolvedValue([t("b")]);
    const poller = createPoller(fetch);
    const r = recorder();
    poller.subscribe(r.listener);

    poller.start();
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    await vi.advanceTimersByTimeAsync(5_000);
    poller.stop();

    expect(r.states).toHaveLength(3);
    const [ok, failed, recovered] = r.states;
    expect(ok).toMatchObject({ stale: false, error: null });
    expect(failed.targets?.map((x) => x.name)).toEqual(["a"]);
    expect(failed).toMatchObject({ stale: true, error: "HTTP 502" });
    expect(failed.lastOk).toEqual(ok.lastOk);
    expect(recovered.targets?.map((x) => x.name)).toEqual(["b"]);
    expect(recovered).toMatchObject({ stale: false, error: null });
    expect(recovered.lastOk?.getTime()).toBeGreaterThan(ok.lastOk?.getTime() ?? Infinity);
  });

  it("reports a failure before any success as stale with no list, never an empty one", async () => {
    const fetch = vi.fn().mockRejectedValue(new Error("connection refused"));
    const poller = createPoller(fetch);
    const r = recorder();
    poller.subscribe(r.listener);

    poller.start();
    await flush();
    poller.stop();

    expect(r.states).toEqual([
      { targets: null, stale: true, error: "connection refused", lastOk: null, ready: null, storeFailures: 0 },
    ]);
  });

  it("never runs a second fetch while a slow tick is in flight", async () => {
    let inFlight = 0;
    let most = 0;
    let calls = 0;
    let release: (v: TargetStatus[]) => void = () => {};
    const fetch = vi.fn(() => {
      calls += 1;
      inFlight += 1;
      most = Math.max(most, inFlight);
      const done = (v: TargetStatus[]) => {
        inFlight -= 1;
        return v;
      };
      if (calls === 1) {
        return new Promise<TargetStatus[]>((resolve) => {
          release = resolve;
        }).then(done);
      }
      return Promise.resolve([t("a")]).then(done);
    });
    const poller = createPoller(fetch);
    const r = recorder();
    poller.subscribe(r.listener);

    poller.start();
    await vi.advanceTimersByTimeAsync(12_000);
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(r.states).toEqual([]);

    release([t("slow")]);
    await flush();
    expect(r.states.map((s) => s.targets?.[0]?.name)).toEqual(["slow"]);

    await vi.advanceTimersByTimeAsync(3_000);
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(most).toBe(1);
    poller.stop();
  });

  it("stops delivering to a listener once it unsubscribes", async () => {
    const fetch = vi.fn().mockResolvedValue([t("a")]);
    const poller = createPoller(fetch);
    const gone = recorder();
    const kept = recorder();
    const unsubscribe = poller.subscribe(gone.listener);
    poller.subscribe(kept.listener);

    poller.start();
    await flush();
    unsubscribe();
    await vi.advanceTimersByTimeAsync(10_000);
    poller.stop();

    expect(gone.states).toHaveLength(1);
    expect(kept.states).toHaveLength(3);
  });

  it("a subscriber that throws never starves the ones after it", async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce([t("a")])
      .mockRejectedValueOnce(new Error("HTTP 502"))
      .mockResolvedValue([t("b")]);
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    const poller = createPoller(fetch);
    let thrown = 0;
    poller.subscribe(() => {
      thrown += 1;
      throw new Error("render bug");
    });
    const after = recorder();
    poller.subscribe(after.listener);

    poller.start();
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    await vi.advanceTimersByTimeAsync(5_000);
    poller.stop();

    // The later subscriber sees every tick, the stale one included.
    expect(thrown).toBe(3);
    expect(after.states.map((s) => [s.targets?.map((x) => x.name), s.stale])).toEqual([
      [["a"], false],
      [["a"], true],
      [["b"], false],
    ]);
    // Each fault is logged, not swallowed.
    expect(logged).toHaveBeenCalledTimes(3);
    logged.mockRestore();
  });

  it("a_401_stops_the_poll_and_reports_once", async () => {
    const fetch = vi.fn().mockResolvedValueOnce([t("a")]).mockResolvedValueOnce(null).mockResolvedValue([t("a")]);
    const poller = createPoller(fetch);
    const r = recorder();
    poller.subscribe(r.listener);

    poller.start();
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(fetch).toHaveBeenCalledTimes(2);

    // The token prompt has taken over: no more ticks, and nothing reported.
    await vi.advanceTimersByTimeAsync(30_000);
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(r.states).toHaveLength(1);
    expect(r.states[0]).toMatchObject({ stale: false, error: null });

    // A token was entered: start() resumes ticking.
    poller.start();
    await flush();
    expect(fetch).toHaveBeenCalledTimes(3);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(fetch).toHaveBeenCalledTimes(4);
    expect(r.states).toHaveLength(3);
    expect(r.states.every((s) => !s.stale)).toBe(true);
    poller.stop();
  });
});

/// A readiness answer whose store reads `store`.
function readiness(store: string): Readiness {
  return { status: store === "ok" ? "ready" : "not_ready", store, tasks: { running: 2, stopped: 0 }, targets_not_running: 0 };
}

describe("readiness in the poll", () => {
  it("readiness_is_read_at_once_then_every_third_tick", async () => {
    // Each read writes a heartbeat row, and every open tab polls: the
    // first tick reads it at once, then every third (15 s).
    const fetch = vi.fn().mockResolvedValue([t("a")]);
    const fetchReady = vi.fn().mockResolvedValue(readiness("write failed"));
    const poller = createPoller(fetch, 5000, fetchReady);
    const r = recorder();
    poller.subscribe(r.listener);

    poller.start();
    await flush();
    expect(fetchReady).toHaveBeenCalledTimes(1);
    expect(r.states.at(-1)?.ready).toEqual(readiness("write failed"));
    await vi.advanceTimersByTimeAsync(10_000);
    expect(fetchReady).toHaveBeenCalledTimes(1);
    expect(r.states.at(-1)?.ready).toEqual(readiness("write failed"));
    await vi.advanceTimersByTimeAsync(5_000);
    expect(fetchReady).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(15_000);
    poller.stop();
    expect(fetchReady).toHaveBeenCalledTimes(3);
    expect(fetch).toHaveBeenCalledTimes(7);
  });

  it("a_failed_readiness_read_keeps_the_last_answer_and_adds_no_error", async () => {
    const fetch = vi.fn().mockResolvedValue([t("a")]);
    const fetchReady = vi
      .fn()
      .mockResolvedValueOnce(readiness("write failed"))
      .mockRejectedValue(new Error("no answer within 15 s"));
    const poller = createPoller(fetch, 5000, fetchReady);
    const r = recorder();
    poller.subscribe(r.listener);

    poller.start();
    await flush();
    await vi.advanceTimersByTimeAsync(15_000);
    poller.stop();

    expect(fetchReady).toHaveBeenCalledTimes(2);
    expect(r.states).toHaveLength(4);
    expect(r.states[3]).toMatchObject({ stale: false, error: null, ready: readiness("write failed") });
  });

  it("a_failed_tick_keeps_the_readiness_answer", async () => {
    const fetch = vi.fn().mockResolvedValueOnce([t("a")]).mockRejectedValue(new Error("HTTP 502"));
    const fetchReady = vi.fn().mockResolvedValueOnce(readiness("ok")).mockResolvedValue(readiness("timed out"));
    const poller = createPoller(fetch, 5000, fetchReady);
    const r = recorder();
    poller.subscribe(r.listener);

    poller.start();
    await flush();
    await vi.advanceTimersByTimeAsync(15_000);
    poller.stop();

    expect(r.states[0].ready).toEqual(readiness("ok"));
    expect(r.states[1]).toMatchObject({ stale: true, error: "HTTP 502", ready: readiness("ok") });
    expect(r.states[3]).toMatchObject({ stale: true, error: "HTTP 502", ready: readiness("timed out") });
  });

  it("store_failures_count_answers_in_a_row_and_one_ok_answer_ends_the_run", async () => {
    // BEACON's own watch waits for three failed checks in a row; the
    // dashboard counts its answers the same way. A failed read is no
    // answer: it neither adds to the run nor ends it.
    const fetch = vi.fn().mockResolvedValue([t("a")]);
    const fetchReady = vi
      .fn()
      .mockResolvedValueOnce(readiness("ok"))
      .mockResolvedValueOnce(readiness("write failed"))
      .mockResolvedValueOnce(readiness("write failed"))
      .mockRejectedValueOnce(new Error("no answer within 15 s"))
      .mockResolvedValueOnce(readiness("timed out"))
      .mockResolvedValueOnce(readiness("ok"))
      .mockResolvedValue(readiness("write failed"));
    const poller = createPoller(fetch, 5000, fetchReady);
    const r = recorder();
    poller.subscribe(r.listener);

    poller.start();
    await flush();
    const runs = [r.states.at(-1)?.storeFailures];
    for (let i = 0; i < 6; i++) {
      await vi.advanceTimersByTimeAsync(15_000);
      runs.push(r.states.at(-1)?.storeFailures);
    }
    poller.stop();
    expect(fetchReady).toHaveBeenCalledTimes(7);
    expect(runs).toEqual([0, 1, 2, 2, 3, 0, 1]);
  });

  it("a_failed_tick_keeps_the_store_failure_run", async () => {
    const fetch = vi.fn().mockResolvedValueOnce([t("a")]).mockRejectedValue(new Error("HTTP 502"));
    const fetchReady = vi.fn().mockResolvedValue(readiness("write failed"));
    const poller = createPoller(fetch, 5000, fetchReady);
    const r = recorder();
    poller.subscribe(r.listener);

    poller.start();
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(r.states.at(-1)).toMatchObject({ stale: true, storeFailures: 1 });
    await vi.advanceTimersByTimeAsync(10_000);
    poller.stop();
    expect(r.states.at(-1)).toMatchObject({ stale: true, storeFailures: 2 });
  });

  it("a_token_prompt_stops_the_poll_and_its_readiness_reads", async () => {
    const fetch = vi.fn().mockResolvedValue(null);
    const fetchReady = vi.fn().mockResolvedValue(readiness("ok"));
    const poller = createPoller(fetch, 5000, fetchReady);
    const r = recorder();
    poller.subscribe(r.listener);

    poller.start();
    await flush();
    await vi.advanceTimersByTimeAsync(15_000);
    expect(r.states).toEqual([]);
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(fetchReady).toHaveBeenCalledTimes(1);
  });
});
