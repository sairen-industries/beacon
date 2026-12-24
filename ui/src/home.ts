// The home screen (`#/`): a banner when alerts go nowhere, the silences
// strip, the health summary, one card per target with a problem (each with
// a 24 h sparkline), then the 24-hour timeline, the recent incidents, the
// warnings (every Degraded check) and the recent advisory signals.
//
// Rationale: an operator opens the home page to ask "is anything wrong right
// now, where, and since when?". The summary and the cards follow the app's
// one shared status poll (lib/poll.ts); their choices (the counts, which
// targets are problems, their order, links and wording) live in
// lib/home.ts with tests, so this module only draws them. Honesty rules:
// a stale poll keeps the last cards, dimmed, but never the all-clear (the
// app's notice above the screen, app-notices.ts, says BEACON cannot be
// reached, and silences are not reloaded meanwhile, so the strip adds no
// second message); while the app's notice reports BEACON's own trouble
// from `/api/ready` there is no all-clear either, and no "No target is
// down" (a store failure not yet told, lib/readiness.ts, withholds nothing); before any poll has
// answered nothing claims "no targets"; an all-clear needs every target
// up, since "not yet known" is not "up"; and a BEACON fault reads "not
// measured", never down (lib/status.ts). Cards are
// kept per target and repainted in place, so a card under the keyboard
// focus survives the 5 s poll. Sparklines are the worst metric's first
// declared sample over 24 h; a card whose trend cannot be drawn says why in
// words, and a failed fetch touches that card only.
//
// The timeline, incidents and signals are this screen's own calls. Their
// rollup, ticks and row wording live in lib/timeline.ts, lib/incidents.ts
// and lib/home.ts; timeline rows are worst first (lib/sidebar.ts's
// worstFirst) and bands sit in the response's own window, never the
// browser clock's. Incidents come before signals, and signals carry no
// state colour or icon, so an analyst's pattern is never read as a
// verdict. These sections and the sparklines load on mount, every minute,
// and at once when a poll shows a new `since` or fault (`changed`), so a
// new outage shows within one poll; a minute that passes while BEACON
// cannot be reached reloads nothing, and the first good poll catches up,
// so no section adds a failure beside the app's notice. Each section
// fails on its own: its banner says so and keeps the last data, and no
// other section blanks.
// Rows and links are kept and updated in place where they can be, so the
// minute's refresh does not throw away the keyboard focus.
//
// An incident the cause verifier diagnosed shows its cause under the
// row (lib/cause.ts has the wording), with the evidence and change events
// behind a closed Details. An unanswered clean stop offers Planned and Not
// planned; pressing one posts it, draws the row again from the API's
// answer and loads the incidents again at once. The server answers the
// whole stop (its follow-up group), so the reload takes the question off
// the stop's other incidents too, and, being the newest load, it
// supersedes one already in flight with the list from before the answer.
//
// Degraded is a warning, not a problem: it makes no card, and the Warnings
// card lists each Degraded check from the same poll (lib/home.ts's
// `warnings`), hidden when there are none. The alerts banner reads
// `/api/settings` once per load and shows only when that read succeeds and
// finds no webhook and no email (lib/notifiers.ts): a failed or refused
// read shows no banner and asks for no token, because it cannot say that
// alerts go nowhere, and the rest of the screen does not depend on it.
// Saving a channel on Settings and coming back loads the screen again, so
// the banner goes. The silences
// strip and "Silence all" come from ./silence-controls.ts, which owns their
// calls and messages. A 401 from any of these calls goes through withAuth
// and stops the screen until a token is entered, which rebuilds it.

import {
  type AnswerInput,
  api,
  ApiError,
  type IncidentCauseView,
  type IncidentView,
  type SampleView,
  type SeriesPointView,
  type SignalEntry,
  type SilenceView,
  type TargetStatus,
  type TimelineResponse,
  UnansweredWriteError,
  UnauthorizedError,
} from "./api";
import { withAuth } from "./auth";
import { banner as bannerEl } from "./components/banner";
import { button } from "./components/button";
import { card, setCardHighlight } from "./components/card";
import { emptyState } from "./components/empty-state";
import { pageHeader } from "./components/page-header";
import { sparkline } from "./components/sparkline";
import { statusIcon } from "./components/status-icon";
import { timelineBar } from "./components/timeline-bar";
import { alsoDownBadge, type Answer, type CauseLine, causeLabel, NO_SCOPE_EVIDENCE, primaryEvidence } from "./lib/cause";
import { targetHref } from "./lib/deeplink";
import { formatValue } from "./lib/format";
import {
  changed,
  type Problem,
  problems,
  quietText,
  signalLine,
  type SummaryCounts,
  summaryCounts,
  trendWindow,
  type Warning,
  warnings as warningsOf,
} from "./lib/home";
import { incidentLines } from "./lib/incidents";
import { alertsGoNowhere } from "./lib/notifiers";
import type { Poller, PollState } from "./lib/poll";
import { readinessNotice } from "./lib/readiness";
import { sidebarEntries, worstFirst } from "./lib/sidebar";
import { badgeText, silenceFor } from "./lib/silences";
import { STATUS_GLYPH, STATUS_ORDER, type StatusKind } from "./lib/status";
import { defaultSample } from "./lib/target-page";
import { timeSince } from "./lib/time";
import { hourTicks, rollup, timelineLabel } from "./lib/timeline";
import { createSilenceControls } from "./silence-controls";

/// How often the sparklines, timeline, incidents and signals refresh
/// without a state change.
const REFRESH_INTERVAL_MS = 60_000;

/// The signals shown at first, and after "Show more".
const SIGNALS_FIRST = 20;
const SIGNALS_MORE = 100;

/// A tick this close (a fraction of the window) to an edge aligns its label
/// inside the bar instead of centring it, so it never hangs past the edge.
const EDGE = 0.05;

const NO_READINGS = "No readings in the last 24 h";
/// One reading is a reading, but a line needs two.
const ONE_READING = "Not enough readings for a trend yet";
const TREND_FAILED = "Trend unavailable";

