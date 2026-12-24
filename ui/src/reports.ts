// The Reports page (`#/reports`): a month picker, one row per target with
// its uptime, downtime, incidents, MTTR and longest incident, the target's
// per-metric rows behind a disclosure, and a CSV of the same figures.
//
// Rationale: a report answers "how did we do last month?" for someone who
// will hand it on, so it is a plain table that reads the same on screen, in
// print and in a spreadsheet. What each figure reads as, the month bounds
// (the operator's local midnights) and the CSV live in lib/reports.ts with
// tests; this module only draws them. The page makes one request per month
// chosen and never polls: a finished month does not change. A newer choice
// supersedes an older request still in flight (a request counter), so a
// slow answer for September can never draw under "August". The CSV is built
// from the report on screen, so it always matches what the operator sees,
// and is handed over through a Blob URL on a temporary `<a download>`
// (nothing assigns markup, for the strict CSP). Metric rows sit in their
// own `<tbody hidden>`, which print styles open, so the browser's Print
// gives the whole report. A 401 goes through withAuth and stops the page
// until a token is entered, which rebuilds it.

import { api, ApiError, type ReportResponse } from "./api";
import { appPollerIfAny } from "./app";
import { withAuth } from "./auth";
import { banner } from "./components/banner";
import { button } from "./components/button";
import { card } from "./components/card";
import { emptyState } from "./components/empty-state";
import { pageHeader } from "./components/page-header";
import { tableScroll } from "./components/table-scroll";
import { onRecovery } from "./lib/poll";
import {
  durationText,
  incidentsCell,
  type MonthOption,
  monthOptions,
  reportCsv,
  uptimeCell,
} from "./lib/reports";

/// The note under the picker: why an early month can read "No data".
const RETENTION_NOTE =
  "History older than the store's retention (90 days by default) has been pruned, so earlier months show No data.";

const COLUMNS = ["Target", "Uptime", "Downtime", "Incidents", "MTTR", "Longest"];

/// The figures a target row and a metric row share, as table text. With
/// nothing measured, downtime is unknown, not zero, so it reads "—" beside
/// "No data" rather than an all-clear "0 s".
function figureCells(r: {
  uptime_pct: number | null;
  down_secs: number;
  incidents: number;
  mttr_secs: number | null;
  longest_secs: number | null;
}): string[] {
  return [
    uptimeCell(r.uptime_pct),
    r.uptime_pct === null && r.down_secs === 0 ? durationText(null) : durationText(r.down_secs),
    incidentsCell(r.incidents),
    durationText(r.mttr_secs),
    durationText(r.longest_secs),
  ];
}

/// A row headed by `head` (a row header cell) followed by `cells`.
/// When `uptimePct` is given, adds a subtle inline uptime bar beside the
/// uptime percentage (empty aria-hidden element so cell textContent is unchanged).
function row(head: HTMLTableCellElement, cells: string[], uptimePct?: number | null): HTMLTableRowElement {
  const tr = document.createElement("tr");
  tr.appendChild(head);
  cells.forEach((text, idx) => {
    const td = document.createElement("td");
    if (idx === 0 && uptimePct !== undefined && uptimePct !== null && Number.isFinite(uptimePct)) {
      td.className = "report-uptime-cell";
      const bar = document.createElement("span");
      bar.className = "report-uptime-bar";
      bar.setAttribute("aria-hidden", "true");
      const fill = document.createElement("span");
      fill.className = "report-uptime-fill";
      fill.style.width = `${Math.min(Math.max(uptimePct, 0), 100).toFixed(1)}%`;
      bar.appendChild(fill);
      td.append(bar, document.createTextNode(text));
    } else {
      td.textContent = text;
    }
    tr.appendChild(td);
  });
  return tr;
}

function rowHeader(): HTMLTableCellElement {
  const th = document.createElement("th");
  th.scope = "row";
  return th;
}

/// The report table: a head, then per target a body holding its row and a
/// hidden body holding its metric rows, which the target's disclosure
/// button opens.
function reportTable(report: ReportResponse, month: MonthOption): HTMLTableElement {
  const table = document.createElement("table");
  table.className = "report-table";

  const caption = document.createElement("caption");
  caption.textContent = `Report for ${month.label}`;
  table.appendChild(caption);

  const head = document.createElement("thead");
  const headRow = document.createElement("tr");
  for (const name of COLUMNS) {
    const th = document.createElement("th");
    th.scope = "col";
    th.textContent = name;
    headRow.appendChild(th);
  }
  head.appendChild(headRow);
  table.appendChild(head);

  report.targets.forEach((t, i) => {
    const metricsId = `report-${i}-metrics`;

    const toggle = document.createElement("button");
    toggle.type = "button";
    toggle.className = "disclosure";
    toggle.textContent = t.name;
    toggle.setAttribute("aria-expanded", "false");
    toggle.setAttribute("aria-controls", metricsId);

    const nameCell = rowHeader();
    nameCell.appendChild(toggle);
    const targetBody = document.createElement("tbody");
    targetBody.appendChild(row(nameCell, figureCells(t), t.uptime_pct));

    const metricsBody = document.createElement("tbody");
    metricsBody.className = "report-metrics";
    metricsBody.id = metricsId;
    metricsBody.hidden = true;
    for (const m of t.metrics) {
      const label = rowHeader();
      label.textContent = `${m.plugin} / ${m.metric}`;
      metricsBody.appendChild(row(label, figureCells(m)));
    }

    toggle.addEventListener("click", () => {
      const open = toggle.getAttribute("aria-expanded") !== "true";
      toggle.setAttribute("aria-expanded", String(open));
      metricsBody.hidden = !open;
    });

    table.append(targetBody, metricsBody);
  });
  return table;
}

