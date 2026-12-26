// Target page: every metric as a card above one big chart, the selected
// metric's detail and history, the target's signals; and the add/edit form.
//
// Rationale: seeing everything about one site used to mean reading five
// tables; now each metric's headline is a card (its plugin's MetricView, or
// core's fallback), and one click puts any metric in the big chart. The
// cards read the app's one shared poll (lib/poll.ts), so they stay live
// without a poll of their own, and a tick repaints them without re-fetching
// the chart. History's `reason` field is what tells the customer which
// layer failed (DNS, connect, TLS, timeout, bad status) -- it is surfaced
// verbatim, not summarized, since summarizing it is exactly the information
// this product exists to preserve; its colour follows the row's outcome, so
// only a Down reason reads red. The header's uptime is the target's own
// (/api/targets/{id}/uptime, the same roll-up Reports uses), read again on
// every poll tick, so it never contradicts Reports; the selected check's
// uptime sits in the chart card beside the chart it explains. The page opens
// on its worst card. The uptime lines and the chart each load on their own,
// with their own error banner, so none can blank the history. A heartbeat
// target's page also shows its ping URL, from the one response that carries
// its token.

import {
  api,
  ApiError,
  UNANSWERED_WRITE,
  UnansweredWriteError,
  type AnalystStatusEntry,
  type DefaultsView,
  type ExporterProbeResponse,
  type TargetInput,
  type HistoryEntry,
  type MetricStatus,
  type SampleView,
  type SeriesResponse,
  type SettingsField,
  type SignalEntry,
  type TargetConfigView,
  type TargetStatus,
  type TargetUptime,
  type UiManifest,
  type Unit,
  type UptimeEntry,
  type UrlProbeResponse,
} from "./api";
import { appPoller, appPollerIfAny } from "./app";
import { withAuth } from "./auth";
import { renderChart } from "./chart";
import { banner as bannerEl, clearSaveBanner, saveBanner, showSaveFailure } from "./components/banner";
import { button } from "./components/button";
import { card, setCardHighlight } from "./components/card";
import { emptyState } from "./components/empty-state";
import { fieldError, showFieldError } from "./components/field-error";
import { pageHeader } from "./components/page-header";
import { pill } from "./components/pill";
import { statusIcon } from "./components/status-icon";
import { tableScroll } from "./components/table-scroll";
import { alsoDownBadge, causeLine, primaryEvidence } from "./lib/cause";
import { CHART_RANGES, chartModel, chartWidth, type ChartRange } from "./lib/chart";
import { targetHref, type MetricRef } from "./lib/deeplink";
import { formatOutcome, uptimeText } from "./lib/format";
import { foldHistory, hasMore, isFailure, mergeNewer, mergeOlder, olderCursor, rekeyOpen, runSpan, samplesText, type HistoryRun } from "./lib/history";
import { incidentLines } from "./lib/incidents";
import { cardFor } from "./lib/metric-card";
import { metricTitle, sampleLabel } from "./lib/metrics";
import { curlExamples, pingUrl } from "./lib/ping-url";
import type { PollState } from "./lib/poll";
import { settingsPatch, urlRequired, urlToSend, type SettingsValues } from "./lib/settings-patch";
import {
  advancedOpen,
  blankRule,
  coreFieldsFor,
  defaultPlaceholder,
  scopeRefusal,
  scopeText,
  scopeToSend,
  type CoreKey,
  type ScopeText,
} from "./lib/target-form";
import { hostError, manifestsFor, portError, type TargetKind } from "./lib/target-kind";
import { analystStatusText, cardIcon, STATUS_GLYPH, statusKind, worstKind, type StatusKind } from "./lib/status";
import {
  attentionKind,
  chartRefreshDue,
  defaultMetric,
  defaultSample,
  historyRefreshDue,
  notRunningReason,
  outcomeKind,
  reasonClass,
  targetNotRunning,
} from "./lib/target-page";
import { localSpan, localWhen, timeSince } from "./lib/time";
import { METRIC_VIEWS } from "./panels/registry";
import { renderSettingsForm, type SettingsFormHandle } from "./settings-form";
import { createSilenceControls } from "./silence-controls";

/// One probe's row: its local time, outcome, samples by label and unit
/// (`declared` is its metric's declarations), and reason.
function historyRow(entry: HistoryEntry, declared: SampleView[]): HTMLTableRowElement {
  const tr = document.createElement("tr");

  // Local time to read; the exact RFC 3339 stamp on hover.
  const atCell = document.createElement("td");
  atCell.className = "history-time";
  atCell.textContent = new Date(entry.at).toLocaleString();
  atCell.title = entry.at;
  tr.appendChild(atCell);

  // The icon says the outcome by shape; the text keeps status and latency.
  const outcomeCell = document.createElement("td");
  outcomeCell.className = "outcome-cell";
  outcomeCell.append(statusIcon(outcomeKind(entry.outcome)), formatOutcome(entry));
  tr.appendChild(outcomeCell);

  const samplesCell = document.createElement("td");
  samplesCell.className = "history-samples";
  samplesCell.textContent = samplesText(entry.samples, declared);
  tr.appendChild(samplesCell);

  const reasonCell = document.createElement("td");
  reasonCell.className = `reason-cell ${reasonClass(entry.outcome)}`;
  reasonCell.textContent = entry.reason ?? "-";
  tr.appendChild(reasonCell);

  return tr;
}

/// A run of rows: one row alone reads as itself. A longer run is one row
/// whose Time cell is a toggle reading "×n · 00:35–00:42", and, when
/// `expanded`, its rows under it. `toggle` flips the run open or shut.
function historyRunRows(
  run: HistoryRun,
  declared: SampleView[],
  expanded: boolean,
  toggle: () => void,
): HTMLTableRowElement[] {
  if (run.rows.length === 1) return [historyRow(run.rows[0], declared)];

  const head = historyRow(run.rows[0], declared);
  head.className = "history-run";
  // A folded failure has no single latency or samples: the newest probe's would
  // mislead. The outcome stays, with its icon; opened rows keep theirs.
  // The run shares one status, so it stays: "down - status 502".
  if (isFailure(run.rows[0].outcome)) {
    const first = run.rows[0];
    head.cells[1].replaceChildren(statusIcon(outcomeKind(first.outcome)), formatOutcome({ ...first, latency_ms: null }));
    // Nor the newest probe's samples (a down uptime check records its latency).
    head.cells[2].textContent = "-";
  }
  const atCell = head.cells[0];
  const newest = run.rows[0].at;
  const oldest = run.rows[run.rows.length - 1].at;
  const toggleButton = document.createElement("button");
  toggleButton.type = "button";
  toggleButton.className = "history-run-toggle";
  toggleButton.dataset.run = run.key;
  toggleButton.textContent = `×${run.rows.length} · ${runSpan(run)}`;
  toggleButton.setAttribute("aria-expanded", String(expanded));
  toggleButton.addEventListener("click", toggle);
  atCell.replaceChildren(toggleButton);
  atCell.title = `${oldest} – ${newest}`;

  if (!expanded) return [head];
  const members = run.rows.map((r) => {
    const tr = historyRow(r, declared);
    tr.className = "history-run-member";
    return tr;
  });
  return [head, ...members];
}

/// One advisory signal episode. Neutral styling on purpose: severity is a
/// text label, never a state colour, so a signal cannot be read as a verdict.
/// A single observation shows its local time; repeats show their local span
/// and count ("today 10:00–10:42 · 5 times"), so one unusual hour reads as
/// one row, not 120. The exact stamps are on hover. Which analyst raised it
/// is an internal, listed under the card's Details.
function signalItem(s: SignalEntry, now: Date): HTMLLIElement {
  const li = document.createElement("li");

  const meta = document.createElement("div");
  meta.className = "signal-meta";
  const severity = document.createElement("span");
  severity.className = "signal-severity";
  severity.textContent = s.severity;
  const when = document.createElement("span");
  when.className = "signal-when";
  if (s.count === 1) {
    when.textContent = localWhen(s.first_at, now);
    when.title = s.first_at;
  } else {
    when.textContent = `${localSpan(s.first_at, s.last_at, now)} · ${s.count} times`;
    when.title = `${s.first_at} – ${s.last_at}`;
  }
  meta.append(severity, " · ", when);
  li.appendChild(meta);

  const summary = document.createElement("div");
  summary.textContent = s.summary;
  li.appendChild(summary);

  if (s.detail) {
    const detail = document.createElement("p");
    detail.className = "note";
    detail.textContent = s.detail;
    li.appendChild(detail);
  }
  return li;
}

const ANALYST_LABELS: Record<string, string> = {
  baseline: "Latency baseline",
};

function analystLabel(id: string): string {
  return ANALYST_LABELS[id] ?? id;
}

/// Which analyst raised signal `s`, for the Advisory trends card's Details:
/// "web-vitals/baseline — Response time changed".
function signalSourceItem(s: SignalEntry): HTMLLIElement {
  const li = document.createElement("li");
  li.textContent = `${s.plugin}/${s.analyst} — ${s.summary}`;
  return li;
}

/// One analyst's status line; `title` names the plugin that declared it.
/// A missing sample reads by `labelOf`, its label on this target.
function analystItem(entry: AnalystStatusEntry, labelOf: (name: string) => string): HTMLLIElement {
  const li = document.createElement("li");
  li.textContent = `${analystLabel(entry.analyst)} — ${analystStatusText(entry.status, labelOf)}`;
  li.title = `${entry.plugin}/${entry.analyst}`;
  return li;
}

function errorMessage(e: unknown): string {
  return e instanceof ApiError ? e.message : "unknown error";
}

/// How the chart's time axis labels a moment, in local time: the time of day
/// over a day, day and hour over a week, the date over a month.
function timeLabelFor(range: ChartRange): (ms: number) => string {
  switch (range) {
    case "24h":
      return (ms) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    case "7d":
      return (ms) =>
        new Date(ms).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit" });
    case "30d":
      return (ms) => new Date(ms).toLocaleDateString([], { month: "short", day: "numeric" });
  }
}

/// The chart's viewBox. The SVG scales to the page's width at this ratio.
/// The chart's height in pixels; its width is its box's (`chartWidth`).
const CHART_HEIGHT = 200;

/// One metric card's parts, kept so a poll tick repaints them in place.
interface MetricCardSlot {
  key: string;
  button: HTMLButtonElement;
  icon: HTMLElement;
  headline: HTMLElement;
  meter: HTMLElement;
  meterFill: HTMLElement;
  sub: HTMLElement;
}

/// "<plugin>/<metric>", the key METRIC_VIEWS and the page's selection use.
function metricKey(m: MetricStatus): string {
  return `${m.plugin}/${m.metric}`;
}

/// What the Ping URL card says when the browser will not copy: it refused,
/// or it has no clipboard (a page served over plain HTTP).
const COPY_FAILED = "Copy failed — select the URL and copy it";

/// How long "Copied" shows after a copy.
const COPIED_MS = 2_000;

