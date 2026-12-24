// @vitest-environment happy-dom
// The API client's time limits, through a stubbed global `fetch`.
//
// Rationale: a BEACON that is stopped with `kill -STOP` still accepts
// connections, so a request to it never fails on its own. These tests pin
// what the one client does about that: a read past its limit fails and is
// aborted, a write is never aborted, and the loser of each race is never
// left behind as an unhandled rejection or a timer.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  api,
  ApiError,
  READ_TIMEOUT_MS,
  setToken,
  UNANSWERED_WRITE,
  UnansweredWriteError,
  UnauthorizedError,
  WRITE_TIMEOUT_MS,
  type SilenceInput,
  type TargetInput,
} from "./api";

/// The real `setTimeout`, taken before any test fakes it: an unhandled
/// rejection is reported only once a real macrotask has run.
const realSetTimeout = globalThis.setTimeout;

/// Each call `fetch` was given.
let calls: { path: string; init: RequestInit | undefined }[];

/// Stub `fetch` with `answer`, recording every call.
function stubFetch(answer: (init: RequestInit | undefined) => Promise<Response>): void {
  vi.stubGlobal("fetch", (path: string, init?: RequestInit) => {
    calls.push({ path, init });
    return answer(init);
  });
}

/// A fetch that never answers, and rejects as a browser's does once its
/// signal is aborted.
function hang(init: RequestInit | undefined): Promise<Response> {
  return new Promise<Response>((_, reject) => {
    init?.signal?.addEventListener("abort", () => reject(new DOMException("The operation was aborted.", "AbortError")));
  });
}

/// Watch `p` without awaiting it, so a test that is red fails on its
/// assertion and not on vitest's own timeout.
function observe(p: Promise<unknown>): { outcome: unknown } {
  const seen: { outcome: unknown } = { outcome: "pending" };
  p.then(
    (v) => (seen.outcome = v),
    (e) => (seen.outcome = e),
  );
  return seen;
}

