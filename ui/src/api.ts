// API client for the BEACON daemon.
//
// Rationale: the JSON shapes are generated from the Rust types the API
// serializes (./generated/api.ts, rendered by crates/core/src/api/typegen.rs
// and kept current by the generated_types_are_current test), so a renamed
// Rust field is a compile error here rather than a blank cell. Keeping one
// client module means a shape change on the Rust side has exactly one place
// to fix on this side, instead of every screen re-parsing responses itself.
//
// It is also the only module that calls `fetch`, so the time limits live
// here and the shared poll and every screen inherit them. A read (GET) that
// has no answer, body included, within READ_TIMEOUT_MS is aborted and fails
// like a network error: a BEACON stopped with `kill -STOP` still accepts
// connections, and without a limit one hung tick would hold the poll
// (lib/poll.ts skips every tick while one waits) and the page would show
// its last view as current for as long as the freeze lasts. 15 s is three
// times the longest wait BEACON's store builds in (SQLite's 5 s
// busy_timeout); every read the dashboard makes is local SQLite work, so
// past that it is stuck, not slow. A screen's reads also end when the app
// replaces the screen (`endScreenReads`), so a page that is gone leaves no
// request running; the poll's own reads belong to the app and are kept.
//
// A write (POST, PUT, DELETE) waits up to WRITE_TIMEOUT_MS, since the test
// alert goes through each channel in turn and a save waits for a reload.
// Past that the dashboard stops waiting and says the change may or may not
// have been applied (UnansweredWriteError), but the request is never
// aborted and never sent again: aborting closes the connection, and a
// handler dropped between writing beacon.toml and finishing its reload
// would leave the file and the running set apart.

import type { TargetInput } from "./generated/api";
import { PAGE } from "./lib/history";
import { retryAfterSecs, waitText } from "./lib/retry-after";

export type {
  AnalystStatus,
  AnalystStatusEntry,
  AnswerInput,
  AnswerView,
  ChangeEventView,
  DefaultsView,
  DetectedExporterPlatform,
  EmailInput,
  EmailView,
  ExporterProbeResponse,
  FieldKind,
  HistoryEntry,
  IncidentCauseView,
  IncidentView,
  MetricStatus,
  NotifierSummary,
  ReportMetric,
  ReportResponse,
  ReportTarget,
  SampleView,
  ScopeFields,
  SeriesPointView,
  SeriesResponse,
  SettingsField,
  SettingsInput,
  SettingsResponse,
  SignalEntry,
  SilenceInput,
  SilenceView,
  TargetConfig,
  TargetConfigView,
  TargetInput,
  TargetStatus,
  TargetUptime,
  TestResult,
  TimelineMetric,
  TimelineResponse,
  TimelineSegment,
  TimelineSpan,
  TimelineTarget,
  UiManifest,
  Unit,
  UptimeEntry,
  UptimeSpan,
  UptimeWindow,
  UptimeWindows,
  UrlProbeResponse,
} from "./generated/api";

import type {
  AnalystStatusEntry,
  AnswerInput,
  ExporterProbeResponse,
  HistoryEntry,
  IncidentCauseView,
  IncidentView,
  ReportResponse,
  SeriesResponse,
  SettingsInput,
  SettingsResponse,
  SignalEntry,
  SilenceInput,
  SilenceView,
  TargetConfig,
  TargetConfigView,
  TargetStatus,
  TargetUptime,
  TestResult,
  TimelineResponse,
  UiManifest,
  UptimeEntry,
  UrlProbeResponse,
} from "./generated/api";

/// Per-metric settings as the form submits them: plugin id -> metric id ->
/// {field key: value}. A UI-side name for `TargetInput.settings`, which
/// mirrors `SettingsPatch` in src/api/targets.rs. A value's JSON type
/// depends on the field's `FieldKind` (see settings-form.ts): a `duration`
/// or `text` field submits a string, `integer` a number, `bool` a boolean,
/// and `null` clears the field.
export type SettingsMap = NonNullable<TargetInput["settings"]>;

/// Thrown when a request completes but the server reports failure. Carries
/// the response body text, which for this API is a customer-readable message
/// (see src/api/errors.rs), not a stack trace to hide.
export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
    this.name = "ApiError";
  }
}

const TOKEN_KEY = "beacon.apiToken";