/// A heartbeat target's "Ping URL" card: the URL in a read-only input with
/// a Copy button, and the `curl` lines a job runs. Every piece of text is a
/// text node: the URL carries the target's token, never markup.
function pingCard(url: string): HTMLElement {
  const el = card({ className: "ping-card" });

  const heading = document.createElement("h2");
  heading.textContent = "Ping URL";
  el.appendChild(heading);

  const intro = document.createElement("p");
  intro.className = "note";
  intro.textContent = "Your job calls this URL each time it runs. Keep it secret: anyone with it can check in.";
  el.appendChild(intro);

  const label = document.createElement("label");
  label.htmlFor = "ping-url";
  label.textContent = "Check-in URL";
  el.appendChild(label);

  const row = document.createElement("div");
  row.className = "ping-url-row";
  const input = document.createElement("input");
  input.id = "ping-url";
  input.type = "text";
  input.readOnly = true;
  input.value = url;
  input.spellcheck = false;
  const copy = button("Copy URL", "secondary");
  copy.classList.add("ping-copy-btn");
  row.append(input, copy);
  el.appendChild(row);

  const status = document.createElement("span");
  status.className = "ping-copy-status";
  status.setAttribute("role", "status");
  el.appendChild(status);

  let clearCopied: ReturnType<typeof setTimeout> | undefined;
  copy.addEventListener("click", () => {
    void (async () => {
      clearTimeout(clearCopied);
      status.textContent = "";
      copy.textContent = "Copy URL";
      copy.classList.remove("copied");
      try {
        // Undefined outside a secure context, though the type says otherwise.
        const clipboard = navigator.clipboard as Clipboard | undefined;
        if (!clipboard) throw new Error("no clipboard");
        await clipboard.writeText(url);
      } catch {
        status.textContent = COPY_FAILED;
        input.focus();
        input.select();
        return;
      }
      copy.textContent = "Copied";
      copy.classList.add("copied");
      status.textContent = "Copied";
      clearCopied = setTimeout(() => {
        copy.textContent = "Copy URL";
        copy.classList.remove("copied");
        status.textContent = "";
      }, COPIED_MS);
    })();
  });

  const examples = document.createElement("pre");
  examples.className = "ping-examples";
  // It scrolls sideways on a phone, so a keyboard must reach it, and being
  // focusable it is a named region, as components/table-scroll.ts's are.
  examples.tabIndex = 0;
  examples.setAttribute("role", "region");
  examples.setAttribute("aria-label", "Example check-in commands");
  examples.textContent = curlExamples(url).join("\n");
  el.appendChild(examples);

  const failNote = document.createElement("p");
  failNote.className = "note";
  const flag = document.createElement("code");
  flag.textContent = '--data-raw "$error"';
  failNote.append("Add ", flag, " to the /fail call to send the reason.");
  el.appendChild(failNote);

  return el;
}

/// How the header names the target's worst state and for how long, e.g.
/// "degraded for 3m". An unmeasured state counts from BEACON's fault, not
/// from the site's last confirmed state; a not-yet-known one has no start.
function worstStateText(t: TargetStatus): { kind: StatusKind; text: string } {
  const kind = worstKind(t);
  const label = STATUS_GLYPH[kind].label;
  const m = t.metrics.find((x) => statusKind(x) === kind);
  const since = !m || kind === "unknown" ? null : kind === "unmeasured" ? m.beacon_fault_since : m.since;
  return { kind, text: since ? `${label} for ${timeSince(since)}` : label };
}