/// Hand `text` to the browser as a download named `filename`.
function download(text: string, filename: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: "text/csv" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  a.hidden = true;
  document.body.appendChild(a);
  try {
    a.click();
  } finally {
    a.remove();
    URL.revokeObjectURL(url);
  }
}

/// Draw the Reports screen into `root`. Returns a disposer, as other screens do.
export function renderReports(root: HTMLElement): () => void {
  root.innerHTML = "";
  root.classList.add("reports");

  let live = true;
  /// Bumped per request; an answer for an older one is dropped.
  let seq = 0;
  /// The report on screen and the month it is for, for the CSV.
  let shown: { report: ReportResponse; month: MonthOption } | null = null;
  /// This page's teardown; a token entered at its prompt swaps in the
  /// rebuilt page's.
  /// A failed load waits for BEACON to answer again (onRecovery).
  let cancelRecovery = (): void => {};
  let stop = (): void => {
    live = false;
    cancelRecovery();
  };

  const months = monthOptions(new Date());

  root.appendChild(pageHeader("Reports"));

  // --- The picker, the CSV button and the retention note. ---
  const controls = document.createElement("div");
  controls.className = "report-controls";

  const field = document.createElement("div");
  field.className = "field";
  const label = document.createElement("label");
  label.htmlFor = "report-month";
  label.textContent = "Month";
  const select = document.createElement("select");
  select.id = "report-month";
  for (const m of months) {
    const option = document.createElement("option");
    option.value = m.key;
    option.textContent = m.label;
    select.appendChild(option);
  }
  field.append(label, select);

  const csv = button("Download CSV", "secondary");
  csv.disabled = true;
  const printBtn = button("Print / PDF", "secondary");
  printBtn.disabled = true;
  controls.append(field, csv, printBtn);
  root.appendChild(controls);

  const note = document.createElement("p");
  note.className = "report-note";
  note.textContent = RETENTION_NOTE;
  root.appendChild(note);

  // --- The body: loading, the table, the empty state or the error. ---
  const errorBanner = banner("error");
  const errorText = document.createElement("span");
  const retry = button("Retry", "secondary");
  errorBanner.append(errorText, retry);
  root.appendChild(errorBanner);

  const body = document.createElement("div");
  root.appendChild(body);

  function selected(): MonthOption {
    return months.find((m) => m.key === select.value) ?? months[0];
  }

  function showError(message: string): void {
    errorText.textContent = `Could not load the report: ${message}. `;
    errorBanner.hidden = false;
  }

  function hideError(): void {
    errorText.textContent = "";
    errorBanner.hidden = true;
  }

  function reportKpis(report: ReportResponse): HTMLElement {
    const measured = report.targets.filter((t) => t.uptime_pct !== null);
    const avgUptime =
      measured.length > 0
        ? uptimeCell(measured.reduce((sum, t) => sum + (t.uptime_pct ?? 0), 0) / measured.length)
        : "No data";
    const totalDown = report.targets.reduce((sum, t) => sum + t.down_secs, 0);
    const totalIncidents = report.targets.reduce((sum, t) => sum + t.incidents, 0);

    const strip = document.createElement("dl");
    strip.className = "report-kpis";
    for (const [k, v] of [
      ["Fleet average uptime", avgUptime],
      ["Total downtime", measured.length === 0 && totalDown === 0 ? "—" : durationText(totalDown)],
      ["Total incidents", incidentsCell(totalIncidents)],
    ] as const) {
      const box = card({ className: "report-kpi" });
      const dt = document.createElement("dt");
      dt.textContent = k;
      const dd = document.createElement("dd");
      dd.textContent = v;
      box.append(dt, dd);
      strip.appendChild(box);
    }
    return strip;
  }

  function draw(report: ReportResponse, month: MonthOption): void {
    if (report.targets.length === 0) {
      shown = null;
      body.replaceChildren(emptyState("No targets yet: add one to see reports."));
      return;
    }
    shown = { report, month };
    csv.disabled = false;
    printBtn.disabled = false;
    const tableCard = card({ className: "report-card" });
    tableCard.appendChild(tableScroll(reportTable(report, month)));
    body.replaceChildren(reportKpis(report), tableCard);
  }

  async function load(): Promise<void> {
    if (!live) return;
    const mine = ++seq;
    const month = selected();
    shown = null;
    csv.disabled = true;
    printBtn.disabled = true;
    hideError();
    body.replaceChildren(emptyState("Loading…"));

    let report: ReportResponse | null;
    try {
      report = await withAuth(root, () => api.reports(month.from, month.to), onTokenEntered);
    } catch (e) {
      if (!live || mine !== seq) return;
      if (!(e instanceof ApiError)) console.error("report fetch failed", e);
      body.replaceChildren();
      showError(e instanceof ApiError ? e.message : "unknown error");
      // Tried once more when the poll answers after failing; Retry stays.
      const poller = appPollerIfAny();
      if (poller !== null) {
        cancelRecovery();
        cancelRecovery = onRecovery(poller, () => live && mine === seq, () => void load());
      }
      return;
    }
    if (report === null) {
      // The token prompt replaced the page: stop until a token is in.
      live = false;
      return;
    }
    if (!live || mine !== seq) return;
    draw(report, month);
  }

  /// A token entered at this page's own prompt: rebuild the page.
  function onTokenEntered(): void {
    stop();
    stop = renderReports(root);
  }

  select.addEventListener("change", () => void load());
  retry.addEventListener("click", () => void load());
  csv.addEventListener("click", () => {
    if (shown === null) return;
    download(reportCsv(shown.report, shown.month), `beacon-report-${shown.month.key}.csv`);
  });
  printBtn.addEventListener("click", () => {
    window.print();
  });

  void load();
  return () => stop();
}