/// The bearer token, if the operator has entered one.
///
/// Stored in localStorage: this is a self-hosted single-operator tool and the
/// token is already in the operator's own environment and config file. It is
/// not a user credential and there is no session to steal beyond what the
/// person at this browser already controls.
export function getToken(): string | null {
  try {
    return localStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

export function setToken(token: string): void {
  try {
    localStorage.setItem(TOKEN_KEY, token);
  } catch {
    // Private browsing or storage disabled: the token lives for this page only.
  }
}

export function clearToken(): void {
  try {
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // Nothing to do.
  }
}

/// Raised when the API rejects our credentials, so callers can prompt rather
/// than reporting an outage. A bodyless 401 from `require_token` (see
/// src/api/mod.rs) is indistinguishable from a real API failure unless this
/// is checked before the generic `ApiError` path.
export class UnauthorizedError extends Error {
  constructor() {
    super("unauthorized");
    this.name = "UnauthorizedError";
  }
}

/// BEACON is refusing every token from this address for a while (a 429),
/// because too many wrong ones were sent from it. Not a verdict on the
/// stored token: the correct one is refused too. An ApiError, so a call
/// site that is not wrapped in withAuth still shows its message.
export class TooManyAttemptsError extends ApiError {
  constructor(public retryAfterSecs: number | null) {
    super(429, "Too many wrong tokens were sent from this address. " + waitText(retryAfterSecs));
    this.name = "TooManyAttemptsError";
  }
}

/// How long a read (GET) may take before it counts as failed. Three times
/// the longest wait BEACON's store builds in (SQLite's 5 s busy_timeout):
/// past that a read is stuck, not slow. See the module doc.
export const READ_TIMEOUT_MS = 15_000;

/// What GET /api/ready answers, with 200 or 503: fixed strings and counts
/// (crates/core/src/api/ready.rs `Readiness`, supervisor.rs `TaskCounts`).
/// Hand-written: the Rust type has no ts derive.
export interface Readiness {
  status: "ready" | "not_ready";
  /// "ok", "read failed", "write failed" or "timed out".
  store: string;
  /// null when a reload held the probe tasks past the 2 s budget.
  tasks: { running: number; stopped: number } | null;
  targets_not_running: number;
}

/// How long the dashboard waits for a write's answer. The slowest write is
/// the test alert, sent through each channel in turn with 10 s each; saves
/// wait for a reload. See the module doc.
export const WRITE_TIMEOUT_MS = 60_000;

/// What a write with no answer in time says, in place of "Could not …".
export const UNANSWERED_WRITE =
  "BEACON did not answer within 60 s. The change may or may not have been applied: check before trying again.";

/// The same for the test alert, which changes nothing.
export const UNANSWERED_TEST_ALERT =
  "BEACON did not answer within 60 s. The test alert may or may not have been sent: check your channels before sending another.";

/// A write (any method but GET) with no answer within WRITE_TIMEOUT_MS.
/// The request is not aborted, so BEACON is never cut off halfway through a
/// save, and the dashboard never sends it again: BEACON may have applied
/// it, or may yet. `status` is 0; `message` is UNANSWERED_WRITE.
export class UnansweredWriteError extends ApiError {
  constructor() {
    super(0, UNANSWERED_WRITE);
    this.name = "UnansweredWriteError";
  }
}

/// The reads started for the screen in the main pane, aborted together when
/// the app replaces that screen.
let screenReads = new AbortController();

/// End every read the current screen started and has not had answered:
/// the app calls this when it replaces the screen. The poll's reads, which
/// belong to the app, are not touched; writes are never aborted.
export function endScreenReads(): void {
  screenReads.abort();
  screenReads = new AbortController();
}

/// How one request is sent.
interface Sending {
  /// The app's own read (the shared poll's), which outlives every screen
  /// and so is not ended by `endScreenReads`.
  app?: boolean;
  /// False to send no token: `/api/ready` needs none, and a request that
  /// carries none can never count toward BEACON's wrong-token back-off.
  token?: boolean;
}

/// Fetch `path` with the stored token and hand the response to `read`,
/// under a time limit that covers the body as well as the headers. A GET
/// past READ_TIMEOUT_MS is aborted and fails as
/// `ApiError(0, "no answer within 15 s")`, and so does a screen's GET whose
/// screen was replaced first. Any other method past WRITE_TIMEOUT_MS fails
/// as `UnansweredWriteError` and is not aborted: it gets no signal.
async function timed<T>(
  path: string,
  init: RequestInit | undefined,
  read: (res: Response) => Promise<T>,
  sending: Sending = {},
): Promise<T> {
  const token = getToken();
  const headers: Record<string, string> = {
    "content-type": "application/json",
    ...((init?.headers as Record<string, string>) ?? {}),
  };
  if (token && sending.token !== false) headers["Authorization"] = `Bearer ${token}`;

  const isRead = (init?.method ?? "GET").toUpperCase() === "GET";
  // Only a read can be aborted: a write cut off halfway (between writing
  // beacon.toml and finishing its reload, say) would leave BEACON split.
  const controller = isRead ? new AbortController() : null;
  const scope = isRead && !sending.app ? screenReads.signal : null;
  const work = (async () =>
    read(await send(path, controller ? { ...init, headers, signal: controller.signal } : { ...init, headers })))();
  // The loser of the race below may reject later (an aborted fetch rejects
  // with the abort): it must not surface as an unhandled rejection. A
  // write's late answer is dropped: the next poll or load shows the result.
  work.catch(() => {});

  let timer: ReturnType<typeof setTimeout> | undefined;
  let onLeave: (() => void) | undefined;
  const ended = new Promise<never>((_, reject) => {
    // Reject first, then abort, so the race settles with this error and
    // not with the abort's.
    const end = (error: () => ApiError) => () => {
      reject(error());
      controller?.abort();
    };
    timer = isRead
      ? setTimeout(end(() => new ApiError(0, `no answer within ${READ_TIMEOUT_MS / 1000} s`)), READ_TIMEOUT_MS)
      : setTimeout(end(() => new UnansweredWriteError()), WRITE_TIMEOUT_MS);
    if (scope) {
      onLeave = end(() => new ApiError(0, "the page was left"));
      scope.addEventListener("abort", onLeave, { once: true });
    }
  });
  try {
    return await Promise.race([work, ended]);
  } finally {
    clearTimeout(timer);
    if (scope && onLeave) scope.removeEventListener("abort", onLeave);
  }
}

/// `fetch`, with a network-level failure (daemon down, connection refused,
/// the request aborted) wrapped as `ApiError(0, …)`: it has no response at
/// all, and callers then have one error type to handle instead of two.
async function send(path: string, init: RequestInit): Promise<Response> {
  try {
    return await fetch(path, init);
  } catch (e) {
    throw new ApiError(0, e instanceof Error ? e.message : "network error");
  }
}

/// What every call but `ready` does with BEACON's answer.
async function answer<T>(res: Response): Promise<T> {
  if (res.status === 401) {
    throw new UnauthorizedError();
  }

  // Before the generic path: a 429 is neither an outage nor a rejected
  // token, and must read as neither.
  if (res.status === 429) {
    throw new TooManyAttemptsError(retryAfterSecs(res.headers.get("retry-after")));
  }

  if (!res.ok) {
    const text = await res.text().catch(() => res.statusText);
    throw new ApiError(res.status, text || res.statusText);
  }

  if (res.status === 204) {
    return undefined as T;
  }

  const contentType = res.headers.get("content-type") ?? "";
  if (contentType.includes("json")) {
    return (await res.json()) as T;
  }
  return undefined as T;
}

/// `/api/ready`'s answer: a 200 or a 503 whose body has the shape of a
/// Readiness. Anything else (a proxy's page, another status, other JSON)
/// throws, so a notice is never built from a body that is not BEACON's.
async function readiness(res: Response): Promise<Readiness> {
  if (res.status !== 200 && res.status !== 503) {
    throw new ApiError(res.status, `/api/ready answered ${res.status}`);
  }
  const body: unknown = await res.json().catch(() => null);
  if (!isReadiness(body)) throw new ApiError(res.status, "/api/ready answered something else");
  return body;
}

function isReadiness(v: unknown): v is Readiness {
  if (typeof v !== "object" || v === null) return false;
  const r = v as Record<string, unknown>;
  const tasks = r.tasks as Record<string, unknown> | null | undefined;
  return (
    (r.status === "ready" || r.status === "not_ready") &&
    typeof r.store === "string" &&
    typeof r.targets_not_running === "number" &&
    (tasks === null ||
      (typeof tasks === "object" &&
        tasks !== undefined &&
        typeof tasks.running === "number" &&
        typeof tasks.stopped === "number"))
  );
}

function req<T>(path: string, init?: RequestInit, sending?: Sending): Promise<T> {
  return timed(path, init, (res) => answer<T>(res), sending);
}

export const api = {
  /// The status list. The app's shared poll is its only caller, so it is
  /// the app's read: leaving a screen does not end it.
  status: () => req<TargetStatus[]>("/api/status", undefined, { app: true }),
  targets: () => req<TargetConfig[]>("/api/targets"),
  /// One target as its own `[[target]]` section configures it, for the
  /// edit form: overrides not resolved against `[defaults]`, the URL
  /// redacted, and its plugin settings.
  targetConfig: (name: string) =>
    req<TargetConfigView>(`/api/targets/${encodeURIComponent(name)}/config`),
  /// One page of a metric's history, newest first: up to `PAGE` (100) rows,
  /// strictly older than `before` when given.
  history: (name: string, plugin: string, metric: string, before?: string) =>
    req<HistoryEntry[]>(
      `/api/targets/${encodeURIComponent(name)}/history` +
        `?plugin=${encodeURIComponent(plugin)}&metric=${encodeURIComponent(metric)}` +
        `&limit=${PAGE}` +
        (before === undefined ? "" : `&before=${encodeURIComponent(before)}`),
    ),
  /// One declared sample of one metric, bucketed over `range` (`24h`, `7d`
  /// or `30d`), oldest first.
  series: (name: string, plugin: string, metric: string, sample: string, range: string) =>
    req<SeriesResponse>(
      `/api/targets/${encodeURIComponent(name)}/series` +
        `?plugin=${encodeURIComponent(plugin)}&metric=${encodeURIComponent(metric)}` +
        `&sample=${encodeURIComponent(sample)}&range=${encodeURIComponent(range)}`,
    ),
  /// Uptime over 24 h, 7 d and 30 d for every target and applicable metric.
  uptime: () => req<UptimeEntry[]>("/api/uptime"),
  /// One target's time-based uptime over 24 h, 7 d and 30 d, as Reports
  /// folds it; a window's `pct` is null when nothing was measured.
  targetUptime: (name: string) =>
    req<TargetUptime>(`/api/targets/${encodeURIComponent(name)}/uptime`),
  /// Incidents and BEACON faults overlapping the last `range`, newest first.
  incidents: (range: string) =>
    req<IncidentView[]>(`/api/incidents?range=${encodeURIComponent(range)}`),
  /// Answer a clean stop's "Planned?" for its incident (and so its whole
  /// follow-up group). Returns the incident's cause as it now stands; a
  /// refusal is an `ApiError` saying why.
  answerIncident: (body: AnswerInput) =>
    req<IncidentCauseView>("/api/incidents/answer", { method: "POST", body: JSON.stringify(body) }),
  /// Every target's per-metric state segments over the last `range`.
  timeline: (range: string) =>
    req<TimelineResponse>(`/api/timeline?range=${encodeURIComponent(range)}`),
  /// Per-target and per-metric report over [from, to) (RFC 3339).
  reports: (from: string, to: string) =>
    req<ReportResponse>(
      `/api/reports?from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`,
    ),
  signals: (name: string) =>
    req<SignalEntry[]>(`/api/targets/${encodeURIComponent(name)}/signals`),
  /// Signal episodes across every target, newest first.
  recentSignals: (limit: number) => req<SignalEntry[]>(`/api/signals?limit=${limit}`),
  analysts: (name: string) =>
    req<AnalystStatusEntry[]>(`/api/targets/${encodeURIComponent(name)}/analysts`),
  settings: () => req<SettingsResponse>("/api/settings"),
  updateSettings: (body: SettingsInput) =>
    req<void>("/api/settings", { method: "PUT", body: JSON.stringify(body) }),
  addTarget: (body: TargetInput) =>
    req<void>("/api/targets", { method: "POST", body: JSON.stringify(body) }),
  updateTarget: (name: string, body: TargetInput) =>
    req<void>(`/api/targets/${encodeURIComponent(name)}`, {
      method: "PUT",
      body: JSON.stringify(body),
    }),
  deleteTarget: (name: string) =>
    req<void>(`/api/targets/${encodeURIComponent(name)}`, { method: "DELETE" }),
  /// Probe a bare hostname/IP for node_exporter (:9100) or windows_exporter
  /// (:9182). Invalid hosts are an ApiError (400); no exporter found is a
  /// normal response with `found: false`.
  probeExporter: (host: string) =>
    req<ExporterProbeResponse>("/api/targets/probe-exporter", {
      method: "POST",
      body: JSON.stringify({ host }),
    }),
  /// Probe a Website URL's first HTTP hop (without following redirects) to
  /// detect 3xx redirects before saving. Invalid URLs are an ApiError (400);
  /// unreachable hosts return `status: null, redirected: false`.
  probeUrl: (url: string) =>
    req<UrlProbeResponse>("/api/targets/probe-url", {
      method: "POST",
      body: JSON.stringify({ url }),
    }),
  plugins: () => req<UiManifest[]>("/api/plugins"),
  /// Send one test alert through every saved notifier: one result per
  /// channel, an empty list when none is configured.
  sendTestAlert: () => req<TestResult[]>("/api/notifiers/test", { method: "POST" }),
  /// Active and upcoming silences, soonest first.
  listSilences: () => req<SilenceView[]>("/api/silences"),
  /// Silence one target, or every target when `body.target` is absent.
  /// Returns the stored silence; a refusal is an `ApiError` saying why.
  createSilence: (body: SilenceInput) =>
    req<SilenceView>("/api/silences", { method: "POST", body: JSON.stringify(body) }),
  /// End an active silence now, or cancel an upcoming one.
  endSilence: (id: number) => req<void>(`/api/silences/${id}`, { method: "DELETE" }),
  /// BEACON's readiness. Resolves on a 200 or a 503 whose body is a
  /// Readiness; anything else (another status, another body, no answer in
  /// 15 s) throws. Needs no token.
  ready: () => timed("/api/ready", undefined, readiness, { app: true, token: false }),
};