beforeEach(() => {
  calls = [];
  localStorage.clear();
  vi.useFakeTimers();
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("a read's time limit", () => {
  it("a_read_with_no_answer_fails_after_15_s_and_is_aborted", async () => {
    stubFetch(hang);
    const seen = observe(api.status());

    await vi.advanceTimersByTimeAsync(14_999);
    expect(seen.outcome).toBe("pending");

    await vi.advanceTimersByTimeAsync(1);
    expect(seen.outcome).toBeInstanceOf(ApiError);
    expect((seen.outcome as ApiError).status).toBe(0);
    expect((seen.outcome as ApiError).message).toBe("no answer within 15 s");
    expect(calls).toHaveLength(1);
    expect(calls[0].init?.signal?.aborted).toBe(true);
  });

  it("a_read_whose_body_never_arrives_fails_after_15_s", async () => {
    stubFetch(() =>
      Promise.resolve({
        ok: true,
        status: 200,
        headers: new Headers({ "content-type": "application/json" }),
        json: () => new Promise(() => {}),
      } as unknown as Response),
    );
    const seen = observe(api.status());

    await vi.advanceTimersByTimeAsync(15_000);
    expect(seen.outcome).toBeInstanceOf(ApiError);
    expect((seen.outcome as ApiError).message).toBe("no answer within 15 s");
  });

  it("a_read_aborted_by_its_limit_is_not_also_an_unhandled_rejection", async () => {
    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown): void => {
      unhandled.push(reason);
    };
    process.on("unhandledRejection", onUnhandled);
    try {
      stubFetch(hang);
      const seen = observe(api.status());
      await vi.advanceTimersByTimeAsync(15_000);
      expect((seen.outcome as ApiError).message).toBe("no answer within 15 s");
      // The fetch rejects with the abort after the limit has won the race:
      // let a real macrotask run so Node reports any rejection left alone.
      await new Promise((resolve) => realSetTimeout(resolve, 0));
      await new Promise((resolve) => realSetTimeout(resolve, 0));
      expect(unhandled).toEqual([]);
    } finally {
      process.off("unhandledRejection", onUnhandled);
    }
  });

  it("a_write_with_no_answer_is_not_aborted", async () => {
    stubFetch(hang);
    const seen = observe(api.createSilence({ target: "shop", duration: "1h" } as unknown as SilenceInput));

    await vi.advanceTimersByTimeAsync(15_000);
    expect(seen.outcome).toBe("pending");
    expect(calls).toHaveLength(1);
    expect(calls[0].init?.signal?.aborted ?? false).toBe(false);
  });

  it("an_answer_in_time_is_returned_and_leaves_no_timer", async () => {
    stubFetch(() =>
      Promise.resolve(new Response("[]", { status: 200, headers: { "content-type": "application/json" } })),
    );
    await expect(api.status()).resolves.toEqual([]);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("a_401_still_prompts_and_a_500_still_carries_its_text", async () => {
    stubFetch(() => Promise.resolve(new Response(null, { status: 401 })));
    await expect(api.status()).rejects.toBeInstanceOf(UnauthorizedError);

    stubFetch(() => Promise.resolve(new Response("database is locked", { status: 500 })));
    const err = await api.status().catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(500);
    expect((err as ApiError).message).toBe("database is locked");
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("a write's time limit", () => {
  it("a_write_with_no_answer_fails_after_60_s_and_is_not_resent", async () => {
    expect(READ_TIMEOUT_MS).toBe(15_000);
    expect(WRITE_TIMEOUT_MS).toBe(60_000);
    stubFetch(hang);
    const seen = observe(api.updateTarget("shop", { name: "shop" } as TargetInput));

    await vi.advanceTimersByTimeAsync(59_999);
    expect(seen.outcome).toBe("pending");

    await vi.advanceTimersByTimeAsync(1);
    expect(seen.outcome).toBeInstanceOf(UnansweredWriteError);
    expect(seen.outcome).toBeInstanceOf(ApiError);
    expect((seen.outcome as ApiError).status).toBe(0);
    expect((seen.outcome as ApiError).message).toBe(UNANSWERED_WRITE);
    expect((seen.outcome as ApiError).message).toContain("60 s");

    // Never aborted, never sent again, and nothing left waiting.
    await vi.advanceTimersByTimeAsync(60_000);
    expect(calls).toHaveLength(1);
    expect(calls[0].init?.signal).toBeUndefined();
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("the readiness read", () => {
  /// A response with a JSON `body` and `status`.
  const jsonAnswer = (status: number, body: string): Response =>
    new Response(body, { status, headers: { "content-type": "application/json" } });

  it("ready_reads_a_503_body_as_an_answer", async () => {
    const body = '{"status":"not_ready","store":"write failed","tasks":{"running":3,"stopped":0},"targets_not_running":0}';
    stubFetch(() => Promise.resolve(jsonAnswer(503, body)));
    await expect(api.ready()).resolves.toEqual(JSON.parse(body));

    stubFetch(() =>
      Promise.resolve(
        jsonAnswer(200, '{"status":"ready","store":"ok","tasks":null,"targets_not_running":0}'),
      ),
    );
    await expect(api.ready()).resolves.toEqual({ status: "ready", store: "ok", tasks: null, targets_not_running: 0 });
  });

  it("the_readiness_read_sends_no_token", async () => {
    // /api/ready needs none, and a request with a token is one BEACON's
    // wrong-token back-off could count.
    setToken("s3cret");
    stubFetch(() =>
      Promise.resolve(jsonAnswer(200, '{"status":"ready","store":"ok","tasks":null,"targets_not_running":0}')),
    );
    await api.ready();
    expect(calls.map((c) => c.path)).toEqual(["/api/ready"]);
    const headers = (calls[0].init?.headers ?? {}) as Record<string, string>;
    expect(Object.keys(headers).map((k) => k.toLowerCase())).not.toContain("authorization");
  });

  it("ready_throws_on_a_body_that_is_not_an_answer", async () => {
    // A proxy's own page, a 404 from something that is not BEACON, a 401,
    // and JSON of the wrong shape: each is a failed read, never an answer
    // and never the token prompt.
    stubFetch(() =>
      Promise.resolve(new Response("Service Unavailable", { status: 503, headers: { "content-type": "text/html" } })),
    );
    await expect(api.ready()).rejects.toBeInstanceOf(ApiError);
    stubFetch(() => Promise.resolve(new Response("not found", { status: 404 })));
    await expect(api.ready()).rejects.toBeInstanceOf(ApiError);
    stubFetch(() => Promise.resolve(new Response(null, { status: 401 })));
    const refused = await api.ready().catch((e: unknown) => e);
    expect(refused).toBeInstanceOf(ApiError);
    expect(refused).not.toBeInstanceOf(UnauthorizedError);
    stubFetch(() => Promise.resolve(jsonAnswer(503, '{"status":"broken","store":1}')));
    await expect(api.ready()).rejects.toBeInstanceOf(ApiError);
    stubFetch(() =>
      Promise.resolve(jsonAnswer(200, '{"status":"ready","store":"ok","tasks":{"running":"x"},"targets_not_running":0}')),
    );
    await expect(api.ready()).rejects.toBeInstanceOf(ApiError);
  });
});