/// Render the target page for `name` into `root`: a header with the worst
/// state, one card per metric, the selected metric's big chart and detail,
/// its history, and the target's signals. Selects `requested` when the
/// target has that metric (a deep link). Reads status from the app's shared
/// poll; returns a stop function that unsubscribes (app.ts calls it when
/// the route changes).
export function renderTargetDetail(
  root: HTMLElement,
  name: string,
  requested: MetricRef | null,
): () => void {
  root.innerHTML = "";

  // The cards' selection, so a re-render (after a token prompt) keeps it.
  let selected: MetricRef | null = requested;
  let live = true;

  const rerender = (): void => {
    currentStop();
    currentStop = renderTargetDetail(root, name, selected);
  };

  // --- Header: worst state, name, URL, uptime line, Silence, Edit and Delete. ---

  // The target's Silence menu and "Silenced until …" badge, moved here from
  // the dashboard's overview rows with the same calls and messages. The
  // silences reload on each poll tick.
  const silenceControls = createSilenceControls(root, rerender);

  const editLink = document.createElement("a");
  editLink.className = "btn btn-secondary";
  editLink.href = `#/targets/${encodeURIComponent(name)}/edit`;
  editLink.textContent = "Edit";

  // A failed Delete, in the page as every other failure is: a browser
  // dialog could come up to 60 s later, on another page.
  const deleteBanner = bannerEl("error");
  deleteBanner.setAttribute("role", "alert");

  // Inline two-click armed confirmation matching settings.ts (no window.confirm).
  const deleteLabel = "Delete";
  const deleteBtn = button(deleteLabel, "danger");
  let deleteArmed = false;
  const disarmDelete = (): void => {
    deleteArmed = false;
    deleteBtn.textContent = deleteLabel;
  };
  deleteBtn.addEventListener("blur", disarmDelete);
  deleteBtn.addEventListener("click", () => {
    if (!deleteArmed) {
      deleteArmed = true;
      deleteBtn.textContent = "Click again to delete";
      return;
    }
    disarmDelete();
    void (async () => {
      // Off while the write is in flight, so a second press sends nothing.
      deleteBtn.disabled = true;
      deleteBanner.textContent = "";
      deleteBanner.hidden = true;
      try {
        const result = await withAuth(root, () => api.deleteTarget(name), rerender);
        if (result === null) return; // withAuth is showing the token prompt.
        if (live) window.location.hash = "#/";
      } catch (e) {
        // The page has gone: nothing is said where it no longer is.
        if (!live) return;
        const message = e instanceof ApiError ? e.message : "unknown error";
        // No answer in time: it may have been deleted, so not "Could not".
        deleteBanner.textContent =
          e instanceof UnansweredWriteError
            ? `Deleting ${name}: ${UNANSWERED_WRITE}`
            : `Could not delete ${name}: ${message}`;
        deleteBanner.hidden = false;
      } finally {
        deleteBtn.disabled = false;
      }
    })();
  });

  // The worst state's pill, replaced on every tick; hidden until the first.
  let statePill: HTMLElement = pill("unknown", STATUS_GLYPH.unknown.label);
  statePill.hidden = true;

  const addressLine = document.createElement("p");
  addressLine.className = "page-meta";
  addressLine.hidden = true;

  // The target's uptime: "Up 99.2% 24 h · 99.8% 7 d · 99.9% 30 d".
  const targetUptimeLine = document.createElement("p");
  targetUptimeLine.className = "page-meta page-uptime";
  targetUptimeLine.hidden = true;

  root.appendChild(
    pageHeader(name, {
      meta: [statePill, silenceControls.badge(name), addressLine, targetUptimeLine],
      actions: [silenceControls.menu(name), editLink, deleteBtn],
    }),
  );

  // The silences' error banner and custom-window form.
  root.appendChild(silenceControls.inline());

  root.appendChild(deleteBanner);

  // A target the API does not have.
  const banner = bannerEl("error");
  root.appendChild(banner);

  const uptimeBanner = bannerEl("error");
  root.appendChild(uptimeBanner);

  // Shown when a deep link asks for a metric this target does not have.
  const fallbackNote = bannerEl("info");
  root.appendChild(fallbackNote);

  // Shown when BEACON could not start the target: nothing is checking it.
  // It is not down and not healthy, so it says so in words, with a link to
  // the form that fixes it.
  const notRunningNotice = bannerEl("warning");
  // Its own class: the app's readiness notice (app-notices.ts) is also a
  // warning banner with role="status" in the main pane.
  notRunningNotice.classList.add("not-running-notice");
  root.appendChild(notRunningNotice);

  // Everything below the header waits for the target to appear in a poll.
  const body = document.createElement("div");
  body.className = "target-body";
  body.hidden = true;
  root.appendChild(body);

  // --- A heartbeat's Ping URL card, above the metric cards. ---

  // Its own banner: a failed config load must never blank the cards.
  const pingBanner = bannerEl("error");
  body.appendChild(pingBanner);
  const pingSlot = document.createElement("div");
  body.appendChild(pingSlot);

  // --- Recent incidents for this target (with Cause Verifier verdicts). ---
  const incidentsCard = card({ className: "target-incidents-card" });
  incidentsCard.hidden = true;
  const incidentsHeading = document.createElement("h2");
  incidentsHeading.textContent = "Recent incidents";
  const targetIncidentList = document.createElement("ul");
  targetIncidentList.className = "incident-list";
  incidentsCard.append(incidentsHeading, targetIncidentList);
  body.appendChild(incidentsCard);

  // --- Metric cards: one per metric, in registry order. ---

  // Cards come from this target's metrics in /api/status -- the API says
  // which metrics exist; this screen names none.
  const cardGrid = document.createElement("div");
  cardGrid.className = "metric-cards";
  body.appendChild(cardGrid);

  // --- The big chart, its controls and the selected metric's detail. ---

  const chartCard = card({ className: "chart-card" });
  chartCard.hidden = true;
  body.appendChild(chartCard);

  // Range buttons and the sample picker, shown once a metric is selected.
  const chartControls = document.createElement("div");
  chartControls.className = "chart-controls";

  const rangeButtons = document.createElement("div");
  rangeButtons.className = "range-buttons";
  const rangeButtonFor = new Map<ChartRange, HTMLButtonElement>();
  for (const r of CHART_RANGES) {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = r.label;
    b.setAttribute("aria-pressed", String(r.id === "24h"));
    rangeButtons.appendChild(b);
    rangeButtonFor.set(r.id, b);
  }

  const samplePickerLabel = document.createElement("label");
  samplePickerLabel.textContent = "Sample";
  samplePickerLabel.htmlFor = "sample-select";
  const sampleSelect = document.createElement("select");
  sampleSelect.id = "sample-select";
  chartControls.append(rangeButtons, samplePickerLabel, sampleSelect);
  chartCard.appendChild(chartControls);

  // The selected check's uptime, above its chart:
  // "This check: 24 h 100% · 7 d 100% · 30 d 100%".
  const checkUptimeLine = document.createElement("p");
  checkUptimeLine.className = "note check-uptime";
  checkUptimeLine.hidden = true;
  chartCard.appendChild(checkUptimeLine);

  const chartBanner = bannerEl("error");
  chartCard.appendChild(chartBanner);

  const chartBox = document.createElement("div");
  chartBox.className = "chart-box";
  chartCard.appendChild(chartBox);

  // The selected metric's plugin detail (the phase bar, failing headers).
  const detailBox = document.createElement("div");
  detailBox.className = "detail-box";
  chartCard.appendChild(detailBox);

  // --- History of the selected metric. ---

  const historyCard = card({ className: "history-card" });
  const historyHeading = document.createElement("h2");
  historyHeading.textContent = "History";
  historyCard.appendChild(historyHeading);
  const historyBanner = bannerEl("error");
  historyCard.appendChild(historyBanner);
  const content = document.createElement("div");
  historyCard.appendChild(content);
  body.appendChild(historyCard);

  // --- Advisory trends and baseline learning status. ---

  const signalsCard = card({ className: "signals-card" });
  body.appendChild(signalsCard);

  const signalsHeading = document.createElement("h2");
  signalsHeading.textContent = "Advisory trends";
  signalsCard.appendChild(signalsHeading);

  const signalsNote = document.createElement("p");
  signalsNote.className = "note";
  signalsNote.textContent =
    "Automatically learned response-time baselines. Advisory only — never changes a check's health state or triggers alerts.";
  signalsCard.appendChild(signalsNote);

  const analystsBanner = bannerEl("error");
  signalsCard.appendChild(analystsBanner);

  const signalsBanner = bannerEl("error");
  signalsCard.appendChild(signalsBanner);

  const signalsContent = document.createElement("div");
  signalsCard.appendChild(signalsContent);

  // The internals, closed at the card's end: which analyst raised each
  // signal, and what every analyst is doing. Hidden while both are empty.
  const signalDetails = document.createElement("details");
  signalDetails.className = "signal-details";
  signalDetails.hidden = true;
  const signalDetailsSummary = document.createElement("summary");
  signalDetailsSummary.textContent = "Details";

  const sourceList = document.createElement("ul");
  sourceList.className = "signal-sources";
  sourceList.setAttribute("aria-label", "Signal sources");
  sourceList.hidden = true;

  const analystList = document.createElement("ul");
  analystList.className = "analyst-status";
  analystList.setAttribute("aria-label", "Analyst status");
  analystList.hidden = true;

  signalDetails.append(signalDetailsSummary, sourceList, analystList);
  signalsCard.appendChild(signalDetails);
  let signalsLoadedCount: number | null = null;
  let analystsLoadedCount: number | null = null;
  const syncSignalDetails = (): void => {
    signalDetails.hidden = sourceList.hidden && analystList.hidden;
    const noError = signalsBanner.hidden && analystsBanner.hidden;
    const bothEmpty = signalsLoadedCount === 0 && analystsLoadedCount === 0;
    signalsCard.hidden = noError && bothEmpty;
  };

  // Switching metrics quickly must not let a slow earlier response overwrite
  // a later one.
  let historyRequest = 0;

  // The chart's selection. Declared samples come from /api/status, so this
  // screen names no sample either.
  let chartMetric: MetricStatus | null = null;

  /// The first loads whose last attempt failed, tried once more when the
  /// poll answers after failing (retryFailed). The check's uptime uses
  /// `checkUptimeError`; the header's uptime and the silences are read on
  /// every good tick anyway.
  const failed = { chart: false, history: false, signals: false, analysts: false, ping: false };
  let chartRange: ChartRange = "24h";
  let chartSample: string | null = null;
  // Fetched once per render; `null` while loading or after a failure.
  let uptimeEntries: UptimeEntry[] | null = null;

  // The uptime banner's messages: the target's read and this check's read
  // fail on their own, and either one's recovery clears only its own.
  let targetUptimeError: string | null = null;
  let checkUptimeError: string | null = null;

  function paintUptimeBanner(): void {
    const messages = [...new Set([targetUptimeError, checkUptimeError].filter((x): x is string => x !== null))];
    uptimeBanner.textContent = messages.join(" ");
    uptimeBanner.hidden = messages.length === 0;
  }

  function showUptime(): void {
    const m = chartMetric;
    if (!m || uptimeEntries === null) {
      checkUptimeLine.hidden = true;
      return;
    }
    const entry = uptimeEntries.find(
      (u) => u.target === name && u.plugin === m.plugin && u.metric === m.metric,
    );
    checkUptimeLine.textContent =
      "This check: " +
      CHART_RANGES.map(
        (r) => `${r.label} ${uptimeText(entry ? entry.windows[r.id].pct : null, "no data")}`,
      ).join(" · ");
    checkUptimeLine.hidden = false;
  }

  // Its own banner: an uptime failure must never blank the chart or history.
  async function loadUptime(): Promise<void> {
    let entries: UptimeEntry[] | null;
    try {
      entries = await withAuth(root, () => api.uptime(), rerender);
    } catch (e) {
      if (!live) return;
      checkUptimeError = `Could not load uptime: ${errorMessage(e)}`;
      paintUptimeBanner();
      return;
    }
    if (entries === null || !live) return;
    checkUptimeError = null;
    paintUptimeBanner();
    uptimeEntries = entries;
    showUptime();
  }

  /// The header's line from the target's roll-up: one decimal per window,
  /// "no data" for a window nothing measured.
  function showTargetUptime(u: TargetUptime): void {
    targetUptimeLine.textContent =
      "Up " +
      CHART_RANGES.map((r) => `${uptimeText(u.windows[r.id]?.pct ?? null, "no data")} ${r.label}`).join(" · ");
    targetUptimeLine.hidden = false;
  }

  // A slow earlier read must not overwrite a later tick's.
  let targetUptimeRequest = 0;

  // Read on every good poll tick. A failure hides the line, rather
  // than leave an old figure standing, and says so in the uptime banner.
  async function loadTargetUptime(): Promise<void> {
    const mine = ++targetUptimeRequest;
    let u: TargetUptime | null;
    try {
      u = await withAuth(root, () => api.targetUptime(name), rerender);
    } catch (e) {
      if (!live || mine !== targetUptimeRequest) return;
      targetUptimeLine.hidden = true;
      targetUptimeError = `Could not load uptime: ${errorMessage(e)}`;
      paintUptimeBanner();
      return;
    }
    if (u === null || !live || mine !== targetUptimeRequest) return;
    targetUptimeError = null;
    paintUptimeBanner();
    showTargetUptime(u);
  }

  // Same guard as history: a slow earlier series must not overwrite a later
  // selection's chart.
  let chartRequest = 0;

  // The series last drawn, so a window resize redraws it at the new width
  // without asking the API again. Cleared while a new one loads, so a
  // resize mid-load never redraws the previous selection.
  let drawnSeries: { series: SeriesResponse; label: string; unit: Unit | null; range: ChartRange } | null = null;

  // What the chart was last read for: the metric's probe time then and the
  // clock, so a poll can tell whether the series has moved on. A new target's
  // empty chart fills within one probe; a long series is read again only
  // after a bucket's width (chartRefreshDue).
  let chartLoadedProbeAt: string | null = null;
  let chartFetchedAtMs = 0;
  let chartRefreshing = false;

  // Draw `drawnSeries` at the chart box's width: one viewBox unit per
  // pixel, so the axis labels keep their size however wide the window.
  function drawChart(): void {
    if (drawnSeries === null) return;
    const { series, label, unit, range } = drawnSeries;
    chartBox.innerHTML = "";
    const model = chartModel(series.points, series.bucket_secs, {
      width: chartWidth(chartBox.clientWidth),
      height: CHART_HEIGHT,
      unit,
      timeLabel: timeLabelFor(range),
    });
    const rangeLabel = CHART_RANGES.find((r) => r.id === range)?.label ?? range;
    chartBox.appendChild(renderChart(model, `${label} over ${rangeLabel}`));
  }

  // Its own banner: a series failure must never blank the history.
  async function loadChart(): Promise<void> {
    const mine = ++chartRequest;
    failed.chart = false;
    drawnSeries = null;
    chartBanner.hidden = true;
    chartBox.innerHTML = "";
    const m = chartMetric;
    const sample = chartSample;
    const range = chartRange;
    if (!m) return;
    chartLoadedProbeAt = m.last_probe_at;
    if (sample === null) {
      const none = document.createElement("p");
      none.className = "note";
      none.textContent = "This metric declares no samples to chart.";
      chartBox.appendChild(none);
      return;
    }

    let series: SeriesResponse | null;
    try {
      series = await withAuth(
        root,
        () => api.series(name, m.plugin, m.metric, sample, range),
        rerender,
      );
    } catch (e) {
      if (mine !== chartRequest) return;
      failed.chart = true;
      chartBanner.textContent = `Could not load chart: ${errorMessage(e)}`;
      chartBanner.hidden = false;
      return;
    }
    if (mine !== chartRequest || series === null) return;

    // The y axis reads in the unit the metric declares for this sample, and
    // the chart is named by its label.
    const declared = m.declared_samples.find((s) => s.name === sample);
    drawnSeries = { series, label: declared?.label ?? sample, unit: declared?.unit ?? null, range };
    chartFetchedAtMs = Date.now();
    drawChart();
  }

  // A poll saw a new probe and the chart is due: read the series again and
  // redraw it in place. No banner and no clearing: a failed refresh keeps
  // the chart on screen and the next poll tries again. A selection change
  // meanwhile bumps `chartRequest` and the answer is dropped.
  async function refreshChart(m: MetricStatus): Promise<void> {
    const sample = chartSample;
    const range = chartRange;
    if (chartRefreshing || sample === null) return;
    chartRefreshing = true;
    // Takes part in the counter: a slower first load, which started earlier,
    // is dropped when it answers, with its failure banner.
    const mine = ++chartRequest;
    try {
      const series = await withAuth(root, () => api.series(name, m.plugin, m.metric, sample, range), rerender);
      if (!live || mine !== chartRequest || series === null) return;
      failed.chart = false;
      chartBanner.hidden = true;
      const declared = m.declared_samples.find((s) => s.name === sample);
      drawnSeries = { series, label: declared?.label ?? sample, unit: declared?.unit ?? null, range };
      chartLoadedProbeAt = m.last_probe_at;
      chartFetchedAtMs = Date.now();
      drawChart();
    } catch {
      // Keep what is drawn; the next poll retries.
    } finally {
      chartRefreshing = false;
    }
  }

  // Redraw the chart at its new width once the window stops resizing.
  let resizeTimer: ReturnType<typeof setTimeout> | undefined;
  const onResize = (): void => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => {
      if (live) drawChart();
    }, 150);
  };
  window.addEventListener("resize", onResize);

  // A new metric resets the sample to defaultSample's (the first declared
  // one the latest probe has); the range stays as the operator chose it.
  function selectChartMetric(m: MetricStatus): void {
    chartMetric = m;
    sampleSelect.innerHTML = "";
    for (const s of m.declared_samples) {
      const option = document.createElement("option");
      option.value = s.name;
      option.textContent = s.label;
      sampleSelect.appendChild(option);
    }
    chartSample = defaultSample(m);
    if (chartSample !== null) sampleSelect.value = chartSample;
    samplePickerLabel.hidden = sampleSelect.hidden = chartSample === null;
    rangeButtons.hidden = chartSample === null;
    chartCard.hidden = false;
    showUptime();
    void loadChart();
  }

  for (const [id, b] of rangeButtonFor) {
    b.addEventListener("click", () => {
      if (chartRange === id) return;
      chartRange = id;
      for (const [other, ob] of rangeButtonFor) ob.setAttribute("aria-pressed", String(other === id));
      void loadChart();
    });
  }

  sampleSelect.addEventListener("change", () => {
    chartSample = sampleSelect.value;
    void loadChart();
  });

  /// The selected metric's detail from its view, or nothing when its view
  /// has none (or it has no view: the fallback card has no detail).
  function showDetail(m: MetricStatus): void {
    const view = METRIC_VIEWS[metricKey(m)]?.();
    detailBox.replaceChildren(...(view?.detail ? [view.detail(m)] : []));
  }

  // The history rows on screen, newest first, and the button that pages
  // older ones in. A metric switch bumps `historyRequest`, which also
  // discards a Load older still in flight for the previous metric.
  let historyRows: HistoryEntry[] = [];
  let historyBody: HTMLTableSectionElement | null = null;
  // The metric's sample declarations the rows read by, and the keys of
  // the runs the operator opened. A run's key survives a "Load older", so
  // an open run stays open while it grows; a metric switch resets both.
  let historyDeclared: SampleView[] = [];
  let expandedRuns = new Set<string>();
  const loadOlder = button("Load older", "secondary");
  // The metric's probe time when the history was last read, and whether a
  // refresh is in flight (one at a time; a poll while it runs waits).
  let historyLoadedProbeAt: string | null = null;
  let historyRefreshing = false;

  function showHistoryRows(): void {
    if (!historyBody) return;
    const rows = foldHistory(historyRows, historyDeclared).flatMap((run) =>
      historyRunRows(run, historyDeclared, expandedRuns.has(run.key), () => {
        if (!expandedRuns.delete(run.key)) expandedRuns.add(run.key);
        showHistoryRows();
        // The re-render replaced the button: keep the keyboard on it.
        const toggles = historyBody?.querySelectorAll<HTMLButtonElement>("button.history-run-toggle");
        Array.from(toggles ?? [])
          .find((b) => b.dataset.run === run.key)
          ?.focus();
      }),
    );
    historyBody.replaceChildren(...rows);
  }

  async function loadOlderHistory(m: MetricStatus): Promise<void> {
    const mine = historyRequest;
    const before = olderCursor(historyRows);
    if (before === null) {
      loadOlder.hidden = true;
      return;
    }
    historyBanner.hidden = true;
    loadOlder.disabled = true;
    let page: HistoryEntry[] | null;
    try {
      page = await withAuth(root, () => api.history(name, m.plugin, m.metric, before), rerender);
    } catch (e) {
      if (mine !== historyRequest) return;
      loadOlder.disabled = false;
      historyBanner.textContent = `Could not load older history: ${errorMessage(e)}`;
      historyBanner.hidden = false;
      return;
    }
    if (mine !== historyRequest || page === null) return;
    loadOlder.disabled = false;

    const { rows, added } = mergeOlder(historyRows, page);
    historyRows = rows;
    showHistoryRows();
    // `added === 0` stops a second holding a full page of rows from
    // re-fetching the same page for ever.
    loadOlder.hidden = !hasMore(page.length) || added === 0;
  }

  // A poll saw a new probe: read the newest page and merge it in, keeping
  // the rows held and the runs the operator opened. Rows held that the page
  // shares none of (more than a page of probes since the last read), or none
  // held at all, mean a fresh load instead. A failure leaves the screen as
  // it is, shows no banner, and the next poll tries again.
  async function refreshHistory(m: MetricStatus): Promise<void> {
    if (historyRefreshing) return;
    historyRefreshing = true;
    const mine = historyRequest;
    try {
      const page = await withAuth(root, () => api.history(name, m.plugin, m.metric), rerender);
      if (!live || mine !== historyRequest || page === null) return;
      if (historyRows.length === 0 || historyBody === null) {
        void loadHistory(m, page);
        return;
      }
      const { rows, overlap } = mergeNewer(historyRows, page);
      if (!overlap) {
        void loadHistory(m, page);
        return;
      }
      const runsBefore = foldHistory(historyRows, historyDeclared);
      const runsAfter = foldHistory(rows, historyDeclared);
      expandedRuns = rekeyOpen(expandedRuns, runsBefore, runsAfter);
      // The redraw replaces every row: when a run's toggle had the keyboard,
      // give it back to the same run (renamed if a new probe joined it).
      const focused = document.activeElement;
      const focusedRun =
        focused instanceof HTMLElement && focused.classList.contains("history-run-toggle")
          ? ([...rekeyOpen(new Set([focused.dataset.run ?? ""]), runsBefore, runsAfter)][0] ?? null)
          : null;
      historyRows = rows;
      historyLoadedProbeAt = m.last_probe_at;
      showHistoryRows();
      if (focusedRun !== null) {
        Array.from(historyBody?.querySelectorAll<HTMLButtonElement>("button.history-run-toggle") ?? [])
          .find((b) => b.dataset.run === focusedRun)
          ?.focus();
      }
    } catch {
      // Keep what is shown; the next poll retries.
    } finally {
      historyRefreshing = false;
    }
  }

  // `firstPage` is a newest page a refresh already read: it is drawn as the
  // fresh load's answer instead of asking again.
  async function loadHistory(m: MetricStatus, firstPage: HistoryEntry[] | null = null): Promise<void> {
    const mine = ++historyRequest;
    failed.history = false;
    historyLoadedProbeAt = m.last_probe_at;
    historyBanner.hidden = true;
    content.innerHTML = "";
    historyRows = [];
    historyBody = null;
    historyDeclared = m.declared_samples;
    expandedRuns = new Set();
    loadOlder.hidden = true;
    loadOlder.disabled = false;
    loadOlder.onclick = () => void loadOlderHistory(m);

    let entries: HistoryEntry[] | null = firstPage;
    try {
      entries ??= await withAuth(root, () => api.history(name, m.plugin, m.metric), rerender);
    } catch (e) {
      if (mine !== historyRequest) return;
      failed.history = true;
      historyBanner.textContent = `Could not load history: ${errorMessage(e)}`;
      historyBanner.hidden = false;
      return;
    }
    if (mine !== historyRequest || entries === null) return;

    if (entries.length === 0) {
      content.appendChild(emptyState("No probes recorded yet for this metric."));
      return;
    }

    const table = document.createElement("table");
    table.className = "target-table history-table";
    table.setAttribute("aria-label", "History");

    const thead = document.createElement("thead");
    const headRow = document.createElement("tr");
    for (const label of ["Time", "Outcome", "Samples", "Reason"]) {
      const th = document.createElement("th");
      th.textContent = label;
      headRow.appendChild(th);
    }
    thead.appendChild(headRow);
    table.appendChild(thead);

    historyBody = document.createElement("tbody");
    table.appendChild(historyBody);
    historyRows = entries;
    showHistoryRows();
    content.appendChild(tableScroll(table));

    loadOlder.hidden = !hasMore(entries.length);
    content.appendChild(loadOlder);
  }

  // Its own banner: a signals failure must never blank history.
  async function loadSignals(): Promise<void> {
    let signals: SignalEntry[] | null;
    try {
      signals = await withAuth(root, () => api.signals(name), rerender);
    } catch (e) {
      if (!live) return;
      failed.signals = true;
      signalsBanner.textContent = `Could not load signals: ${errorMessage(e)}`;
      signalsBanner.hidden = false;
      syncSignalDetails();
      return;
    }
    if (signals === null || !live) return;
    failed.signals = false;
    signalsBanner.hidden = true;
    signalsContent.replaceChildren();
    sourceList.replaceChildren();
    signalsLoadedCount = signals.length;

    if (signals.length === 0) {
      sourceList.hidden = true;
      signalsContent.appendChild(emptyState("No advisory trends recorded for this target yet."));
      syncSignalDetails();
      return;
    }

    const now = new Date();
    const list = document.createElement("ul");
    list.className = "signal-list";
    for (const s of signals) {
      list.appendChild(signalItem(s, now));
      sourceList.appendChild(signalSourceItem(s));
    }
    signalsContent.appendChild(list);
    sourceList.hidden = false;
    syncSignalDetails();
  }

  // Its own banner: a status failure must never blank signals or history.
  // A missing sample reads by its label among `metrics`' declarations.
  async function loadAnalysts(metrics: MetricStatus[]): Promise<void> {
    let entries: AnalystStatusEntry[] | null;
    try {
      entries = await withAuth(root, () => api.analysts(name), rerender);
    } catch (e) {
      if (!live) return;
      failed.analysts = true;
      analystsBanner.textContent = `Could not load analyst status: ${errorMessage(e)}`;
      analystsBanner.hidden = false;
      syncSignalDetails();
      return;
    }
    if (entries === null || !live) return;
    failed.analysts = false;
    analystsBanner.hidden = true;
    analystList.replaceChildren();
    analystsLoadedCount = entries.length;

    const labelOf = (sample: string): string => sampleLabel(sample, metrics);
    for (const entry of entries) {
      analystList.appendChild(analystItem(entry, labelOf));
    }
    analystList.hidden = entries.length === 0;
    syncSignalDetails();
  }

  // The ping path is only in the target's config view (the one response
  // that carries its token), so a heartbeat's page loads it once; the URL
  // is the page's own origin plus that path, as BEACON may sit behind a
  // proxy whose address only the browser knows.
  async function loadPingCard(): Promise<void> {
    let config: TargetConfigView | null;
    try {
      config = await withAuth(root, () => api.targetConfig(name), rerender);
    } catch (e) {
      if (!live) return;
      failed.ping = true;
      pingBanner.textContent = `Could not load the ping URL: ${errorMessage(e)}`;
      pingBanner.hidden = false;
      return;
    }
    if (config === null || !live) return;
    failed.ping = false;
    pingBanner.hidden = true;
    if (config.ping_path === null) {
      pingBanner.textContent = "Could not load the ping URL: this target's configuration has none.";
      pingBanner.hidden = false;
      return;
    }
    pingSlot.replaceChildren(pingCard(pingUrl(location.origin, config.ping_path)));
  }

  // --- The cards, driven by the shared poll. ---

  /// The target as the latest poll that had it reported it, and the full
  /// live list (so incident correlation pills can distinguish recovered peers).
  let target: TargetStatus | null = null;
  let allTargets: TargetStatus[] | null = null;
  let slots: MetricCardSlot[] = [];
  /// The selected metric's key; null before the first selection.
  let selectedKey: string | null = null;

  async function loadTargetIncidents(): Promise<void> {
    try {
      const list = await api.incidents("7d");
      if (!live) return;
      const mine = list.filter((i) => i.target === name);
      if (mine.length === 0) {
        incidentsCard.hidden = true;
        return;
      }
      const now = Date.now();
      const lines = incidentLines(mine, now);
      targetIncidentList.innerHTML = "";
      for (let idx = 0; idx < lines.length; idx++) {
        const line = lines[idx];
        const raw = mine[idx];
        const li = document.createElement("li");
        li.className = "incident-row";
        li.classList.toggle("incident-fault", line.kind === "unmeasured");
        li.classList.toggle("incident-ongoing", line.ongoing);
        li.appendChild(statusIcon(line.kind));
        const title = document.createElement("span");
        title.className = "incident-title";
        title.textContent = `${raw.plugin} / ${metricTitle(raw.metric)}`;
        const when = document.createElement("span");
        when.className = "incident-when";
        when.textContent = `started ${line.started} · ${line.duration}`;
        when.title = line.startedAt;
        li.append(title, when);
        if (line.reason) {
          const reason = document.createElement("p");
          reason.className = "incident-reason";
          reason.textContent = line.reason;
          li.appendChild(reason);
        }
        const cause = causeLine(raw, now);
        if (cause !== null) {
          const cBlock = document.createElement("div");
          cBlock.className = "incident-cause";
          const pending = raw.cause?.pending ?? false;
          const pillEl = document.createElement("span");
          pillEl.className = pending
            ? "incident-cause-label cause-pill cause-pill-pending"
            : "incident-cause-label cause-pill";
          if (pending) pillEl.setAttribute("aria-busy", "true");
          pillEl.textContent = cause.label;
          cBlock.appendChild(pillEl);
          const also = raw.cause ? alsoDownBadge(raw.cause.also_down, allTargets) : null;
          if (also !== null) {
            const tag = document.createElement("span");
            tag.className = also.recovered ? "cause-also-down cause-also-recovered" : "cause-also-down";
            tag.textContent = also.text;
            cBlock.appendChild(tag);
          }
          const preview = primaryEvidence(cause);
          if (preview !== null) {
            const ev = document.createElement("span");
            ev.className = "incident-primary-evidence";
            ev.textContent = preview;
            cBlock.appendChild(ev);
          }
          li.appendChild(cBlock);
        }
        targetIncidentList.appendChild(li);
      }
      incidentsCard.hidden = false;
    } catch {
      // Optional enrichment: never show an error or prompt if unavailable.
    }
  }

  /// Draw one card's icon, headline, meter, sub, highlight and pressed state from
  /// `m`. Called on every tick, so it only ever sets what `m` says.
  function paintCard(slot: MetricCardSlot, m: MetricStatus): void {
    const kind = statusKind(m);
    const shownIcon = cardIcon(m);
    const icon = statusIcon(shownIcon.kind, shownIcon.label);
    slot.icon.replaceWith(icon);
    slot.icon = icon;

    const shown = cardFor(m, METRIC_VIEWS);
    slot.headline.textContent = shown.headline;

    if (shown.meter !== undefined && Number.isFinite(shown.meter)) {
      const clamped = Math.min(Math.max(shown.meter, 0), 100);
      slot.meterFill.style.width = `${clamped.toFixed(1)}%`;
      slot.meterFill.className = `metric-meter-fill metric-meter-${kind}`;
      slot.meter.hidden = false;
    } else {
      slot.meter.hidden = true;
    }

    // When the sub line is the probe's reason, it takes its outcome's
    // colour; figures ("total 232 ms") stay muted whatever the state.
    const isReason =
      notRunningReason(m) !== null ||
      (!!m.last_reason && shown.sub !== undefined && shown.sub.includes(m.last_reason));
    slot.sub.className = isReason
      ? `metric-card-sub ${reasonClass(m.last_outcome)}`
      : shown.subCallout
      ? "metric-card-sub metric-card-callout"
      : "metric-card-sub";
    slot.sub.textContent = shown.sub ?? "";
    slot.sub.hidden = !shown.sub;
    if (shown.subTitle) slot.sub.title = shown.subTitle;
    else slot.sub.removeAttribute("title");

    const b = slot.button;
    setCardHighlight(b, attentionKind(m));
    // BEACON measured nothing: the card's text is grey, never a verdict.
    b.classList.toggle("metric-card-unmeasured", kind === "unmeasured");
    b.setAttribute("aria-pressed", String(slot.key === selectedKey));
  }

  /// One button per metric, in registry order.
  function buildCards(t: TargetStatus): void {
    slots = t.metrics.map((m) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "card metric-card";
      b.dataset.metricKey = metricKey(m);

      const title = document.createElement("span");
      title.className = "metric-card-title";
      const shownIcon = cardIcon(m);
      const icon = statusIcon(shownIcon.kind, shownIcon.label);
      const titleGroup = document.createElement("span");
      titleGroup.className = "metric-card-title-group";
      const pluginEyebrow = document.createElement("span");
      pluginEyebrow.className = "metric-card-plugin";
      pluginEyebrow.textContent = m.plugin;
      const titleText = document.createElement("span");
      titleText.className = "metric-card-name";
      titleText.textContent = metricTitle(m.metric);
      titleGroup.append(pluginEyebrow, titleText);
      title.append(icon, titleGroup);

      const headline = document.createElement("span");
      headline.className = "metric-card-headline";

      const meter = document.createElement("span");
      meter.className = "metric-meter";
      meter.setAttribute("aria-hidden", "true");
      meter.hidden = true;
      const meterFill = document.createElement("span");
      meterFill.className = "metric-meter-fill";
      meter.appendChild(meterFill);

      const sub = document.createElement("span");
      sub.className = "metric-card-sub";

      b.append(title, headline, meter, sub);
      const slot: MetricCardSlot = { key: metricKey(m), button: b, icon, headline, meter, meterFill, sub };
      b.addEventListener("click", () => selectMetric(slot.key, true));
      return slot;
    });
    cardGrid.replaceChildren(...slots.map((s) => s.button));
  }

  /// Select the metric `key`: press its card, chart it, show its detail and
  /// load its history. `byOperator` also records it in the URL.
  function selectMetric(key: string, byOperator: boolean): void {
    const m = target?.metrics.find((x) => metricKey(x) === key);
    if (!m) return;
    if (byOperator) {
      if (key === selectedKey) return;
      selected = { plugin: m.plugin, metric: m.metric };
      fallbackNote.hidden = true;
      // Keeps the selection across a reload; replaceState fires no
      // hashchange, so the router does not re-render the page.
      window.history.replaceState(null, "", targetHref(name, selected));
    }
    selectedKey = key;
    for (const slot of slots) slot.button.setAttribute("aria-pressed", String(slot.key === key));
    selectChartMetric(m);
    showDetail(m);
    void loadHistory(m);
  }

  /// The header's state pill and address.
  function paintHeader(t: TargetStatus): void {
    const { kind, text } = worstStateText(t);
    const next = pill(kind, text);
    statePill.replaceWith(next);
    statePill = next;
    addressLine.textContent = t.address;
    addressLine.hidden = false;
  }

  /// The notice for a target BEACON could not start; hidden once a poll
  /// lists it running.
  // What the notice shows now (null when hidden), so a poll that changes
  // nothing leaves it alone: its link keeps the keyboard and its text is not
  // announced again.
  let notRunningShown: string | null = null;
  function showNotRunning(reason: string | null): void {
    if (reason === notRunningShown) return;
    notRunningShown = reason;
    if (reason === null) {
      notRunningNotice.hidden = true;
      notRunningNotice.replaceChildren();
      return;
    }
    const link = document.createElement("a");
    link.href = `#/targets/${encodeURIComponent(name)}/edit`;
    link.textContent = "its edit form";
    notRunningNotice.replaceChildren(
      `Nothing is checking this target. It is not running: ${reason}. Fix the setting in `,
      link,
      " and BEACON will start it.",
    );
    notRunningNotice.hidden = false;
  }

  function paintNotRunning(t: TargetStatus): void {
    showNotRunning(targetNotRunning(t));
  }

  /// The first poll state that includes the target: draw the page.
  function firstDraw(t: TargetStatus): void {
    body.hidden = false;
    void loadAnalysts(t.metrics);
    void loadSignals();
    void loadUptime();
    if (t.kind === "heartbeat") void loadPingCard();

    if (t.metrics.length === 0) {
      content.appendChild(emptyState("No metrics are registered, so there is no history to show."));
      return;
    }

    const { index, note } = defaultMetric(t, requested);
    if (note) {
      fallbackNote.textContent = note;
      fallbackNote.hidden = false;
    }
    buildCards(t);
    for (let i = 0; i < slots.length; i++) paintCard(slots[i], t.metrics[i]);
    selectMetric(slots[index].key, false);
    void loadTargetIncidents();
  }

  /// A later tick: repaint the header and every card, keeping the
  /// selection, and redraw the detail from the new status. The history and
  /// the chart are read again only when the selected metric has a new probe
  /// (and, for the chart, when it is empty or a bucket has passed).
  function update(t: TargetStatus): void {
    const keys = t.metrics.map(metricKey);
    if (keys.length !== slots.length || keys.some((k, i) => k !== slots[i].key)) {
      // The target's metrics changed (its configuration was edited).
      buildCards(t);
      if (selectedKey === null || !keys.includes(selectedKey)) {
        for (let i = 0; i < slots.length; i++) paintCard(slots[i], t.metrics[i]);
        if (slots.length > 0) selectMetric(slots[defaultMetric(t, null).index].key, false);
        return;
      }
    }
    for (let i = 0; i < slots.length; i++) paintCard(slots[i], t.metrics[i]);
    const m = t.metrics.find((x) => metricKey(x) === selectedKey);
    if (m) {
      chartMetric = m;
      showDetail(m);
      if (historyRefreshDue(historyLoadedProbeAt, m.last_probe_at)) void refreshHistory(m);
      if (
        chartRefreshDue({
          loadedProbeAt: chartLoadedProbeAt,
          probeAt: m.last_probe_at,
          drawnPoints: drawnSeries?.series.points.length ?? 0,
          bucketSecs: drawnSeries?.series.bucket_secs ?? 0,
          fetchedAtMs: chartFetchedAtMs,
          nowMs: Date.now(),
          sampleSeen: chartSample !== null && m.samples[chartSample] !== undefined,
        })
      ) {
        void refreshChart(m);
      }
    }
  }

  let drawn = false;
  /// Whether the last tick was stale: the next good one is a recovery.
  let wasStale = false;

  /// A recovery: every first load whose last attempt failed (most likely
  /// while BEACON did not answer) is tried once more, and its banner goes
  /// when it succeeds. After that, the usual schedules; no polling here.
  function retryFailed(): void {
    if (failed.chart) void loadChart();
    if (failed.history && chartMetric) void loadHistory(chartMetric);
    if (failed.signals) void loadSignals();
    if (failed.analysts && target) void loadAnalysts(target.metrics);
    if (checkUptimeError !== null) void loadUptime();
    if (failed.ping) void loadPingCard();
  }

  /// One tick of the shared poll. A failed tick keeps the last cards under
  /// the app's "Can't reach BEACON" notice (app-notices.ts) and reloads
  /// neither the silences nor the uptime, so nothing here repeats it; the
  /// next good tick reads them again. "No target named" waits for a
  /// successful poll that lacks it.
  function onPoll(state: PollState): void {
    if (!live) return;
    const recovered = wasStale && !state.stale;
    wasStale = state.stale;
    if (!state.stale) void silenceControls.refresh();
    allTargets = state.targets;
    const t = state.targets?.find((x) => x.name === name) ?? null;

    if (!t) {
      if (!state.stale && state.targets !== null) {
        showNotRunning(null);
        banner.textContent = `No target named "${name}".`;
        banner.hidden = false;
        body.hidden = true;
      }
      return;
    }

    banner.textContent = "";
    banner.hidden = true;
    target = t;
    paintHeader(t);
    paintNotRunning(t);
    if (!state.stale) void loadTargetUptime();
    if (!drawn) {
      drawn = true;
      firstDraw(t);
    } else {
      body.hidden = false;
      update(t);
      if (recovered) retryFailed();
    }
  }

  const unsubscribe = appPoller().subscribe(onPoll);

  let currentStop = (): void => {
    live = false;
    unsubscribe();
    silenceControls.stop();
    window.removeEventListener("resize", onResize);
    clearTimeout(resizeTimer);
  };
  return () => currentStop();
}

