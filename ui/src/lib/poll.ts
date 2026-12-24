// The one `/api/status` poll the whole app shares.
//
// Rationale: the sidebar and the current screen both need the status list
// every 5 s. Two polls would double the load and could disagree for a tick,
// so one poller owns the timer and hands every subscriber the same state.
// A failed tick keeps the last good list and marks it stale, never an empty
// list: "no targets" would be a false all-clear. A tick that returns `null`
// (a token prompt took over) stops the poll without reporting, so a 401
// shows one prompt, not a stale banner per subscriber, and `start()` resumes
// once a token is entered. The first tick, and every third after it (15 s),
// also reads BEACON's readiness, when asked to, beside the list: each read
// writes a heartbeat row to BEACON's database, and every open tab polls, so
// it is not read every 5 s. The last answer is kept across a failed
// readiness read and a failed tick, since dropping it would make BEACON's
// trouble vanish while it is unreachable, which would read as fixed; and
// the answers in a row whose store was not ok are counted, so the notice
// can wait as BEACON's own watch does (lib/readiness.ts).
// Pure of the DOM, with fake-timer tests beside it.

import type { Readiness, TargetStatus } from "../api";

/// What every subscriber is handed after each tick.
export interface PollState {
  /// Last good list, or null before the first success.
  targets: TargetStatus[] | null;
  /// True after a failed tick, until the next success.
  stale: boolean;
  /// The failed tick's message; null when not stale.
  error: string | null;
  /// When the last successful tick finished.
  lastOk: Date | null;
  /// BEACON's last readiness answer, kept across a failed readiness read
  /// and a failed tick; null until one has been read.
  ready: Readiness | null;
  /// Readiness answers in a row, up to the last, whose `store` was not
  /// "ok"; 0 when the last one's was or none has come. A failed read is
  /// no answer: it neither adds to the run nor ends it.
  storeFailures: number;
}

/// The poll reads readiness on its first tick and on every this-many-th.
export const READY_EVERY = 3;

/// The shared poll.
export interface Poller {
  /// Called with the current state immediately (if any tick has finished)
  /// and after every tick. Returns an unsubscribe function.
  subscribe(listener: (s: PollState) => void): () => void;
  /// Start ticking now and every `intervalMs`. Idempotent.
  start(): void;
  /// Stop ticking; `start()` resumes.
  stop(): void;
  /// Fetch fresh status now (no-op if a tick is already in flight).
  refresh(): Promise<void>;
}

/// Run `run` once, on the first state that answers after a stale one (the
/// poll going from "Can't reach BEACON" to answering again), unless
/// `alive()` has turned false first. For a screen whose load failed while
/// BEACON did not answer: one retry on recovery, never a poll of its own.
/// Returns the cancel, which also drops the subscription.
export function onRecovery(poller: Poller, alive: () => boolean, run: () => void): () => void {
  let wasStale = false;
  let done = false;
  let unsubscribe: (() => void) | null = null;
  const cancel = (): void => {
    done = true;
    unsubscribe?.();
    unsubscribe = null;
  };
  const off = poller.subscribe((s) => {
    if (done) return;
    if (!alive()) return cancel();
    if (s.stale) {
      wasStale = true;
      return;
    }
    if (wasStale) {
      cancel();
      run();
    }
  });
  // The current state, handed at once, may already have ended it.
  if (done) off();
  else unsubscribe = off;
  return cancel;
}

/// `fetch` returns the list, `null` when a token prompt took over (the poll
/// then stops and waits for `start()`), or throws on failure.
/// `fetchReady`, when given, runs beside `fetch` on the first tick after
/// `start()` and every `READY_EVERY`th after it; its failure is swallowed
/// and keeps the last answer.
export function createPoller(
  fetch: () => Promise<TargetStatus[] | null>,
  intervalMs = 5000,
  fetchReady?: () => Promise<Readiness>,
): Poller {
  const listeners = new Set<(s: PollState) => void>();
  // Null until a tick has finished with something to report.
  let state: PollState | null = null;
  let timer: ReturnType<typeof setInterval> | null = null;
  let inFlight = false;
  /// Ticks run since `start()`, for the readiness read's cadence.
  let ticks = 0;

  function publish(next: PollState): void {
    state = next;
    // Each listener in its own try: a screen's render bug must not starve
    // the sidebar of this tick, which would freeze it on an old all-clear.
    for (const listener of [...listeners]) {
      try {
        listener(next);
      } catch (e) {
        console.error("status poll subscriber failed", e);
      }
    }
  }

  function stop(): void {
    if (timer !== null) clearInterval(timer);
    timer = null;
  }

  async function tick(): Promise<void> {
    // A tick still waiting on the API: skip, never a second concurrent fetch.
    if (inFlight) return;
    inFlight = true;
    try {
      await run();
    } finally {
      inFlight = false;
    }
  }

  async function run(): Promise<void> {
    // Beside the list, not after it: a frozen BEACON fails both within one
    // read's time limit. A failed read yields undefined and keeps the last.
    const readNow = ticks % READY_EVERY === 0;
    ticks += 1;
    const readyRead =
      fetchReady && readNow ? fetchReady().catch(() => undefined) : Promise.resolve(undefined);
    let targets: TargetStatus[] | null;
    try {
      targets = await fetch();
    } catch (e) {
      const answer = await readyRead;
      publish({
        targets: state?.targets ?? null,
        stale: true,
        error: e instanceof Error ? e.message : String(e),
        lastOk: state?.lastOk ?? null,
        ready: answer ?? state?.ready ?? null,
        storeFailures: storeRun(answer),
      });
      return;
    }
    if (targets === null) {
      // A token prompt took over: it is the one report; wait for start().
      // Its readiness answer is not wanted.
      stop();
      return;
    }
    const answer = await readyRead;
    publish({
      targets,
      stale: false,
      error: null,
      lastOk: new Date(),
      ready: answer ?? state?.ready ?? null,
      storeFailures: storeRun(answer),
    });
  }

  /// The store's non-ok answers in a row after `answer` (undefined when
  /// none came this tick).
  function storeRun(answer: Readiness | undefined): number {
    const run = state?.storeFailures ?? 0;
    if (answer === undefined) return run;
    return answer.store === "ok" ? 0 : run + 1;
  }

  return {
    subscribe(listener) {
      listeners.add(listener);
      if (state !== null) listener(state);
      return () => {
        listeners.delete(listener);
      };
    },
    start() {
      if (timer !== null) return;
      ticks = 0;
      timer = setInterval(() => void tick(), intervalMs);
      void tick();
    },
    stop,
    refresh: tick,
  };
}