/// One sparkline's last fetch.
type Trend = { ok: true; points: SeriesPointView[]; from: number; to: number } | { ok: false };

/// One problem card, kept across polls.
interface Slot {
  element: HTMLAnchorElement;
  /// The name, metric lines, reason and badge.
  body: HTMLElement;
  /// The sparkline, or the words saying why there is none.
  trend: HTMLElement;
  /// What `body` was last drawn from.
  bodyDrawn: string;
  /// What `trend` was last drawn from.
  trendDrawn: [string | null, Trend | undefined] | null;
}

/// A section holding a card titled by a visible h2 that names the section,
/// with the section's own error banner above the card.
function titledSection(
  className: string,
  title: string,
): { section: HTMLElement; banner: HTMLElement; head: HTMLElement; body: HTMLElement } {
  const section = document.createElement("section");
  section.className = className;
  const banner = bannerEl("error");
  const body = card({ className: `${className}-card` });
  const head = document.createElement("div");
  head.className = "section-head";
  const heading = document.createElement("h2");
  heading.id = `home-${className}-heading`;
  heading.textContent = title;
  section.setAttribute("aria-labelledby", heading.id);
  head.appendChild(heading);
  body.appendChild(head);
  section.append(banner, body);
  return { section, banner, head, body };
}

/// A section named by an h2 that only a screen reader sees.
function namedSection(className: string, title: string): HTMLElement {
  const section = document.createElement("section");
  section.className = className;
  const heading = document.createElement("h2");
  heading.className = "visually-hidden";
  heading.id = `home-${className}-heading`;
  heading.textContent = title;
  section.setAttribute("aria-labelledby", heading.id);
  section.appendChild(heading);
  return section;
}

/// The sample a problem's sparkline charts: the one the target page's
/// chart opens on (defaultSample), so a plain-http site's headers card
/// charts csp, not an empty hsts. Undefined when none is declared.
function trendSample(p: Problem): SampleView | undefined {
  const name = defaultSample(p.worst);
  return p.worst.declared_samples.find((s) => s.name === name);
}

/// The sparkline request for a problem's worst metric, as a cache key;
/// null when the metric declares no samples.
function trendKey(p: Problem): string | null {
  const sample = trendSample(p)?.name;
  return sample === undefined ? null : JSON.stringify([p.target, p.worst.plugin, p.worst.metric, sample]);
}