/// Build one labeled text input and return both the wrapping element and the
/// input itself.
function field(
  label: string,
  name: string,
  opts: { type?: string; required?: boolean; placeholder?: string; value?: string } = {},
): { wrapper: HTMLDivElement; input: HTMLInputElement } {
  const wrapper = document.createElement("div");
  wrapper.className = "field";

  const labelEl = document.createElement("label");
  labelEl.textContent = label;
  labelEl.htmlFor = `field-${name}`;
  wrapper.appendChild(labelEl);

  const row = document.createElement("div");
  row.className = "field-row";

  const input = document.createElement("input");
  input.id = `field-${name}`;
  input.name = name;
  input.type = opts.type ?? "text";
  if (opts.required) input.required = true;
  if (opts.placeholder) input.placeholder = opts.placeholder;
  if (opts.value) input.value = opts.value;
  row.appendChild(input);

  wrapper.appendChild(row);

  return { wrapper, input };
}

/// One "What stands behind it" field: its input, the note it is described
/// by (when it has one) and its error line.
interface ScopeField {
  input: HTMLInputElement;
  noteId: string | null;
  error: HTMLParagraphElement;
}

/// The "What stands behind it" group: `[target.scope]`'s four keys as text
/// fields, under a heading that labels the section and a note saying what
/// the scope is for. No field has a default, so each placeholder says the
/// kind of value. The two lists are typed separated by commas.
function scopeGroup(): { section: HTMLElement; fields: Record<keyof ScopeText, ScopeField> } {
  const section = document.createElement("section");
  section.className = "advanced-group scope-group";
  const heading = document.createElement("h3");
  heading.id = "advanced-heading-scope";
  heading.textContent = "What stands behind it";
  const scopeBadge = document.createElement("span");
  scopeBadge.className = "cause-pill scope-badge";
  scopeBadge.textContent = "Cause Verifier";
  section.setAttribute("aria-labelledby", heading.id);
  const about = document.createElement("p");
  about.className = "note scope-about";
  about.textContent =
    "Link a Proxmox guest, systemd unit, or Docker container so BEACON explains why an outage happened.";
  const body = document.createElement("div");
  body.className = "form-grid-2";
  section.append(scopeBadge, heading, about, body);

  const add = (label: string, name: string, placeholder: string, note: string | null): ScopeField => {
    const f = field(label, name, { placeholder });
    let noteId: string | null = null;
    if (note !== null) {
      const noteEl = document.createElement("p");
      noteEl.className = "note";
      noteEl.id = `${f.input.id}-note`;
      noteEl.textContent = note;
      f.input.setAttribute("aria-describedby", noteEl.id);
      f.wrapper.appendChild(noteEl);
      noteId = noteEl.id;
    }
    const error = fieldError(f.input.id);
    f.wrapper.appendChild(error);
    body.appendChild(f.wrapper);
    return { input: f.input, noteId, error };
  };
  const fields = {
    guest: add(
      "Proxmox guest",
      "scope-guest",
      "node/ct or vm/id, e.g. pve1/ct/101",
      "Read from Proxmox. Needs [evidence.proxmox] in beacon.toml and BEACON_PROXMOX_TOKEN; without them it is saved but cannot be checked.",
    ),
    node: add(
      "Proxmox node",
      "scope-node",
      "node name, e.g. pve1",
      "Read from Proxmox for host CPU, memory and disk telemetry. Set either guest or node, not both.",
    ),
    exporter: add(
      "Host target with the exporter",
      "scope-exporter",
      "a host target's name, e.g. media-ct",
      "The host target whose exporter reports the units and containers below. It needs its exporter URL set.",
    ),
    units: add("systemd units", "scope-units", "e.g. media.service, mosquitto.service", null),
    containers: add("Docker containers", "scope-containers", "e.g. media, mosquitto", null),
  };
  return { section, fields };
}

/// Show `text` under a scope field, or clear it when `text` is null. A
/// field with a note stays described by it, with the error after it.
function showScopeError(f: ScopeField, text: string | null): void {
  showFieldError(f.input, f.error, text);
  if (f.noteId === null) return;
  f.input.setAttribute("aria-describedby", text === null ? f.noteId : `${f.noteId} ${f.error.id}`);
}

/// The "What to check" choice: a fieldset of three radios, Website (URL),
/// Host and Heartbeat, with the URL one checked.
function kindChoice(): { element: HTMLFieldSetElement; radios: Record<TargetKind, HTMLInputElement> } {
  const element = document.createElement("fieldset");
  element.className = "kind-choice";
  const legend = document.createElement("legend");
  legend.textContent = "What to check";
  element.appendChild(legend);

  const radio = (kind: TargetKind, text: string, desc: string): HTMLInputElement => {
    const option = document.createElement("div");
    option.className = "kind-option";
    const input = document.createElement("input");
    input.type = "radio";
    input.name = "kind";
    input.value = kind;
    input.id = `field-kind-${kind}`;
    const label = document.createElement("label");
    label.htmlFor = input.id;
    label.textContent = text;
    const hint = document.createElement("span");
    hint.className = "kind-desc";
    hint.textContent = desc;
    const textWrap = document.createElement("span");
    textWrap.className = "kind-text";
    textWrap.append(label, hint);
    option.append(input, textWrap);
    option.addEventListener("click", (e) => {
      if (e.target === input || e.target === label) return;
      input.checked = true;
      input.dispatchEvent(new Event("change", { bubbles: true }));
    });
    element.appendChild(option);
    return input;
  };
  const radios = {
    url: radio("url", "Website (URL)", "HTTP status, TLS expiry & page performance"),
    host: radio("host", "Host", "TCP port & Prometheus host metrics with disk forecasts"),
    heartbeat: radio("heartbeat", "Heartbeat (a job checks in)", "Cron jobs, backups & scheduled scripts"),
  };
  radios.url.checked = true;
  return { element, radios };
}