/// The home screen in `root`, fed by the shared poll. Returns its teardown.
export function renderHome(root: HTMLElement, poller: Poller): () => void {
  root.innerHTML = "";
  root.classList.add("home");

  let live = true;
  let awaitingToken = false;
  /// The poll's latest state, or null before its first tick.
  let latest: PollState | null = null;
  /// The last fresh list, for `changed`.
  let previous: TargetStatus[] | null = null;
  let silences: SilenceView[] = [];
  /// The problems last drawn.
  let current: Problem[] = [];
  const slots = new Map<string, Slot>();
  const trends = new Map<string, Trend>();
  const loading = new Set<string>();

  /// A token entered at this screen's own prompt: rebuild the screen.
  function onTokenEntered(): void {
    currentStop();
    currentStop = renderHome(root, poller);
  }

  /// One of this screen's calls put the token prompt over it: stop.
  function onTokenPrompt(): void {
    awaitingToken = true;
    stopTimers();
  }

  const silenceControls = createSilenceControls(root, onTokenEntered, onTokenPrompt);
  silenceControls.onChange((next) => {
    silences = next;
    draw();
  });

  root.appendChild(pageHeader("Overview", { actions: [silenceControls.menu(null)] }));

  // Alerts go nowhere: filled once the settings read says so.
  const alertsBanner = bannerEl("warning");
  root.appendChild(alertsBanner);

  root.appendChild(silenceControls.strip());

  // --- The health summary: the target count, then a tile per kind. ---

  const summary = namedSection("summary", "Health summary");
  summary.hidden = true;
  const tileList = document.createElement("ul");
  tileList.className = "summary-tiles";
  summary.appendChild(tileList);
  root.appendChild(summary);

  /// Every tile, built once so the row never jumps; `null` is the total.
  const tiles = new Map<StatusKind | null, { element: HTMLLIElement; count: HTMLElement; label: HTMLElement }>();
  for (const kind of [null, ...STATUS_ORDER]) {
    const element = document.createElement("li");
    element.className = `summary-tile summary-${kind ?? "total"}`;
    const count = document.createElement("span");
    count.className = "summary-count";
    element.appendChild(count);
    if (kind !== null) {
      // The label names the state; the icon must not say it a second time.
      const icon = statusIcon(kind);
      icon.setAttribute("aria-hidden", "true");
      element.appendChild(icon);
    }
    const label = document.createElement("span");
    label.className = "summary-label";
    label.textContent = kind === null ? "targets" : STATUS_GLYPH[kind].label;
    element.appendChild(label);
    tileList.appendChild(element);
    tiles.set(kind, { element, count, label });
  }

  // --- The problem cards, or the all-clear, or why there are none. ---

  const problemsSection = namedSection("problems", "Targets that need attention");
  problemsSection.hidden = true;
  const grid = document.createElement("div");
  grid.className = "problem-grid";
  const allClear = card({ className: "all-clear" });
  allClear.hidden = true;
  // Filled only while shown: a hidden "No targets yet." is still text a
  // screen reader's browse mode or a copy could pick up.
  const noTargets = emptyState("");
  noTargets.hidden = true;
  const quiet = emptyState("");
  quiet.hidden = true;
  problemsSection.append(grid, allClear, noTargets, quiet);
  root.appendChild(problemsSection);

  // --- The 24-hour timeline: a row per target, ticks and a legend. ---

  const timeline = titledSection("timeline", "Last 24 hours");
  const timelineRows = document.createElement("div");
  timelineRows.className = "timeline-rows";
  // Two tick sets; style.css shows the 3-hourly one at 720 px and up and
  // the 6-hourly one below. Decorative: each bar says its times in words.
  // Each bar's right edge is "now" (the response's `to`), drawn as a line.
  const tickSets = [3, 6].map((step) => {
    const el = document.createElement("div");
    el.className = `timeline-ticks ticks-${step}h`;
    el.setAttribute("aria-hidden", "true");
    return { step, el };
  });
  const tickRow = document.createElement("div");
  tickRow.className = "timeline-tick-row";
  const tickSpacer = document.createElement("span");
  tickSpacer.className = "timeline-name-spacer";
  const tickHolder = document.createElement("div");
  tickHolder.className = "timeline-tick-holder";
  tickHolder.append(...tickSets.map((t) => t.el));
  const tickUptimeSpacer = document.createElement("span");
  tickUptimeSpacer.className = "timeline-uptime-spacer";
  tickRow.append(tickSpacer, tickHolder, tickUptimeSpacer);
  const legend = document.createElement("ul");
  legend.className = "timeline-legend";
  for (const kind of STATUS_ORDER) {
    const li = document.createElement("li");
    // The label names the state; the icon must not say it a second time.
    const icon = statusIcon(kind);
    icon.setAttribute("aria-hidden", "true");
    const label = document.createElement("span");
    label.className = "legend-label";
    label.textContent = STATUS_GLYPH[kind].label;
    li.append(icon, label);
    legend.appendChild(li);
  }
  const timelineEmpty = emptyState("");
  timelineEmpty.hidden = true;
  timeline.body.append(timelineRows, tickRow, timelineEmpty, legend);
  root.appendChild(timeline.section);

  // --- Incidents: the last 7 days, or 30. ---

  const incidents = titledSection("incidents", "Incidents");
  let incidentRange: "7d" | "30d" = "7d";
  const rangeToggle = button("Show 30 days", "secondary");
  rangeToggle.classList.add("incident-range");
  incidents.head.appendChild(rangeToggle);
  const incidentList = document.createElement("ul");
  incidentList.className = "incident-list";
  const incidentsEmpty = emptyState("");
  incidentsEmpty.hidden = true;
  incidents.body.append(incidentList, incidentsEmpty);
  root.appendChild(incidents.section);

  // --- Warnings: every Degraded check, from the poll. ---

  const warningsSection = titledSection("warnings", "Warnings");
  // Built from the shared poll, whose notice says when it is stale: no
  // fetch of its own, so no error banner of its own.
  warningsSection.banner.remove();
  warningsSection.section.hidden = true;
  const warningList = document.createElement("ul");
  warningList.className = "warning-list";
  warningsSection.body.appendChild(warningList);
  root.appendChild(warningsSection.section);

  // --- Signals: advisory, in plain text, never a verdict. ---

  const signals = titledSection("signals", "Advisory trends");
  signals.section.hidden = true;
  const advisory = document.createElement("p");
  advisory.className = "signals-note";
  advisory.textContent = "Automatically learned response-time baselines. Advisory only — never triggers downtime alerts.";
  signals.body.appendChild(advisory);
  let signalLimit = SIGNALS_FIRST;
  const signalList = document.createElement("ul");
  signalList.className = "signal-list";
  const signalsEmpty = emptyState("");
  signalsEmpty.hidden = true;
  const showMore = button("Show more", "secondary");
  showMore.classList.add("signals-more");
  showMore.hidden = true;
  signals.body.append(signalList, signalsEmpty, showMore);
  root.appendChild(signals.section);

  function drawSummary(counts: SummaryCounts): void {
    for (const [kind, tile] of tiles) {
      const n = kind === null ? counts.total : counts.byKind[kind];
      tile.count.textContent = String(n);
      tile.element.classList.toggle("zero", n === 0);
      if (kind === null) tile.label.textContent = n === 1 ? "target" : "targets";
    }
  }

  /// A fresh card for `target`.
  function newSlot(): Slot {
    const element = document.createElement("a");
    element.className = "card problem-card";
    const body = document.createElement("div");
    body.className = "problem-body";
    const trend = document.createElement("div");
    trend.className = "problem-trend";
    element.append(body, trend);
    return { element, body, trend, bodyDrawn: "", trendDrawn: null };
  }

  /// Find the ongoing diagnosed incident for `p`, if any, so Problem Cards
  /// surface Cause Verifier verdicts above the fold.
  function ongoingCauseFor(p: Problem): IncidentCauseView | null {
    if (incidentData === null) return null;
    const ongoing = incidentData.list.filter(
      (i) => i.kind === "incident" && i.ended_at === null && i.target === p.target && i.cause !== null,
    );
    if (ongoing.length === 0) return null;
    const exact = ongoing.find((i) => i.plugin === p.worst.plugin && i.metric === p.worst.metric);
    return (exact ?? ongoing[0]).cause;
  }

  /// Paint one card's name, metrics, reason, cause verdict and badge, when they changed.
  function paintBody(slot: Slot, p: Problem, now: Date): void {
    const held = silenceFor(p.target, silences);
    const badge = held === null ? null : badgeText(held, now);
    const cause = ongoingCauseFor(p);
    const verdict = cause === null ? null : causeLabel(cause);
    const pending = cause?.pending ?? false;
    const alsoDown = cause ? alsoDownBadge(cause.also_down, latest?.targets) : null;
    const evidence =
      cause?.evidence.find((line) => !line.startsWith("Also down: ") && !line.startsWith(NO_SCOPE_EVIDENCE)) ?? null;
    const key = JSON.stringify([p.kind, p.target, p.metrics.map((m) => m.text), p.reason, badge, verdict, pending, alsoDown, evidence]);
    if (key === slot.bodyDrawn) return;
    slot.bodyDrawn = key;
    slot.body.innerHTML = "";

    const head = document.createElement("div");
    head.className = "problem-head";
    head.appendChild(statusIcon(p.kind));
    const name = document.createElement("span");
    name.className = "problem-name";
    name.textContent = p.target;
    head.appendChild(name);
    if (held !== null && badge !== null) {
      const el = document.createElement("span");
      el.className = "badge silence-badge";
      el.textContent = badge;
      el.title =
        (held.target === null ? "Every target is silenced." : `${p.target} is silenced.`) +
        " Alarms are held until then, not dropped." +
        (held.reason ? ` Reason: ${held.reason}` : "");
      head.appendChild(el);
    }
    slot.body.appendChild(head);

    if (verdict !== null) {
      const causeStrip = document.createElement("div");
      causeStrip.className = "problem-cause";
      const pill = document.createElement("span");
      pill.className = pending ? "cause-pill cause-pill-pending" : "cause-pill";
      if (pending) pill.setAttribute("aria-busy", "true");
      pill.textContent = verdict;
      causeStrip.appendChild(pill);
      if (alsoDown !== null) {
        const tag = document.createElement("span");
        tag.className = alsoDown.recovered ? "cause-also-down cause-also-recovered" : "cause-also-down";
        tag.textContent = alsoDown.text;
        causeStrip.appendChild(tag);
      }
      slot.body.appendChild(causeStrip);
      if (evidence !== null) {
        const ev = document.createElement("p");
        ev.className = "problem-evidence";
        ev.textContent = evidence;
        slot.body.appendChild(ev);
      }
    }

    const list = document.createElement("ul");
    list.className = "problem-metrics";
    for (const m of p.metrics) {
      const li = document.createElement("li");
      li.className = "problem-metric";
      li.textContent = m.text;
      list.appendChild(li);
    }
    slot.body.appendChild(list);

    if (p.reason) {
      const reason = document.createElement("p");
      reason.className = "problem-reason";
      reason.textContent = p.reason;
      if (p.reasonTitle) reason.title = p.reasonTitle;
      slot.body.appendChild(reason);
    }
  }

  /// Paint one card's sparkline, or the words saying why there is none;
  /// empty while its first fetch is in flight.
  function paintTrend(slot: Slot, p: Problem): void {
    const key = trendKey(p);
    const trend = key === null ? undefined : trends.get(key);
    if (slot.trendDrawn !== null && slot.trendDrawn[0] === key && slot.trendDrawn[1] === trend) return;
    slot.trendDrawn = [key, trend];
    slot.trend.innerHTML = "";
    if (key === null) {
      slot.trend.textContent = NO_READINGS;
      return;
    }
    if (trend === undefined) return;
    if (!trend.ok) {
      slot.trend.textContent = TREND_FAILED;
      return;
    }
    // Named by the sample's label, as the target page's chart is; the raw
    // name only keys the /series request.
    const sample = trendSample(p);
    const label = sample?.label;
    const svg = sparkline(
      trend.points,
      trend.from,
      trend.to,
      `${p.worst.plugin} / ${p.worst.metric} ${label} over the last 24 h`,
    );
    if (svg !== null) {
      const lastPoint = trend.points[trend.points.length - 1];
      if (sample && lastPoint && Number.isFinite(lastPoint.avg)) {
        const meta = document.createElement("div");
        meta.className = "sparkline-meta";
        const nameSpan = document.createElement("span");
        nameSpan.textContent = sample.label;
        const valSpan = document.createElement("span");
        valSpan.className = "sparkline-latest";
        valSpan.textContent = formatValue(lastPoint.avg, sample.unit);
        meta.append(nameSpan, valSpan);
        slot.trend.append(meta, svg);
      } else {
        slot.trend.appendChild(svg);
      }
    } else {
      slot.trend.textContent = trend.points.length === 0 ? NO_READINGS : ONE_READING;
    }
  }

  /// Draw the cards for `list` in order, reusing each target's card.
  function drawCards(list: Problem[], now: Date): void {
    const seen = new Set<string>();
    list.forEach((p, i) => {
      seen.add(p.target);
      let slot = slots.get(p.target);
      if (slot === undefined) {
        slot = newSlot();
        slots.set(p.target, slot);
      }
      slot.element.href = p.href;
      setCardHighlight(slot.element, p.kind);
      paintBody(slot, p, now);
      paintTrend(slot, p);
      if (grid.children[i] !== slot.element) grid.insertBefore(slot.element, grid.children[i] ?? null);
    });
    for (const [name, slot] of slots) {
      if (seen.has(name)) continue;
      slot.element.remove();
      slots.delete(name);
    }
  }

  /// Draw the latest poll state and silences.
  function draw(): void {
    if (!live) return;
    const state = latest;
    const stale = state?.stale ?? false;

    const targets = state?.targets ?? null;
    // Before any poll has answered: nothing to claim either way.
    summary.hidden = targets === null;
    problemsSection.hidden = targets === null;
    if (targets === null) {
      warningsSection.section.hidden = true;
      return;
    }
    summary.classList.toggle("stale", stale);
    problemsSection.classList.toggle("stale", stale);
    warningsSection.section.classList.toggle("stale", stale);

    const now = new Date();
    drawWarnings(warningsOf(targets), now.getTime());
    const counts = summaryCounts(targets);
    drawSummary(counts);
    current = problems(targets, now.getTime());
    drawCards(current, now);
    grid.hidden = current.length === 0;

    const total = counts.total;
    show(noTargets, total === 0 ? noTargetsContent : null);
    // "All up" needs a fresh poll and every target up: a target not yet
    // known is not up. Nor while the notice above reports BEACON's trouble
    // with itself: a stopped task or an unwritable database can leave a
    // check reading up that nothing is measuring.
    const trusted = !stale && readinessNotice(state?.ready ?? null, targets, state?.storeFailures ?? 0) === null;
    const allUp = trusted && total > 0 && counts.byKind.up === total;
    allClear.hidden = !allUp;
    if (!allUp) {
      allClear.textContent = "";
      delete allClear.dataset.total;
    } else if (allClear.dataset.total !== String(total)) {
      allClear.dataset.total = String(total);
      allClearContent(allClear, total);
    }
    const noneUrgent = trusted && total > 0 && !allUp && current.length === 0;
    show(quiet, noneUrgent ? quietText(counts) : null);
  }

  /// What each warning row was last drawn from.
  const warningDrawn = new WeakMap<Element, string>();

  /// One row per Degraded check, reused by position so a focused link
  /// survives the poll; the card is hidden when there are none.
  function drawWarnings(list: Warning[], now: number): void {
    warningsSection.section.hidden = list.length === 0;
    list.forEach((w, i) => {
      let li = warningList.children[i] as HTMLLIElement | undefined;
      if (li === undefined) {
        li = document.createElement("li");
        li.className = "warning-row";
        const targetLink = document.createElement("a");
        targetLink.className = "warning-target";
        const metricLink = document.createElement("a");
        metricLink.className = "warning-metric";
        li.append(statusIcon("degraded"), targetLink, metricLink);
        warningList.appendChild(li);
      }
      const elapsed = timeSince(w.since, now);
      const duration = w.since === null || elapsed === "-" ? null : `for ${elapsed}`;
      const key = JSON.stringify([w, duration]);
      if (warningDrawn.get(li) === key) return;
      warningDrawn.set(li, key);
      const targetLink = li.querySelector<HTMLAnchorElement>("a.warning-target")!;
      const metricLink = li.querySelector<HTMLAnchorElement>("a.warning-metric")!;
      targetLink.href = targetHref(w.target);
      targetLink.textContent = w.target;
      metricLink.href = targetHref(w.target, { plugin: w.plugin, metric: w.metric });
      metricLink.textContent = `${w.plugin} / ${w.metric}`;
      for (const el of Array.from(li.querySelectorAll(".warning-reason, .warning-duration"))) el.remove();
      if (w.reason) {
        const reason = document.createElement("span");
        reason.className = "warning-reason";
        reason.textContent = w.reason;
        li.appendChild(reason);
      }
      if (duration !== null) {
        const since = document.createElement("span");
        since.className = "warning-duration";
        since.textContent = duration;
        li.appendChild(since);
      }
    });
    while (warningList.children.length > list.length) warningList.lastElementChild?.remove();
  }

  /// Friendly all-clear card with green status icon + summary text.
  function allClearContent(el: HTMLElement, total: number): void {
    el.innerHTML = "";
    const icon = statusIcon("up");
    icon.setAttribute("aria-hidden", "true");
    const body = document.createElement("div");
    body.className = "all-clear-body";
    const headline = document.createElement("strong");
    headline.textContent = total === 1 ? "The 1 target is up" : `All ${total} targets are up`;
    const sub = document.createElement("span");
    sub.className = "all-clear-sub";
    sub.textContent = "All checks are responding normally with no active incidents.";
    body.append(headline, sub);
    el.append(icon, body);
  }

  /// Onboarding card when no targets are configured yet.
  function noTargetsContent(el: HTMLElement): void {
    el.innerHTML = "";
    const wrap = card({ className: "onboarding-card" });
    const title = document.createElement("h3");
    title.className = "onboarding-title";
    title.textContent = "No targets yet.";
    const desc = document.createElement("p");
    desc.className = "onboarding-desc";
    desc.textContent =
      "Monitor Websites (HTTP, TLS, performance), Hosts (TCP & Prometheus exporter with disk fill forecasts), or Heartbeats (cron & backup check-ins).";
    const add = document.createElement("a");
    add.className = "btn btn-primary";
    add.href = "#/targets/new";
    add.textContent = "Add your first target";
    wrap.append(title, desc, add);
    el.appendChild(wrap);
  }

  /// Show `el` holding `content` (text, or a builder that fills it), or
  /// empty it and hide it for null.
  function show(el: HTMLElement, content: string | ((el: HTMLElement) => void) | null): void {
    el.hidden = content === null;
    if (content === null) el.textContent = "";
    else if (typeof content === "string") el.textContent = content;
    else if (el.childElementCount === 0) content(el);
  }

  // --- Drawing the timeline, incidents and signals. ---

  /// The last timeline loaded, or null before one has.
  let timelineData: TimelineResponse | null = null;
  /// One timeline row per target, kept so its link keeps the focus.
  const rowSlots = new Map<
    string,
    { row: HTMLElement; link: HTMLAnchorElement; bar: HTMLElement; uptime: HTMLSpanElement; drawn: string }
  >();
  /// The window the ticks were last drawn for.
  let ticksDrawn = "";

  /// Timeline targets worst first, then by name, as the latest poll sees
  /// them; any the poll does not list follow in the response's order.
  function timelineOrder(data: TimelineResponse): string[] {
    const inResponse = new Set(data.targets.map((t) => t.name));
    const polled = latest?.targets ?? [];
    const sorted = worstFirst(sidebarEntries(polled, null))
      .map((e) => e.name)
      .filter((n) => inResponse.has(n));
    const placed = new Set(sorted);
    return [...sorted, ...data.targets.map((t) => t.name).filter((n) => !placed.has(n))];
  }

  function drawTicks(from: number, to: number): void {
    const key = `${from}:${to}`;
    if (key === ticksDrawn) return;
    ticksDrawn = key;
    for (const { step, el } of tickSets) {
      el.innerHTML = "";
      for (const at of hourTicks(from, to, step)) {
        const place = (at - from) / (to - from);
        const tick = document.createElement("span");
        tick.className = "timeline-tick";
        if (place < EDGE) tick.classList.add("tick-start");
        if (place > 1 - EDGE) tick.classList.add("tick-end");
        tick.style.left = `${place * 100}%`;
        // The hour alone ("3 PM", "15"): ticks fall on whole hours, and a
        // short label keeps four from running together at phone width.
        tick.textContent = new Date(at).toLocaleTimeString(undefined, { hour: "numeric" });
        el.appendChild(tick);
      }
    }
  }

  function drawTimeline(): void {
    const data = timelineData;
    if (data === null) return;
    const from = Date.parse(data.from);
    const to = Date.parse(data.to);
    const valid = Number.isFinite(from) && Number.isFinite(to) && to > from;
    const byName = new Map(data.targets.map((t) => [t.name, t]));
    const order = valid ? timelineOrder(data) : [];
    const seen = new Set<string>();
    order.forEach((name, i) => {
      seen.add(name);
      let slot = rowSlots.get(name);
      if (slot === undefined) {
        const row = document.createElement("div");
        row.className = "timeline-row";
        const link = document.createElement("a");
        link.className = "timeline-name";
        link.href = targetHref(name);
        link.textContent = name;
        const bar = document.createElement("div");
        const uptime = document.createElement("span");
        uptime.className = "timeline-uptime";
        uptime.setAttribute("aria-hidden", "true");
        row.append(link, bar, uptime);
        slot = { row, link, bar, uptime, drawn: "" };
        rowSlots.set(name, slot);
      }
      const bands = rollup(byName.get(name)!, from, to);
      const label = timelineLabel(name, bands);
      const key = JSON.stringify([label, bands]);
      if (key !== slot.drawn) {
        slot.drawn = key;
        const bar = timelineBar(bands, label);
        slot.bar.replaceWith(bar);
        slot.bar = bar;
        let upWidth = 0;
        let measuredWidth = 0;
        for (const b of bands) {
          if (b.kind === "up" || b.kind === "degraded") {
            upWidth += b.width;
            measuredWidth += b.width;
          } else if (b.kind === "down") {
            measuredWidth += b.width;
          }
        }
        if (measuredWidth > 0) {
          const pct = (upWidth / measuredWidth) * 100;
          slot.uptime.textContent = pct >= 99.95 ? "100%" : `${pct.toFixed(1)}%`;
          slot.uptime.classList.toggle("timeline-uptime-perfect", pct >= 99.95);
        } else {
          slot.uptime.textContent = "—";
          slot.uptime.classList.remove("timeline-uptime-perfect");
        }
      }
      if (timelineRows.children[i] !== slot.row) timelineRows.insertBefore(slot.row, timelineRows.children[i] ?? null);
    });
    for (const [name, slot] of rowSlots) {
      if (seen.has(name)) continue;
      slot.row.remove();
      rowSlots.delete(name);
    }
    tickRow.hidden = order.length === 0;
    legend.hidden = order.length === 0;
    if (valid) drawTicks(from, to);
    // Not "no targets": the problems section says that, from the poll.
    show(timelineEmpty, order.length === 0 ? "Nothing to draw yet." : null);
  }

  /// The last incidents loaded and their range, or null before any have.
  let incidentData: { range: string; list: IncidentView[] } | null = null;
  /// What each incident row was last drawn from.
  const incidentDrawn = new WeakMap<Element, string>();

  function drawIncidents(): void {
    rangeToggle.textContent = incidentRange === "7d" ? "Show 30 days" : "Show 7 days";
    const data = incidentData;
    if (data === null) return;
    const lines = incidentLines(data.list, Date.now());
    // Rows are rebuilt only when what they say changed, and reused by
    // position, so a focused link survives the minute's refresh.
    lines.forEach((line, i) => {
      let li = incidentList.children[i] as HTMLLIElement | undefined;
      if (li === undefined) {
        li = document.createElement("li");
        incidentList.appendChild(li);
      }
      const rawCause = data.list[i]?.cause ?? null;
      const pending = rawCause?.pending ?? false;
      const alsoDown = rawCause ? alsoDownBadge(rawCause.also_down, latest?.targets) : null;
      const key = JSON.stringify([line, pending, alsoDown]);
      if (incidentDrawn.get(li) === key) return;
      incidentDrawn.set(li, key);
      li.className = "incident-row";
      li.classList.toggle("incident-fault", line.kind === "unmeasured");
      // A semantic hook with no style of its own (tests and user styles
      // read it): the row already says "ongoing" in its duration text.
      li.classList.toggle("incident-ongoing", line.ongoing);
      // The link stays where it is, so a focused one keeps the focus.
      let link = li.querySelector<HTMLAnchorElement>("a.incident-title");
      for (const child of Array.from(li.children)) if (child !== link) child.remove();
      if (link === null) {
        link = document.createElement("a");
        link.className = "incident-title";
        li.appendChild(link);
      }
      link.href = line.href;
      link.textContent = line.title;
      li.insertBefore(statusIcon(line.kind), link);
      const when = document.createElement("span");
      when.className = "incident-when";
      const started = document.createElement("span");
      started.className = "incident-started";
      started.textContent = `started ${line.started}`;
      started.title = line.startedAt;
      const duration = document.createElement("span");
      duration.className = "incident-duration";
      duration.textContent = line.duration;
      when.append(started, " · ", duration);
      li.appendChild(when);
      if (line.reason) {
        const reason = document.createElement("p");
        reason.className = "incident-reason";
        reason.textContent = line.reason;
        li.appendChild(reason);
      }
      if (line.cause !== null) li.appendChild(causeBlock(line.cause, pending, alsoDown));
    });
    while (incidentList.children.length > lines.length) incidentList.lastElementChild?.remove();
    const days = data.range === "30d" ? "30" : "7";
    show(incidentsEmpty, lines.length === 0 ? `No incidents in the last ${days} days` : null);
  }

  /// An incident's cause: its label pill, correlation tag, primary evidence
  /// preview, Planned / Not planned prompt bar when unanswered, the hint when
  /// nothing could be checked, and full raw evidence/changes behind Details.
  function causeBlock(
    cause: CauseLine,
    pending: boolean,
    alsoDown: { text: string; recovered: boolean } | null,
  ): HTMLElement {
    const block = document.createElement("div");
    block.className = "incident-cause";
    const label = document.createElement("span");
    label.className = pending
      ? "incident-cause-label cause-pill cause-pill-pending"
      : "incident-cause-label cause-pill";
    if (pending) label.setAttribute("aria-busy", "true");
    label.textContent = cause.label;
    block.appendChild(label);
    if (alsoDown !== null) {
      const tag = document.createElement("span");
      tag.className = alsoDown.recovered ? "cause-also-down cause-also-recovered" : "cause-also-down";
      tag.textContent = alsoDown.text;
      block.appendChild(tag);
    }
    const preview = primaryEvidence(cause);
    if (preview !== null) {
      const ev = document.createElement("span");
      ev.className = "incident-primary-evidence";
      ev.textContent = preview;
      block.appendChild(ev);
    }
    if (cause.ask !== null) {
      const ask = cause.ask;
      const group = document.createElement("span");
      group.className = "incident-answer";
      group.setAttribute("role", "group");
      group.setAttribute("aria-label", "Was this stop planned?");
      const prompt = document.createElement("span");
      prompt.className = "incident-answer-prompt";
      prompt.textContent = "Was this stop planned?";
      const error = document.createElement("p");
      error.className = "incident-answer-error";
      error.setAttribute("role", "alert");
      error.hidden = true;
      const planned = button("Planned", "secondary");
      planned.classList.add("btn-planned");
      const notPlanned = button("Not planned", "secondary");
      const pressed = (answer: Answer) => () => void answerIncident(ask[answer], [planned, notPlanned], error);
      planned.addEventListener("click", pressed("planned"));
      notPlanned.addEventListener("click", pressed("not_planned"));
      group.append(prompt, planned, notPlanned);
      block.append(group, error);
    }
    if (cause.hint !== null) {
      const hint = document.createElement("p");
      hint.className = "incident-cause-hint";
      const link = document.createElement("a");
      link.href = cause.hint.href;
      link.textContent = cause.hint.link;
      hint.append(cause.hint.text, link);
      block.appendChild(hint);
    }
    const detailLines = [...cause.evidence, ...(cause.answered === null ? [] : [cause.answered])];
    if (detailLines.length > 0 || cause.changes.length > 0) {
      const details = document.createElement("details");
      details.className = "incident-details";
      const summary = document.createElement("summary");
      summary.textContent = "Details";
      details.appendChild(summary);
      for (const [lines, className] of [
        [detailLines, "incident-evidence"],
        [cause.changes, "incident-changes"],
      ] as const) {
        if (lines.length === 0) continue;
        const list = document.createElement("ul");
        list.className = className;
        for (const text of lines) {
          const item = document.createElement("li");
          item.textContent = text;
          list.appendChild(item);
        }
        details.appendChild(list);
      }
      block.appendChild(details);
    }
    return block;
  }

  /// Post one answer, draw the incident again from the API's answer, and
  /// load the incidents again: the answer covers every incident of the
  /// stop, and the newer load drops one in flight from before it.
  /// A refusal or failure says why under the buttons and lets them be
  /// pressed again; a 401 goes to the token prompt.
  async function answerIncident(body: AnswerInput, buttons: HTMLButtonElement[], error: HTMLElement): Promise<void> {
    for (const b of buttons) b.disabled = true;
    error.hidden = true;
    error.textContent = "";
    let cause: IncidentCauseView | null;
    try {
      cause = await withAuth(root, () => api.answerIncident(body), onTokenEntered);
    } catch (e) {
      if (!(e instanceof ApiError)) console.error("answer failed", e);
      for (const b of buttons) b.disabled = false;
      // No answer in time: it may have been saved, so not "Could not".
      error.textContent =
        e instanceof UnansweredWriteError
          ? e.message
          : `Could not save the answer: ${e instanceof ApiError ? e.message : "unknown error"}.`;
      error.hidden = false;
      return;
    }
    if (cause === null) {
      onTokenPrompt();
      return;
    }
    if (!live || awaitingToken || incidentData === null) return;
    const answered = cause;
    incidentData = {
      ...incidentData,
      list: incidentData.list.map((v) =>
        v.target === body.target_id &&
        v.plugin === body.plugin &&
        v.metric === body.metric &&
        v.started_at === body.started_at
          ? { ...v, cause: answered }
          : v,
      ),
    };
    drawIncidents();
    draw();
    void loadIncidents();
  }

  /// The last signals loaded, or null before any have.
  let signalData: { limit: number; list: SignalEntry[] } | null = null;

  function drawSignals(): void {
    const data = signalData;
    if (data === null) return;
    const now = Date.now();
    data.list.forEach((entry, i) => {
      const line = signalLine(entry, now);
      let li = signalList.children[i] as HTMLLIElement | undefined;
      if (li === undefined) {
        li = document.createElement("li");
        li.className = "signal-row";
        const link = document.createElement("a");
        link.className = "signal-target";
        const summary = document.createElement("span");
        summary.className = "signal-summary";
        const meta = document.createElement("span");
        meta.className = "signal-meta";
        li.append(link, summary, meta);
        signalList.appendChild(li);
      }
      const [link, summary, meta] = Array.from(li.children) as [HTMLAnchorElement, HTMLElement, HTMLElement];
      if (link.getAttribute("href") !== line.href) link.href = line.href;
      if (link.textContent !== line.target) link.textContent = line.target;
      if (summary.textContent !== line.summary) summary.textContent = line.summary;
      if (meta.textContent !== line.meta) meta.textContent = line.meta;
    });
    while (signalList.children.length > data.list.length) signalList.lastElementChild?.remove();
    // Hide the Advisory trends card when there are no signals (and no error banner).
    signals.section.hidden = data.list.length === 0 && signals.banner.hidden;
    show(signalsEmpty, null);
    // More may be stored only when the server filled the limit.
    showMore.hidden = data.limit >= SIGNALS_MORE || data.list.length < data.limit;
  }

  // --- Loading them: each on its own, keeping its last data on a failure. ---

  /// The sections whose last load failed, tried once more when the poll
  /// answers after failing (onPoll).
  const failedSections = new Set<() => Promise<void>>();

  /// A section's loader: `load()` fetches through withAuth and hands the
  /// result to `onData`; a newer load supersedes an older one still in
  /// flight; a failure shows `what` in the section's banner and keeps the
  /// last data.
  function sectionLoader<T>(what: string, banner: HTMLElement, call: () => Promise<T>, onData: (data: T) => void) {
    let loaded = false;
    let seq = 0;
    const load = async function load(): Promise<void> {
      if (!live || awaitingToken) return;
      const mine = ++seq;
      let data: T | null;
      try {
        data = await withAuth(root, call, onTokenEntered);
      } catch (e) {
        if (!live || awaitingToken || mine !== seq) return;
        if (!(e instanceof ApiError)) console.error(`${what} fetch failed`, e);
        failedSections.add(load);
        const message = e instanceof ApiError ? e.message : "unknown error";
        banner.textContent =
          `Could not load ${what}: ${message}. ` + (loaded ? "Showing the last loaded; retrying." : "Retrying.");
        banner.hidden = false;
        if (banner === signals.banner) signals.section.hidden = false;
        return;
      }
      if (data === null) {
        onTokenPrompt();
        return;
      }
      if (!live || awaitingToken || mine !== seq) return;
      failedSections.delete(load);
      loaded = true;
      banner.hidden = true;
      banner.textContent = "";
      onData(data);
    };
    return load;
  }

  const loadTimeline = sectionLoader(
    "the timeline",
    timeline.banner,
    () => api.timeline("24h"),
    (data) => {
      timelineData = data;
      drawTimeline();
    },
  );

  const loadIncidents = sectionLoader(
    "incidents",
    incidents.banner,
    () => {
      const range = incidentRange;
      return api.incidents(range).then((list) => ({ range, list }));
    },
    (data) => {
      incidentData = data;
      drawIncidents();
      draw();
    },
  );

  const loadSignals = sectionLoader(
    "signals",
    signals.banner,
    () => {
      const limit = signalLimit;
      return api.recentSignals(limit).then((list) => ({ limit, list }));
    },
    (data) => {
      signalData = data;
      drawSignals();
    },
  );

  function refreshSections(): void {
    if (!live || awaitingToken) return;
    void loadTimeline();
    void loadIncidents();
    void loadSignals();
  }

  rangeToggle.addEventListener("click", () => {
    incidentRange = incidentRange === "7d" ? "30d" : "7d";
    drawIncidents();
    draw();
    void loadIncidents();
  });

  showMore.addEventListener("click", () => {
    signalLimit = SIGNALS_MORE;
    void loadSignals();
  });

  /// Fetch one card's sparkline, unless that fetch is already in flight.
  async function loadTrend(key: string, p: Problem): Promise<void> {
    // trendKey gave this card a key, so it has a sample; the check keeps
    // the /series request typed and never marks a request it cannot make.
    const sample = trendSample(p)?.name;
    if (loading.has(key) || sample === undefined) return;
    loading.add(key);
    let next: Trend;
    try {
      const res = await withAuth(
        root,
        () => api.series(p.target, p.worst.plugin, p.worst.metric, sample, "24h"),
        onTokenEntered,
      );
      if (res === null) {
        onTokenPrompt();
        return;
      }
      next = { ok: true, points: res.points, ...trendWindow(res.points, res.bucket_secs, Date.now()) };
    } catch (e) {
      if (!(e instanceof ApiError)) console.error("sparkline fetch failed", e);
      next = { ok: false };
    } finally {
      loading.delete(key);
    }
    if (!live || awaitingToken) return;
    trends.set(key, next);
    draw();
  }

  /// Fetch again the sparklines on screen whose last fetch failed.
  function retryFailedTrends(): void {
    if (!live || awaitingToken) return;
    for (const p of current) {
      const key = trendKey(p);
      if (key !== null && trends.get(key)?.ok === false) void loadTrend(key, p);
    }
  }

  /// Fetch the sparklines of the cards on screen: every one when `all`,
  /// else only those never fetched.
  function refreshTrends(all: boolean): void {
    if (!live || awaitingToken) return;
    for (const p of current) {
      const key = trendKey(p);
      if (key === null || (!all && trends.has(key))) continue;
      void loadTrend(key, p);
    }
  }

  /// Whether the last tick was stale: the next good one is a recovery.
  let wasStale = false;

  /// One tick of the shared poll.
  function onPoll(state: PollState): void {
    latest = state;
    if (!live || awaitingToken) return;
    const recovered = wasStale && !state.stale;
    wasStale = state.stale;
    // While BEACON cannot be reached the strip keeps its last list under
    // the app's notice, rather than adding a failure of its own.
    if (!state.stale) void silenceControls.refresh();
    draw();
    // A new order of targets reorders the timeline's rows, and recovered
    // targets update correlated "Also down" pills in the incident list.
    drawTimeline();
    drawIncidents();
    if (state.targets !== null && !state.stale) {
      const first = previous === null;
      const moved = changed(previous, state.targets);
      previous = state.targets;
      if (reloadMissed) {
        reloadMissed = false;
        reloadAll();
        return;
      }
      // BEACON answers again: every section and sparkline whose last load
      // failed is tried once more, and its banner goes when it succeeds.
      if (recovered) {
        for (const load of [...failedSections]) void load();
        retryFailedTrends();
      }
      refreshTrends(moved);
      // The sections loaded on mount; after that, a new outage or fault
      // (or a target come or gone) fetches them at once.
      if (moved && !first) refreshSections();
    } else {
      refreshTrends(false);
    }
  }

  /// The minute's reload came while BEACON could not be reached: it runs
  /// on the first good tick instead, so no section reports a failure
  /// beside the app's "Can't reach BEACON".
  let reloadMissed = false;

  function reloadAll(): void {
    refreshTrends(true);
    refreshSections();
  }

  let refreshTimer: ReturnType<typeof setInterval> | undefined = setInterval(() => {
    if (latest?.stale) reloadMissed = true;
    else reloadAll();
  }, REFRESH_INTERVAL_MS);

  function stopTimers(): void {
    if (refreshTimer !== undefined) clearInterval(refreshTimer);
    refreshTimer = undefined;
  }

  /// Read the settings once, and show the alerts banner when no channel is
  /// set up. Any failure, a 401 included, leaves it hidden: see the module
  /// doc.
  async function loadAlertsBanner(): Promise<void> {
    let settings;
    try {
      settings = await api.settings();
    } catch (e) {
      if (!(e instanceof ApiError) && !(e instanceof UnauthorizedError)) console.error("settings fetch failed", e);
      return;
    }
    if (!live || !alertsGoNowhere(settings)) return;
    alertsBanner.textContent = "Alerts go nowhere: no email or webhook is set up. ";
    const link = document.createElement("a");
    link.href = "#/settings";
    link.textContent = "Set one up in Settings";
    alertsBanner.appendChild(link);
    alertsBanner.hidden = false;
  }

  refreshSections();
  void loadAlertsBanner();

  const unsubscribe = poller.subscribe(onPoll);

  let currentStop = (): void => {
    live = false;
    unsubscribe();
    stopTimers();
    silenceControls.stop();
  };
  return () => currentStop();
}