/// Each core tuning field's label, input type and the hint its placeholder
/// shows when `/api/settings` could not be read.
const CORE_FIELDS: Record<CoreKey, { label: string; number: boolean; hint: string }> = {
  timeout: { label: "Timeout", number: false, hint: "duration, e.g. 30s" },
  failure_threshold: { label: "Failure threshold", number: true, hint: "whole number, e.g. 3" },
  recovery_threshold: { label: "Recovery threshold", number: true, hint: "whole number, e.g. 2" },
  degraded_threshold: { label: "Degraded threshold", number: true, hint: "whole number, e.g. 3" },
  alert_cooldown: { label: "Alert cooldown", number: false, hint: "duration, e.g. 15m" },
};

/// One rendered part of a plugin's settings: its non-`interval` fields in
/// the plugin's own section, or its `interval` fields in Advanced.
interface SettingsPart {
  manifest: UiManifest;
  fields: SettingsField[];
  section: HTMLElement;
  handle: SettingsFormHandle;
}

/// Render the add/edit form, one card of fields under the page header.
/// `existingName` set means edit; unset means add.
///
/// The form reads top to bottom as what a person changes most: the name,
/// the kind and its address, then each applicable plugin's settings. The
/// tuning fields (timeout, the thresholds, alert cooldown) and every
/// plugin's `interval` sit in one closed Advanced disclosure at the end,
/// which opens by itself when anything in it is configured. Every field
/// follows lib/target-form.ts's one blank rule, and its placeholder shows
/// the default a blank field uses.
///
/// Advanced also holds "What stands behind it", the target's
/// `[target.scope]`, for a website and a host. It is sent whole by the same
/// rule (`scopeToSend`): untouched it is not sent, all five fields blank
/// removes a configured scope, and it is disabled and never sent while an
/// edit's configuration has not loaded. The server checks it; a refusal is
/// shown under the field it names as well as in the banner above Save.
export function renderTargetForm(root: HTMLElement, existingName?: string): void {
  root.innerHTML = "";

  const back = document.createElement("a");
  back.className = "btn btn-secondary";
  back.href = existingName ? `#/targets/${encodeURIComponent(existingName)}` : "#/";
  back.textContent = "Cancel";
  root.appendChild(pageHeader(existingName ? `Edit ${existingName}` : "Add target", { actions: [back] }));

  // The configuration-load notice only. A failed save is `saveError`, above
  // the Save button.
  const banner = bannerEl("error");
  root.appendChild(banner);

  const formCard = card({ className: "form-card" });
  const form = document.createElement("form");
  form.className = "target-form";
  formCard.appendChild(form);

  const nameField = field("Name", "name", { required: true, value: existingName ?? "" });
  // A website shows the URL field; a host, the Host and Port fields; a
  // heartbeat, no address at all (BEACON mints its token). The hidden kinds'
  // fields are never sent (see the submit handler).
  const choice = kindChoice();
  const urlField = field("URL", "url", {
    required: urlRequired(existingName, "url"),
    placeholder: "https://example.com/health",
  });
  const hostField = field("Host", "host", { placeholder: "db.internal or 10.0.0.5" });
  // Text, not a number input: a number input reads "abc" as "", which the
  // port check would then pass as blank.
  const portField = field("Port", "port", { placeholder: "optional, e.g. 5432" });
  portField.input.setAttribute("inputmode", "numeric");
  const urlErrorEl = fieldError(urlField.input.id);
  const hostErrorEl = fieldError(hostField.input.id);
  const portErrorEl = fieldError(portField.input.id);
  hostField.wrapper.appendChild(hostErrorEl);
  portField.wrapper.appendChild(portErrorEl);

  // The core tuning fields, in Advanced. Their placeholders start as hints
  // and become the daemon's defaults once `/api/settings` answers.
  const coreFields = {} as Record<CoreKey, { wrapper: HTMLDivElement; input: HTMLInputElement }>;
  for (const [key, spec] of Object.entries(CORE_FIELDS) as [CoreKey, (typeof CORE_FIELDS)[CoreKey]][]) {
    coreFields[key] = field(spec.label, key, { type: spec.number ? "number" : "text", placeholder: spec.hint });
  }

  // One note for every field, add or edit.
  const blankNote = document.createElement("p");
  blankNote.className = "note";
  blankNote.textContent = "A blank field uses the default shown.";

  // Shown when the loaded URL had credentials, a query or a fragment
  // removed: sending that redacted text back would lose them, so the URL is
  // only submitted when the operator changes it.
  const urlNote = document.createElement("p");
  urlNote.className = "note";
  urlNote.textContent = "credentials and query are hidden; leave the URL unchanged to keep them";
  urlNote.hidden = true;
  urlField.wrapper.appendChild(urlNote);
  const plainHttpHint = document.createElement("p");
  plainHttpHint.className = "note plain-http-hint";
  plainHttpHint.textContent =
    "Plain-HTTP target: TLS checks are skipped and security headers are advisory-only unless you explicitly require headers below.";
  plainHttpHint.hidden = true;
  urlField.wrapper.appendChild(plainHttpHint);
  urlField.wrapper.appendChild(urlErrorEl);

  // A heartbeat's address is the check-in URL BEACON makes, so it has no
  // field; this says where the URL comes from instead.
  const heartbeatNote = document.createElement("p");
  heartbeatNote.className = "note";
  heartbeatNote.hidden = true;

  form.appendChild(nameField.wrapper);
  form.appendChild(choice.element);
  form.appendChild(blankNote);
  form.appendChild(heartbeatNote);
  form.appendChild(urlField.wrapper);
  const hostPortGrid = document.createElement("div");
  hostPortGrid.className = "form-grid-2";
  hostPortGrid.append(hostField.wrapper, portField.wrapper);
  form.appendChild(hostPortGrid);

  // Per-plugin settings sections, rendered from each plugin's
  // UiManifest.settings_schema -- see settings-form.ts's module doc for why
  // this replaces hand-written fields (connect_timeout, degraded_above,
  // expect_status used to live here as fixed inputs; they now live in
  // per-metric `settings` and are rendered generically for whatever plugin
  // declares them). Only the plugins whose `target_kinds` include the
  // chosen kind are shown, on the add form as on the edit form: a host's
  // network settings can be set as it is created, and a website never
  // shows settings that cannot apply to it. A plugin's `interval` fields
  // go in Advanced, under its nav label.
  const settingsForms: SettingsPart[] = [];
  const settingsSection = document.createElement("div");
  form.appendChild(settingsSection);

  const advanced = document.createElement("details");
  advanced.className = "advanced";
  const advancedSummary = document.createElement("summary");
  advancedSummary.textContent = "Advanced";
  advanced.appendChild(advancedSummary);
  // What stands behind the target, first in Advanced.
  const scope = scopeGroup();
  const scopeKeys = Object.keys(scope.fields) as (keyof ScopeText)[];
  advanced.appendChild(scope.section);
  for (const key of Object.keys(CORE_FIELDS) as CoreKey[]) advanced.appendChild(coreFields[key].wrapper);
  const intervalSection = document.createElement("div");
  advanced.appendChild(intervalSection);
  form.appendChild(advanced);

  const saveError = saveBanner();
  form.appendChild(saveError);

  const actions = document.createElement("div");
  actions.className = "form-actions";
  // The form's own submit button: Enter in any field saves.
  const submit = button(existingName ? "Save" : "Add target", "primary");
  submit.type = "submit";
  actions.appendChild(submit);
  form.appendChild(actions);

  root.appendChild(formCard);

  // The target as configured, once loaded. `null` until then, or when the
  // load failed: every blank field is then left out of the save, so nothing
  // the form never saw is removed.
  let loaded: TargetConfigView | null = null;
  let kind: TargetKind = "url";
  let probeSeq = 0;
  const probedHosts = new Set<string>();
  let urlProbeSeq = 0;
  const probedUrls = new Set<string>();

  /// Attach the URL redirect discovery action row, inline approval callout,
  /// and confirmation note under the Website URL field.
  function attachUrlRedirectCheck(): { clear: () => void } {
    const fieldRow = urlField.wrapper.querySelector<HTMLElement>(".field-row");
    if (fieldRow === null) return { clear: () => {} };

    const actionRow = document.createElement("div");
    actionRow.className = "url-action-row";
    const checkButton = button("Check URL", "secondary");
    actionRow.appendChild(checkButton);

    const notice = document.createElement("div");
    notice.className = "url-redirect-notice";
    notice.setAttribute("aria-live", "polite");
    notice.hidden = true;

    const noticeMessage = document.createElement("p");
    noticeMessage.className = "url-redirect-message";
    const noticeActions = document.createElement("div");
    noticeActions.className = "url-redirect-actions";
    notice.append(noticeMessage, noticeActions);

    const statusNote = document.createElement("p");
    statusNote.className = "url-probe-status";
    statusNote.setAttribute("aria-live", "polite");
    statusNote.hidden = true;

    fieldRow.insertAdjacentElement("afterend", actionRow);
    actionRow.insertAdjacentElement("afterend", notice);
    notice.insertAdjacentElement("afterend", statusNote);

    function setStatus(text: string): void {
      statusNote.textContent = text;
      statusNote.hidden = text === "";
    }

    function hideNotice(): void {
      notice.hidden = true;
      noticeMessage.textContent = "";
      noticeActions.replaceChildren();
    }

    function clear(): void {
      urlProbeSeq += 1;
      checkButton.disabled = false;
      hideNotice();
      setStatus("");
    }

    function showRedirect(response: UrlProbeResponse): void {
      if (response.location === null) return;
      const location = response.location;
      const statusText = response.status !== null ? `HTTP ${response.status}` : "HTTP 3xx";
      noticeMessage.textContent =
        `This URL redirects (${statusText}) to ${location}. ` +
        "By default BEACON treats redirects as Down unless you update the URL or follow redirects.";

      const useBtn = button(`Use ${location}`, "primary");
      useBtn.addEventListener("click", () => {
        urlField.input.value = location;
        urlField.input.dispatchEvent(new Event("input", { bubbles: true }));
        syncPlainHttpHint();
        hideNotice();
        setStatus(`Updated URL to ${location}`);
      });

      const followBtn = button("Follow redirects instead", "secondary");
      followBtn.addEventListener("click", () => {
        for (const part of settingsForms) {
          if (part.manifest.plugin_id !== "web-vitals") continue;
          for (const metricId of ["uptime", "perf"]) {
            const input = part.handle.element.querySelector<HTMLInputElement>(
              `input[name="${metricId}.follow_redirects"]`,
            );
            if (input !== null) {
              input.value = "5";
              input.dispatchEvent(new Event("input", { bubbles: true }));
            }
          }
        }
        hideNotice();
        setStatus("Set follow_redirects to 5 — keeping original URL");
      });

      const keepBtn = button("Keep as-is", "secondary");
      keepBtn.addEventListener("click", () => {
        hideNotice();
        setStatus("");
      });

      noticeActions.replaceChildren(useBtn, followBtn, keepBtn);
      setStatus("");
      notice.hidden = false;
    }

    async function runUrlProbe(explicit: boolean): Promise<void> {
      if (kind !== "url") return;
      const url = urlField.input.value.trim();
      if (!/^https?:\/\//i.test(url)) {
        if (explicit) {
          hideNotice();
          setStatus("Enter an http:// or https:// URL to check.");
        }
        return;
      }
      probedUrls.add(url);
      const seq = ++urlProbeSeq;
      checkButton.disabled = true;
      try {
        const response = await api.probeUrl(url);
        if (seq !== urlProbeSeq || kind !== "url") return;
        if (response.redirected && response.location !== null) {
          showRedirect(response);
        } else {
          hideNotice();
          if (explicit) {
            setStatus(
              response.status !== null
                ? `No redirect detected (HTTP ${response.status}).`
                : "Could not reach URL.",
            );
          } else {
            setStatus("");
          }
        }
      } catch {
        if (seq !== urlProbeSeq || kind !== "url") return;
        hideNotice();
        if (explicit) setStatus("Could not check URL.");
      } finally {
        if (seq === urlProbeSeq) checkButton.disabled = false;
      }
    }

    checkButton.addEventListener("click", () => {
      void runUrlProbe(true);
    });
    urlField.input.addEventListener("input", clear);
    urlField.input.addEventListener("blur", () => {
      if (kind !== "url") return;
      const url = urlField.input.value.trim();
      if (!/^https?:\/\//i.test(url) || probedUrls.has(url)) return;
      void runUrlProbe(false);
    });

    return { clear };
  }

  const urlRedirectCheck = attachUrlRedirectCheck();

  /// Attach the exporter auto-detect action row, status note and install hint
  /// under the host plugin's Exporter URL field.
  function attachExporterDetect(exporterInput: HTMLInputElement): void {
    const fieldWrapper = exporterInput.closest<HTMLElement>(".field");
    const fieldRow = exporterInput.closest<HTMLElement>(".field-row");
    if (fieldWrapper === null || fieldRow === null) return;

    const actionRow = document.createElement("div");
    actionRow.className = "exporter-action-row";
    const detectButton = button("Detect exporter", "secondary");
    actionRow.appendChild(detectButton);

    const statusNote = document.createElement("p");
    statusNote.className = "exporter-status";
    statusNote.setAttribute("aria-live", "polite");
    statusNote.hidden = true;

    const hintDetails = document.createElement("details");
    hintDetails.className = "exporter-hint";
    hintDetails.hidden = true;
    const hintSummary = document.createElement("summary");
    hintSummary.textContent =
      "No exporter found on :9100 or :9182 — how to enable CPU, RAM & Disk rings";
    hintDetails.appendChild(hintSummary);

    const hintBody = document.createElement("div");
    hintBody.className = "exporter-hint-body";
    const installLine = document.createElement("p");
    installLine.textContent = "Debian/Ubuntu: ";
    const installCode = document.createElement("code");
    installCode.textContent = "sudo apt install prometheus-node-exporter";
    installLine.appendChild(installCode);
    hintBody.appendChild(installLine);

    const systemdLine = document.createElement("p");
    systemdLine.textContent = "Enable service checks: ";
    const systemdCode = document.createElement("code");
    systemdCode.textContent =
      'echo \'ARGS="--collector.systemd"\' | sudo tee /etc/default/prometheus-node-exporter && sudo systemctl restart prometheus-node-exporter';
    systemdLine.appendChild(systemdCode);
    hintBody.appendChild(systemdLine);

    const dockerLine = document.createElement("p");
    dockerLine.textContent = "BEACON host itself: ";
    const dockerCode = document.createElement("code");
    dockerCode.textContent = "docker compose --profile host-metrics up -d";
    dockerLine.appendChild(dockerCode);
    hintBody.appendChild(dockerLine);

    const recheckButton = button("Re-check", "secondary");
    hintBody.appendChild(recheckButton);
    hintDetails.appendChild(hintBody);

    fieldRow.insertAdjacentElement("afterend", actionRow);
    actionRow.insertAdjacentElement("afterend", statusNote);
    statusNote.insertAdjacentElement("afterend", hintDetails);

    function setStatus(text: string): void {
      statusNote.textContent = text;
      statusNote.hidden = text === "";
    }

    function detectedText(response: ExporterProbeResponse): string {
      const windows = response.platform === "windows_exporter";
      const port = windows ? ":9182" : ":9100";
      const name = windows ? "windows_exporter" : "node_exporter";
      if (response.has_services) {
        const collector = windows ? "service collector active" : "systemd collector active";
        return `Detected ${name} on ${port} (${collector})`;
      }
      const hint = windows
        ? "enable the service collector for service checks"
        : "add --collector.systemd for service checks";
      return `Detected ${name} on ${port} (${hint})`;
    }

    async function runProbe(explicit: boolean): Promise<void> {
      const host = hostField.input.value.trim();
      if (host === "") {
        if (explicit) setStatus("Enter a host to detect its exporter.");
        return;
      }
      probedHosts.add(host);
      const seq = ++probeSeq;
      detectButton.disabled = true;
      recheckButton.disabled = true;
      try {
        const response = await api.probeExporter(host);
        if (seq !== probeSeq) return;
        if (response.found && response.url !== null) {
          if (explicit || exporterInput.value.trim() === "") {
            exporterInput.value = response.url;
            exporterInput.dispatchEvent(new Event("input", { bubbles: true }));
          }
          hintDetails.hidden = true;
          hintDetails.open = false;
          setStatus(detectedText(response));
        } else {
          setStatus("");
          hintDetails.hidden = false;
        }
      } catch {
        if (seq !== probeSeq) return;
        setStatus("Could not probe exporter.");
      } finally {
        if (seq === probeSeq) {
          detectButton.disabled = false;
          recheckButton.disabled = false;
        }
      }
    }

    detectButton.addEventListener("click", () => {
      void runProbe(true);
    });
    recheckButton.addEventListener("click", () => {
      void runProbe(true);
    });
    hostField.input.addEventListener("input", () => {
      probeSeq += 1;
      detectButton.disabled = false;
      recheckButton.disabled = false;
    });
    hostField.input.addEventListener("blur", () => {
      if (kind !== "host") return;
      const host = hostField.input.value.trim();
      if (host === "" || exporterInput.value.trim() !== "" || probedHosts.has(host)) return;
      void runProbe(false);
    });
  }
  /// The settings parts of the plugins that can apply to the chosen kind.
  function applicableSettings(): SettingsPart[] {
    const applicable = new Set(manifestsFor(kind, settingsForms.map((s) => s.manifest)));
    return settingsForms.filter((s) => applicable.has(s.manifest));
  }

  /// The configured values of the fields Advanced shows for this kind:
  /// `null` or `undefined` for each one not set.
  function advancedValues(): unknown[] {
    const core = [
      kind === "heartbeat" ? null : (loaded?.scope ?? null),
      ...coreFieldsFor(kind).map((k) => loaded?.[k] ?? null),
    ];
    const intervals = applicableSettings()
      .filter((s) => s.section.parentElement === intervalSection)
      .flatMap((s) => s.fields.map((f) => loaded?.settings[s.manifest.plugin_id]?.[f.metric_id]?.[f.key]));
    return [...core, ...intervals];
  }

  function syncPlainHttpHint(): void {
    const isPlainHttp = kind === "url" && /^http:\/\//i.test(urlField.input.value.trim());
    plainHttpHint.hidden = !isPlainHttp;
  }

  /// Show the chosen kind's fields and settings, and hide the other's.
  function applyKind(): void {
    choice.radios[kind].checked = true;
    urlField.wrapper.hidden = kind !== "url";
    hostField.wrapper.hidden = kind !== "host";
    portField.wrapper.hidden = kind !== "host";
    urlField.input.required = urlRequired(existingName, kind, loaded?.kind);
    hostField.input.required = kind === "host";
    if (kind !== "url") urlRedirectCheck.clear();
    syncPlainHttpHint();
    heartbeatNote.hidden = kind !== "heartbeat";
    // An edit of a heartbeat target keeps its token, so its URL too.
    heartbeatNote.textContent =
      loaded?.kind === "heartbeat"
        ? "This target keeps its check-in URL. Its page shows it."
        : "BEACON makes a secret check-in URL for this target when you save.";
    // A core field that cannot apply to this kind is hidden and disabled,
    // and never sent.
    const core = coreFieldsFor(kind);
    for (const key of Object.keys(CORE_FIELDS) as CoreKey[]) {
      const on = core.includes(key);
      coreFields[key].wrapper.hidden = !on;
      coreFields[key].input.disabled = !on;
    }
    // A heartbeat is never diagnosed, so it shows no scope; hidden and
    // disabled, a configured one is not sent and so is kept. An edit's
    // fields also stay disabled until its configuration has loaded: blank
    // fields the form never filled must not read as "no scope".
    const scopeOn = kind !== "heartbeat";
    scope.section.hidden = !scopeOn;
    for (const key of scopeKeys) {
      scope.fields[key].input.disabled = !scopeOn || (existingName !== undefined && loaded === null);
    }
    const shown = applicableSettings();
    // A hidden section is also disabled: its inputs are then out of the
    // browser's constraint validation, so another kind's out-of-range value
    // cannot refuse the submit before the submit handler runs.
    for (const s of settingsForms) {
      const on = shown.includes(s);
      s.section.hidden = !on;
      s.handle.setEnabled(on);
    }
    // An override is never hidden: Advanced opens when anything it shows
    // for this kind is configured. It never closes by itself.
    if (advancedOpen(advancedValues())) advanced.open = true;
  }

  choice.element.addEventListener("change", () => {
    kind = choice.radios.heartbeat.checked ? "heartbeat" : choice.radios.host.checked ? "host" : "url";
    applyKind();
  });
  urlField.input.addEventListener("input", syncPlainHttpHint);
  applyKind();

  // The daemon's defaults, for the core fields' placeholders. Best effort:
  // a failure, a 401 included, leaves the hints, and never blocks the form
  // or prompts for a token.
  void (async () => {
    let defaults: DefaultsView;
    try {
      defaults = (await api.settings()).defaults;
    } catch {
      return;
    }
    for (const key of Object.keys(CORE_FIELDS) as CoreKey[]) {
      coreFields[key].input.placeholder = defaultPlaceholder(defaults[key], CORE_FIELDS[key].hint);
    }
  })();

  // One load for the tuning fields, the address and the plugin settings,
  // from the target's own section rather than resolved values: an override
  // the section does not set stays blank, so saving never writes a default
  // into beacon.toml as if the operator had chosen it. The add form loads
  // only the manifests.
  void (async () => {
    let config: TargetConfigView | null = null;
    if (existingName) {
      try {
        config = await withAuth(
          root,
          () => api.targetConfig(existingName),
          () => renderTargetForm(root, existingName),
        );
        if (config === null) return; // withAuth is showing the token prompt.
      } catch (e) {
        const message = e instanceof ApiError ? e.message : "unknown error";
        banner.textContent =
          `Could not load this target's configuration: ${message}. ` +
          "Blank fields keep their current values on save.";
        banner.hidden = false;
      }
    }

    if (config) {
      loaded = config;
      urlField.input.value = config.url;
      urlNote.hidden = !config.url_redacted;
      const fill = (f: { input: HTMLInputElement }, v: string | number | null) => {
        if (v !== null) f.input.value = String(v);
      };
      fill(hostField, config.host);
      fill(portField, config.port);
      for (const key of Object.keys(CORE_FIELDS) as CoreKey[]) fill(coreFields[key], config[key]);
      const configuredScope = scopeText(config.scope);
      for (const key of scopeKeys) scope.fields[key].input.value = configuredScope[key];
      // An edit opens on the target's own kind.
      kind = config.kind === "host" || config.kind === "heartbeat" ? config.kind : "url";
      applyKind();
    }

    let manifests: UiManifest[] | null;
    try {
      manifests = await withAuth(root, () => api.plugins(), () => renderTargetForm(root, existingName));
    } catch {
      return; // Non-fatal: the rest of the form still works.
    }
    if (manifests === null) return; // withAuth is showing the token prompt.

    const current: SettingsValues = config?.settings ?? {};
    for (const manifest of manifests) {
      const main = manifest.settings_schema.filter((f) => f.key !== "interval");
      const intervals = manifest.settings_schema.filter((f) => f.key === "interval");
      const values = current[manifest.plugin_id] ?? {};

      if (main.length > 0) {
        const section = document.createElement("section");
        section.className = "plugin-settings";
        const heading = document.createElement("h2");
        heading.id = `settings-heading-${manifest.plugin_id}`;
        heading.textContent = `${manifest.nav_label} settings`;
        section.setAttribute("aria-labelledby", heading.id);
        section.appendChild(heading);
        const handle = renderSettingsForm(manifest.plugin_id, main, values, { headingLevel: 3, idPrefix: "main" });
        section.appendChild(handle.element);
        settingsSection.appendChild(section);
        settingsForms.push({ manifest, fields: main, section, handle });
        if (manifest.plugin_id === "host") {
          const exporterInput = handle.element.querySelector<HTMLInputElement>(
            "#settings-schema-field-exporter-url",
          );
          if (exporterInput !== null) attachExporterDetect(exporterInput);
        }
        if (manifest.plugin_id === "web-vitals") {
          const headersHeading = section.querySelector("#metric-heading-main-web-vitals-headers");
          if (headersHeading) headersHeading.insertAdjacentElement("afterend", plainHttpHint);
        }
      }

      if (intervals.length > 0) {
        const group = document.createElement("section");
        group.className = "advanced-group";
        const heading = document.createElement("h3");
        heading.id = `advanced-heading-${manifest.plugin_id}`;
        heading.textContent = manifest.nav_label;
        group.setAttribute("aria-labelledby", heading.id);
        group.appendChild(heading);
        const handle = renderSettingsForm(manifest.plugin_id, intervals, values, {
          headingLevel: 4,
          idPrefix: "advanced",
        });
        group.appendChild(handle.element);
        intervalSection.appendChild(group);
        settingsForms.push({ manifest, fields: intervals, section: group, handle });
      }
    }
    applyKind();
  })();

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    // A save in flight: Save is off, and Enter in a field sends nothing.
    if (submit.disabled) return;
    // Cleared before anything else, and a failure is shown a task later
    // (showSaveFailure), so a failure that repeats is a change of text and
    // is announced again, and no old message outlives a new try.
    clearSaveBanner(saveError);
    void (async () => {
      const body: TargetInput = { name: nameField.input.value.trim() };
      for (const [f, el] of [
        [urlField, urlErrorEl],
        [hostField, hostErrorEl],
        [portField, portErrorEl],
      ] as const) {
        showFieldError(f.input, el, null);
      }
      for (const key of scopeKeys) showScopeError(scope.fields[key], null);
      if (kind === "url") {
        // A new target always sends its URL. An edit sends it only when it
        // is not blank and differs from the loaded (possibly redacted)
        // text; omitted, the server keeps the configured URL with its
        // credentials, across a rename too. No host or port is sent.
        const url = existingName
          ? urlToSend(loaded?.url ?? null, urlField.input.value)
          : urlField.input.value.trim();
        if ((url === undefined || url === "") && urlRequired(existingName, kind, loaded?.kind)) {
          showFieldError(urlField.input, urlErrorEl, "enter the URL to check");
          return;
        }
        if (url !== undefined) body.url = url;
      } else if (kind === "heartbeat") {
        // A heartbeat sends no address: a create mints its token, and an
        // edit of a heartbeat keeps it.
        body.heartbeat = true;
      } else {
        // A host always sends its host, and its port by the blank rule: a
        // typed port; `null` for a configured port left blank, which
        // removes it; else nothing, which keeps whatever is configured. No
        // URL is sent.
        const hostProblem = hostError(hostField.input.value);
        const portProblem = portError(portField.input.value);
        showFieldError(hostField.input, hostErrorEl, hostProblem);
        showFieldError(portField.input, portErrorEl, portProblem);
        if (hostProblem !== null || portProblem !== null) return;
        body.host = hostField.input.value.trim();
        const port = blankRule(portField.input.value, loaded?.port ?? null, Number);
        if (port !== undefined) body.port = port;
      }

      // "What stands behind it", whole, by the same rule: not sent when
      // untouched, hidden (a heartbeat) or never loaded, so the configured
      // scope is kept; `null` when every field of a configured scope was
      // blanked, which removes it.
      if (kind !== "heartbeat") {
        const typed = {} as ScopeText;
        for (const key of scopeKeys) typed[key] = scope.fields[key].input.value;
        const configured = existingName !== undefined && loaded === null ? undefined : (loaded?.scope ?? null);
        const sent = scopeToSend(typed, configured);
        if (sent !== undefined) body.scope = sent;
      }

      // The core fields this kind shows, by the blank rule. A field the
      // kind hides is not sent, so its configured value is kept.
      const text = (s: string): string => s;
      for (const key of coreFieldsFor(kind)) {
        const raw = coreFields[key].input.value;
        if (key === "timeout" || key === "alert_cooldown") {
          const value = blankRule(raw, loaded?.[key] ?? null, text);
          if (value !== undefined) body[key] = value;
        } else {
          const value = blankRule(raw, loaded?.[key] ?? null, Number);
          if (value !== undefined) body[key] = value;
        }
      }

      // Collect every shown plugin settings part; a hidden one (another
      // kind's plugin) is neither checked nor sent. A validation failure
      // in any one of them aborts the whole submit -- partial application
      // (some plugins' settings saved, others silently dropped because they
      // failed validation) would be a worse failure mode than just not
      // saving until every field is valid.
      // Only changed values and blanked configured keys are sent
      // (settingsPatch): a value left as loaded is not rewritten.
      const shown = applicableSettings();
      if (shown.length > 0) {
        const edited: SettingsValues = {};
        const nulls: Array<[string, string, string]> = [];
        let settingsOk = true;
        for (const { manifest, handle } of shown) {
          const collected = handle.collect();
          if (collected === null) {
            settingsOk = false;
            continue;
          }
          for (const [metric, keys] of Object.entries(collected)) {
            const plugin = (edited[manifest.plugin_id] ??= {});
            plugin[metric] = { ...(plugin[metric] ?? {}), ...keys };
          }
          nulls.push(...handle.nulls());
        }
        if (!settingsOk) {
          showSaveFailure(saveError, "Fix the highlighted settings fields before saving.");
          return;
        }
        const patch = settingsPatch(loaded?.settings ?? {}, edited, nulls);
        if (patch !== null) body.settings = patch;
      }

      // Off while the write is in flight, until it ends or its 60 s pass.
      submit.disabled = true;
      try {
        const result = await withAuth(
          root,
          () => (existingName ? api.updateTarget(existingName, body) : api.addTarget(body)),
          () => renderTargetForm(root, existingName),
        );
        if (result === null) return; // withAuth is showing the token prompt.
        if (body.name !== existingName) {
          const poller = appPollerIfAny();
          if (poller !== null) await poller.refresh();
        }
        window.location.hash = `#/targets/${encodeURIComponent(body.name)}`;
      } catch (e) {
        const message = e instanceof ApiError ? e.message : "unknown error";
        // No answer in time: it may have been saved, so not "Could not",
        // and no field is wrong.
        const unanswered = e instanceof UnansweredWriteError;
        showSaveFailure(saveError, unanswered ? message : `Could not save target: ${message}`);
        // The server is the scope's validator: its words go under the
        // field they are about, and Advanced opens so they are seen.
        const refusal = e instanceof ApiError && !unanswered && kind !== "heartbeat" ? scopeRefusal(message) : null;
        if (refusal !== null) {
          showScopeError(scope.fields[refusal.field], refusal.text);
          advanced.open = true;
        }
      } finally {
        submit.disabled = false;
      }
    })();
  });
}
