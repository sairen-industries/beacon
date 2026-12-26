# Web interface

BEACON serves a dashboard and JSON API on port 8080: the GUI at `/`, the API
under `/api/*`. Through it you can add, edit and delete targets, change the
`[defaults]` thresholds, replace the webhook URL, set up email, send a test
alert and silence alerts -- all without touching `beacon.toml` by hand or
restarting the container.

**`BEACON_API_TOKEN` is required to reach the API or GUI from outside the
container.** Without a token, BEACON binds `127.0.0.1:8080` **inside the
container network namespace** -- Docker's port forwarding cannot reach that
address at all, so `-p 8080:8080` would publish a port nothing outside the
container can connect to. This is the safe default: a self-hosted monitoring
tool must never expose unauthenticated config-write access by accident. Set
`BEACON_API_TOKEN` (as in the [quick start](../README.md#quick-start)) and BEACON binds
`0.0.0.0:8080` instead, requiring that token as a bearer token on every
`/api/*` request except `/api/health` and `/api/ready`. The GUI itself
prompts for the token and stores it in the browser's local storage.
`/metrics` has its own token -- see "[Monitoring BEACON](monitoring-beacon.md)".
For unattended wall monitors or Raspberry Pi kiosks, `#/display` can use a
separate read-only `BEACON_DISPLAY_TOKEN` (see "[Always-on display](#always-on-display-display)" below).

An empty `BEACON_API_TOKEN` counts as unset: BEACON stays on loopback (or
refuses to start, when `BEACON_LISTEN` is a non-loopback address), and its
log says `BEACON_API_TOKEN is set but empty`. In a compose file that is
what `${BEACON_API_TOKEN}` gives when the variable has no value. Use a long
random value, for example `openssl rand -hex 32`: the back-off below slows
someone guessing the token, and does not rescue a short one.

**Without the token, every `/api/*` path answers `401`**, whether or not the
path exists, so the API's routes cannot be mapped without it. Only
`/api/health` and `/api/ready` answer without the token.

**Wrong tokens are backed off.** After ten different wrong tokens from one
address within a minute, BEACON refuses every token from that address for
one minute, with `429` and a `Retry-After` header. The minute is counted
from the first wrong token and then starts again, so up to eighteen can pass
around its end without a refusal.

- The correct token is refused too during that minute. Otherwise a guesser
  would lose nothing by being refused: a correct guess would still get in.
- A request with no token is not counted, and neither is the same wrong
  token sent again. A dashboard holding one stale token, or a script
  repeating one wrong token, counts once.
- The count covers `/api/*` and `/metrics` together. It is kept in memory,
  so a restart clears it.
- IPv6 addresses are counted by /64.
- The dashboard shows a "wait" card that counts the seconds down, keeps its
  token, and keeps its "Try again" button off until the wait is over, so it
  never sends a request that would be refused. At zero it says you can try
  again; it does not retry by itself.

**Which address BEACON sees.** The peer address of the connection.
`X-Forwarded-For` is not read.

- Docker on Linux with a published port: usually the real address of a
  client on another machine. A request made on the Docker host itself
  arrives from the bridge gateway, such as `172.17.0.1`.
- Docker Desktop, rootless Docker and rootless Podman: every client arrives
  from one internal address.
- Behind a reverse proxy: every client arrives from the proxy's address.

Clients that share an address share a count. Ten wrong tokens from any one
of them, and the dashboard, scripts and scrapers behind that address are
all refused for up to a minute, correct token or not. The count starts
again when a refusal ends, so someone who keeps sending wrong tokens, ten a
minute, keeps that address refused for as long as they keep going. Where
every client arrives from one address, that is anyone who can reach the
port: they cannot get in, but they can keep you out of the dashboard.
Checks, alerts and heartbeat pings carry on throughout. If BEACON is
reachable by people you do not trust through a proxy, limit requests per
real client at the proxy. To see which case applies to you, read the `addr`
in BEACON's `wrong token presented` log line (see "[Logs](monitoring-beacon.md#logs)").

If you deliberately want the no-token, loopback-only mode instead -- for
example to reach BEACON only through an SSH tunnel or `docker exec` -- omit
`BEACON_API_TOKEN`, do not publish port 8080 to a routable address, and reach
it with `ssh -L 8080:localhost:8080 <host>` followed by
`docker exec -it <container> ...` or a tunnel into the container network. This
mode is not what the [quick start](../README.md#quick-start) or `docker-compose.example.yml` documents by
default, since most self-hosted deployments want the GUI reachable directly
once a token is set.

To listen somewhere else, set `BEACON_LISTEN` (or pass `--listen`) to a
socket address such as `127.0.0.1:9000`, `[::1]:9000` or `[::]:8080`. Unset,
BEACON keeps the defaults above: `0.0.0.0:8080` with a token, `127.0.0.1:8080`
without. A loopback address is always allowed, but BEACON refuses to start on
a non-loopback address (`0.0.0.0`, `[::]` or a routable IP) without
`BEACON_API_TOKEN`, since every `/api/*` route, config writes included, would
be reachable unauthenticated. The container health check dials loopback on
the `BEACON_LISTEN` port, in that address's family (`[::1]` for an IPv6
address). In a container, set the address with `BEACON_LISTEN`, not a
`--listen` argument: the `HEALTHCHECK` process sees only the environment, so
with `--listen` it still dials 8080. Use a wildcard (`0.0.0.0`, `[::]`) or
loopback address there too: a specific IP such as `172.17.0.2:9000` is not
reachable on loopback, and the container reports unhealthy while BEACON is
serving. If you change the port, publish that port with `-p` instead of 8080.

## Always-on display (`#/display`)

Open `#/display` (or `#/wall`, or click **Display** in the sidebar) for a
full-viewport, zero-config 16:9 Pitwall wallboard designed for always-on
monitors, TVs and Raspberry Pi kiosks — zero vertical scrolling on desktop
(`>= 1024px`) and automatic vertical stacking on narrow screens.

- **Zero-config Pitwall composition:** The layout stays rock-steady between
  healthy and fault states and composes itself strictly from the targets you
  monitor:
  - **Left column — Host Instruments (`01`):** Concentric 3-ring radar gauges
    (`CPU`, `RAM`, `Disk`), disk I/O %, free memory, fill forecast (`STABLE` /
    `FILLS IN 14H`), Prometheus scrape latency, and service LED pips for every
    host exposing `node_exporter` / `windows_exporter`, or any target linked to
    a Proxmox guest/node scope when `[evidence.proxmox]` is configured. When you
    have no host telemetry configured (neither exporters nor Proxmox-scoped
    targets), this column collapses cleanly into a 2-column wall (and when you
    have more than 8 targets or more than 3 waterfall URLs, the Availability
    Matrix and HTTP Waterfall expand automatically to two-column grids so large
    fleets fit without crowding).
  - **Center column — Hero KPI Strip, Smart Scope, 24h Availability Matrix & HTTP Waterfall:**
    Top KPIs show 24h availability, median/P95 latency, Disk Horizon (or Min
    TLS/Domain Expiry when URL-only) and Tracked Services (or 30d SLA). The
    single-unit Telemetry Scope automatically plots 24h host CPU when healthy,
    endpoint latency when URL-only, or switches to a dashed **Disk Exhaustion
    Forecast** hitting `100% CAPACITY LIMIT` (or faulting latency traces) during
    an incident. Below sit a segmented 24h Availability Matrix and a stacked
    `DNS / TCP / TLS / TTFB` HTTP Timing Waterfall.
  - **Right column — Cause Verifier & Readiness:** A vertical forensic timeline
    showing active verified outages (`PROXMOX`, `SYSTEMD`, `DOCKER`, `PROMETHEUS`
    evidence + `ALSO DOWN` correlation) during faults or recent resolved causes
    when nominal, anchored by TLS/domain expiry progress bars and scheduled
    heartbeat check-in status.

### What lights up each panel

| Display panel | What you configure to populate it | Guide |
|---|---|---|
| **Host Instruments** (concentric CPU/RAM/Disk rings), **Disk Exhaustion Forecast**, **Service LEDs** | Add a **Host** target with Prometheus `node_exporter` (port `9100`) or `windows_exporter` (port `9182`); on a Docker host running BEACON, `docker compose --profile host-metrics up -d` starts a sidecar at `http://node-exporter:9100/metrics`. Or link any Host/URL target to a Proxmox `guest` or `node` scope with `[evidence.proxmox]` configured — no exporter needed (`node_exporter` still wins when both are set) | [Host resources](host.md) |
| **HTTP Timing Waterfall** (`DNS / TCP / TLS / TTFB`) & **TLS / Domain Expiry** bars | Add **Website (URL)** targets (`https://` for TLS cert bars) | [Configuration](configuration.md#web-vitalsuptime) |
| **Cause Verifier** forensic proofs (`CRASH`, `CLEAN STOP`, `PLANNED STOP`) | Link Proxmox, systemd or Docker scope on targets in the edit form or `beacon.toml` | [Why it went down](cause-verifier.md) |
| **Scheduled Jobs** (`ON SCHEDULE`) | Add **Heartbeat** targets for cron jobs and backups | [Heartbeats](heartbeats.md) |

- **Kiosk controls:** Hovering the top-right header reveals **Fullscreen** and
  **Exit**; both and the cursor auto-hide after 3 seconds of mouse stillness.
  Press `f` to toggle fullscreen, or `Escape` (when not fullscreen) to return to `#/`.
- **Read-only `BEACON_DISPLAY_TOKEN`:** Set `BEACON_DISPLAY_TOKEN` (or
  `--display-token`) to give wall screens a read-only credential instead of
  `BEACON_API_TOKEN`. On the kiosk browser, open `http://<host>:8080/#/display`
  and enter `BEACON_DISPLAY_TOKEN` at the standard token prompt (stored in the
  browser's local storage so reboots stay signed in). It unlocks strictly `GET`
  on `/api/status`, `/api/incidents`, `/api/timeline`, `/api/uptime`,
  `/api/silences`, `/api/targets/{id}/series`, and `/api/targets/{id}/uptime`,
  and returns `401` on `/api/settings`, `/api/targets/{id}/config`,
  `/api/targets/probe-exporter`, `/api/targets/probe-url`, `/metrics`, and every write endpoint. Like
  `BEACON_METRICS_TOKEN`, it does not allow binding non-loopback without
  `BEACON_API_TOKEN`, and an empty value counts as unset.

## Dashboard

The dashboard is a fixed frame: a **sidebar** on the left and a main pane
that changes as you navigate. It follows your system's light or dark
setting (dark when the system states no preference); there is no switch in
the app.

**Status icons.** Every health state is drawn as a small round icon with a
shape inside as well as a colour, and a label a screen reader reads out, so
no state depends on colour alone:

| Icon | Label | Means |
|---|---|---|
| ✕ | down | the metric's confirmed state is down |
| ! | degraded | the metric's confirmed state is degraded |
| – | not measured | the latest probe was unmeasured: BEACON itself could not measure; or a target BEACON could not start, whose settings could not be built (the overview's card and the target's page give the reason, "not running: …"; so do `last_reason` in `/api/status`, the log and "[Monitoring BEACON](monitoring-beacon.md)") |
| ? | not yet known | no state confirmed yet (a new target or metric, or a heartbeat waiting for its first check-in) |
| ✓ | up | the metric's confirmed state is up |

"Not measured" and "not yet known" share a grey and differ by shape: neither
is a verdict on the site. A *skipped* probe (no response to measure, or
nothing to judge yet) is neither: the icon shows the metric's last
confirmed state, so a heartbeat waiting for its first check-in reads "not
yet known", and one that was up and is now waiting again reads "up".
The sidebar and the overview keep that confirmed state, and a skipped
check makes no card there. Only on the target's own page does the card of
a skipped check that was up or degraded show the grey "not measured" icon,
labelled "latest probe could not measure; last confirmed: up", with its
confirmed state in the text; a skipped check whose confirmed state is down
stays down.

**The sidebar**, top to bottom: the BEACON wordmark, **Overview** (`#/`),
**Reports** (`#/reports`), **Display** (`#/display`), **Targets**, **Add target** (`#/targets/new`)
and **Settings** (`#/settings`). Each target shows one icon, its *worst* metric's state, and
its name, and links to its page; the target on screen is highlighted. The
list is sorted by name, ignoring case, so a target never moves when its
state changes and stays where you last saw it. A target whose metrics
BEACON could not measure shows the grey "not measured" icon, never the
down one: BEACON's own fault is not a site outage. The worst state across
every target (down, degraded, not measured, not yet known, up, in that
order) is worked out separately and shown in the phone top bar (below).
The sidebar and the screen share one `/api/status` poll, every 5
seconds. A request BEACON does not answer within 15 seconds counts as
failed, so a BEACON that hangs is reported like one that is stopped, within
about 20 seconds. If a poll fails, the sidebar and every screen keep the
last data they had, and the top of the main pane, on every page, reads
"Can't reach BEACON: … Showing data from 2m ago." until a poll answers.
Silences are not reloaded meanwhile. When a poll answers again, every part
of the page that failed to load while BEACON was not answering (a chart,
the history, the signals, a report, the settings) is read again once, and
its message goes when it loads. Before the first answer the sidebar
reads "Loading…", never an empty list.

**BEACON's own trouble.** With every third poll, every 15 seconds, the
dashboard also reads `/api/ready` (see "[Monitoring BEACON](monitoring-beacon.md)").
While it reports a problem, one notice at the top of every page says which, as
BEACON's own problem and never as a target being down: that BEACON cannot
write its database (alerts are still sent, but the dashboard shows each
check's last saved state), how many probe tasks have stopped, or how many
configured targets are not running, with a link to each one's page, which
says why. A database that cannot be written is shown only after three
answers in a row say so (about 45 seconds), as BEACON's own check waits,
so a slow prune or one busy write is not announced; one good answer takes
it away. Nothing shows when BEACON is ready, and a failed read of
`/api/ready` adds nothing: "Can't reach BEACON" already covers it. For a
database that cannot be written it reads:

```
BEACON cannot write its database (write failed). Alerts are still sent, but nothing new is being recorded: what the dashboard shows is each check's last saved state, not what the probes see now. This is BEACON's own problem, not any target's: check the disk and the data volume.
```

**A change BEACON does not answer.** A save, a delete, a silence, an answer
to "Planned?" or a test alert that BEACON does not answer within 60 seconds
reads "BEACON did not answer within 60 s. The change may or may not have
been applied: check before trying again." (for the test alert: "The test
alert may or may not have been sent: check your channels before sending
another."). The dashboard does not send it again: look at the result (the
target list, the silences, your channels) before you do. While a change
waits for its answer, the button or menu that sent it is off, so a second
press sends nothing. A delete that fails says so on the target's page,
naming the target.

**Overview** (`#/`) is the home page. It answers "is anything wrong right
now?" and "what happened overnight?", top to bottom:

- **Alerts banner.** When no email and no webhook is set up, a warning
  banner at the top reads "Alerts go nowhere: no email or webhook is set
  up. Set one up in Settings", linking to Settings; the Settings page shows
  the same banner, ending "Add one below." It cannot be dismissed, and it
  goes once a channel is saved. The overview reads `/api/settings` once per
  load: if that read fails (or needs a token), no banner shows, because
  BEACON cannot then say where alerts go, and the rest of the page is
  unaffected. On the Settings page, the **Defaults** card edits timeout, alert
  cooldown, and the three thresholds (leaving out legacy `interval` and
  `connect_timeout`, which have no effect), the **Notifiers** card includes the
  write-only webhook URL and a **Cause Verifier follow-ups** toggle (enabled
  once a webhook is configured or typed), a failed save's reason shows above the
  Save button as "Could not save settings: ...", and a failed Remove email
  shows under that button; both are announced to a screen reader.
- **Silences.** **Silence all** in the header, a banner while a silence
  holds every target, and the list of active and upcoming silences -- see
  "[Silences](alerting.md#silences)".
- **Health summary.** One tile with the number of targets, then one per
  state (down, degraded, not measured, not yet known, up) counting the
  targets whose worst metric is in it, each with its status icon. A zero
  count is dimmed, not hidden, so the row does not jump.
- **Problem cards.** One card per target whose worst metric (down,
  degraded, not measured, not yet known, up, in that order) is a real
  problem: down, or not measured (a BEACON
  fault). Degraded is a warning, not a problem: it makes no card and is
  listed under **Warnings** below, though the summary still counts it.
  Because degraded ranks above not measured, a target with a degraded
  metric and a metric BEACON could not measure (but none down) makes no
  card either: it is counted as degraded, and the not measured metric
  shows on the target's page.
  A skipped check shows its confirmed state and makes no card, so a
  heartbeat waiting for its first check-in is not a problem. Cards sort
  worst first, then by name, so a down target's card is always first. Each
  names the target, lists each down or not measured
  metric with its state and how long it has held
  ("web-vitals / uptime · down for 12m"; a down metric counts from the
  first failing probe of its current down run), gives the latest reason, shows a
  "Silenced until 14:30" badge while a silence holds the target, and draws
  a 24 h sparkline of the worst metric's first declared sample in the
  accent colour (a trend, not a verdict). A metric with no readings in the
  last 24 h says so instead of drawing an empty line. The card links to
  the target's page with that metric selected. When every target is up,
  one "All 3 targets are up" card replaces them; it never shows while the
  status poll is failing or while BEACON reports trouble with itself. With
  no card but some target not up (degraded or not yet known), it reads "No
  target is down" and counts what is left, leaving out any count of zero:
  "No target is down; 2 have warnings", "No target is down; 1 has a
  warning, 1 not yet known" or "No target is down; 1 not yet known". Like
  the card, it never shows while the status poll is failing or while
  BEACON reports trouble with itself. With no targets the page offers **Add a target**
  instead.
- **Last 24 hours.** One row per target, worst first and then by name, as
  the problem cards sort: a bar of the
  target's state over the last 24 hours, with hour ticks (every 3 h, every
  6 h below 720 px wide), "now" at its right edge and a legend of the
  state colours and icons. At any moment the bar shows the target's worst
  metric, and a metric BEACON could not measure reads "not measured", as
  the sidebar does. Each bar has a text alternative for screen readers,
  such as "api: down 14:02–14:20; degraded 16:00–16:30" or "api: up for the
  whole window", and each row's name links to the target.
- **Incidents.** The last 7 days, ongoing ones first, then newest first; a
  **Show 30 days** button widens the range. Incidents are outages: an
  *incident* opens when a metric is confirmed down, stays open while it is
  down or degraded (a partial recovery is not the end of the outage), and
  closes when it is confirmed up. It starts at the *first failing probe*
  of the run that confirmed the outage, not at the probe that confirmed it.
  A direct recovery from down to up ends it at the first good probe of the
  run that confirmed the recovery; a recovery through degraded ends it at
  the probe that confirmed up.
  A metric that is only ever degraded opens no incident; one that goes
  from degraded to down opens it at the down. Each row shows the down
  icon, the target and metric, when it started, how long it lasted (or
  "ongoing") and the down reason. Diagnosed outages show a cause pill
  (with a pulsing indicator while `Checking…` awaits delayed evidence) and a
  correlation tag distinguishing still-down peers (`Also down: …`) from
  already-recovered ones (`Also affected: … (recovered)`). A stretch BEACON
  could not measure is a separate grey row, "BEACON couldn't measure …",
  never an incident: BEACON's own fault is not a site outage. With none:
  "No incidents in the last 7 days".
- **Warnings.** Every degraded metric, one line each: the degraded icon,
  the target's name (a link to its page), the metric ("web-vitals /
  headers", a link to the target's page with that metric selected), its
  latest reason and how long it has been degraded ("for 3h"), longest
  standing first. The section is hidden when nothing is degraded.
- **Advisory trends.** The newest 20 baseline observations across every target,
  each with the target, the summary, the severity in words, how many times and
  how long ago; **Show more** shows up to 100. The section says "Automatically
  learned response-time baselines. Advisory only — never triggers downtime
  alerts." and uses no state colour or icon, so an advisory trend is never read
  as a health verdict. When there are no observations yet, the section stays
  hidden to avoid clutter.

The summary, problem cards and warnings follow the shared 5-second status
poll. The timeline, incidents, signals and sparklines refresh every minute, and at
once when a poll shows any metric changing state or a BEACON fault opening
or closing, so a new outage appears within one poll. Each section fails on
its own: its banner says so and it keeps the last data it loaded, without
blanking any other section. The home page shows no uptime figures; a
target's page does.

Incidents and the timeline come from the state changes BEACON records as
they are confirmed, not from alerts. A change to down, and a recovery
from down, is dated from the first probe of the run that confirmed it
(never before the change it follows), so an outage reads from its first
failing probe, as its alert's downtime does. A direct recovery from down
to up ends it at the first good probe of the recovery; a recovery through
degraded ends it at the probe that confirmed up. A
change inside a silence, one whose
alert was held by a cooldown or failed to send, and a target's first
confirmed state are all recorded. See "[Recorded state changes](configuration.md)" under
"[Configuration](configuration.md)".

**A target's page** (`#/targets/<name>`), top to bottom:

- a **header**: the target's worst state as an icon and in words with how
  long it has held ("degraded for 3m"; down counts from the first failing
  probe of the current down run), its name, its address (a URL with
  credentials, query and fragment hidden, or a host with its port), the
  **target's uptime**, such as `Up 99.2% 24 h · 99.8% 7 d · 99.9% 30 d`,
  a "Silenced until 14:30" badge while a silence holds the target's
  alerts, and **Silence**, **Edit** and **Delete**. The header uptime is
  the whole target's, as Reports computes it
  (`GET /api/targets/{name}/uptime`): the share of measured time in which none
  of its metrics was down, degraded counting as up, so it always agrees
  with `/api/reports` asked for the same window. A window with nothing
  measured reads `no data`. It is read again on every poll;
- for a heartbeat target, a **Ping URL** card above the metric cards showing
  its secret `/ping/<token>` URL with a one-click **Copy URL** button (which
  confirms with "Copied" or selects the field if the clipboard is unavailable)
  and example `curl` commands;
- a **card for every metric** the target has, each with the metric's name,
  its status icon and a headline: `uptime` its latency, `tls` the days left
  on the certificate, `perf` its TTFB with total time and size, `headers`
  how many of the checked headers are present and which are missing,
  `dns` how many addresses it resolved to, `content` "Found" or the phrase
  that is missing or present, `domain_expiry` the days left on the
  registration, `port` its connect time (`12 ms to connect`) and `ping`
  its average round trip and loss (`18 ms · 0% loss`, or `no reply`).
  Before a metric's first probe
  its card reads "not measured yet". A target BEACON could not start (a
  setting it refused) shows "not running" on every card with the reason,
  and a notice above the cards with a link to its edit form; its header
  pill stays "not measured". A probe BEACON could not take
  reads "not measured" (or "no response") with the reason, in grey. A
  metric that is down, degraded or not measured gets an edge in its state's
  colour. A card's reason takes its outcome's colour: red for down, the
  degraded colour for degraded, and muted grey for a skipped or unmeasured
  probe, so only a down reason reads red. The cards are buttons: clicking
  one, or pressing Enter or Space on it, selects that metric. Every value
  carries its unit, as the plugin declares it for that sample: "120 ms",
  "1.2 s" from a second up, "1.2 GiB", "54%" (one decimal below 10%:
  "2.5%"), "3.4/s", "31 days", durations as "45s", "2h 14m" or "3d 4h",
  counts with thousands separators, and a pass/fail check as "pass" or
  "fail";
- one big **chart** of the selected metric, headed by **this check's
  uptime**, such as `This check: 24 h 100% · 7 d 99.9% · 30 d 99.9%`
  (from `/api/uptime`, so it counts this metric's probes; see "Uptime"
  below), with range buttons for 24 h
  (the default), 7 d and 30 d, and a picker for which sample to draw,
  listing each sample by its label ("Response time", "Disk free",
  "Content-Security-Policy"). It opens on the metric's first declared
  sample that its latest probe reported, else on its first declared
  sample: latency for `uptime`, days remaining for `tls`, TTFB for `perf`,
  and for `headers` on a plain-http site Content-Security-Policy rather
  than an HSTS check that never runs there. The y axis reads in the
  sample's unit. It draws the average as a line
  over a soft fill and the min-max as a faint band, with a gap wherever a
  bucket holds no sample. A range with no samples reads "no samples in this
  range". The chart uses no state colours: it shows a trend, not a verdict.
  A series that only wobbles in its last digits (a steady 54.5% CPU) draws
  flat with plain labels, and time labels fall on round times, evenly
  spaced (whole minutes, hours or days, depending on the range);
- under the chart, the selected metric's **detail**, for the metrics that
  have one: the timing phase bar for `perf`, with a legend under it naming
  each phase beside its colour and time ("DNS 12 ms", "TLS 40 ms"), and
  the failing headers for `headers`, each named by its header
  ("Strict-Transport-Security");
- the selected metric's **history** table, newest first, in your local
  time, with a status icon in the outcome column and each reason
  coloured by its outcome, as on the cards. Each row's samples read as
  label and value in the metric's declared order, such as "Memory used
  54% · Memory available 1.2 GiB"; a stored sample the metric no longer
  declares follows by its stored name, and a row with none reads "-".
  Consecutive rows that would read exactly alike (outcome, status,
  reason and every sample as shown) fold into one row whose time cell is
  a button reading, say, "×42 · 00:35–00:42" (the date is added when the
  run spans days). Pressing it shows the run's rows in place, and it
  stays open across polls and **Load older**. A value that moves at all
  as shown (latency 1 ms apart) starts a new row, and so does a changed
  reason or status. The exception is a failed probe: consecutive down,
  not measured or skipped rows with the same outcome, status and reason
  fold whatever their latency or samples, so a long run of "no route
  to host" is one row. That row shows no latency and no samples, and the
  opened run shows each probe's own. It fetches 100 rows at a time and
  folds the rows it has loaded, so **Load older** fetches
  the next 100 and disappears once a page comes back short. Folding runs
  over every loaded row, so a run split between two pages joins once the
  older page arrives;
- the target's advisory **signals**: each with its severity, when it
  happened in your local time ("today 14:02", "yesterday 09:15",
  "23 Sept 22:05"; a repeated signal reads "today 10:00–10:42 · 5 times",
  with the exact RFC 3339 time on hover) and its summary. The card ends
  with a closed **Details** disclosure that names the analyst behind each
  signal (`web-vitals/baseline`) and holds each analyst's learning status (see
  "[Learning status](intelligence.md#learning-status)"), naming a missing input by its sample's label,
  not its stored name.

A metric with an open BEACON fault reads "BEACON fault since" and the
fault's start in the same local form ("BEACON fault since today 09:12").

The page opens on the metric a deep link names, else on its *worst* card:
a metric that is down, then one not measured, then one degraded, the
first in card order breaking a tie, else on the first metric. So a
degraded card listed early never hides a down one. Cards and the header
refresh on every poll. When the selected check has a new probe, the
history's newest page is read again and merged in (a run you opened stays
open), and the chart is read again only when it has no points yet and the
probe recorded the charted sample, or a bucket's width has passed (5 min on 24 h, 1 h on 7 d, 4 h on 30 d), never
on every poll. A refresh that fails leaves what is on screen and tries
again on the next poll.

**Deep links.** `#/targets/<name>?metric=<plugin>/<metric>` opens a target's
page with that metric selected, for example
`#/targets/shop?metric=web-vitals/tls`. Selecting a card rewrites the link
in place, so a reload or a shared link opens the same metric. An unknown
metric, or one that does not apply to the target, falls back to the metric
the page would open on anyway, with a note saying so. The home page's
problem cards and incident rows are such links.

**Reports** (`#/reports`) gives each target's figures for one calendar
month, in a form you can hand on. The **Month** picker offers the current
month ("September 2026 (so far)") and the eleven before it. A month runs
from local midnight on its first day to local midnight on the next
month's first day, in your browser's time zone, so "September" is your
September, daylight saving included; the current month stops at now.
Choosing a month loads it once: the page does not poll. The table has one
row per configured target, in `/api/status` order:

| Column | Means |
|---|---|
| Target | the target's name, with a button that shows its per-metric rows ("web-vitals / uptime") |
| Uptime | the share of *measured* time the target was not down, to two decimals rounded down, so any downtime never reads 100.00 %; "No data" when nothing was measured |
| Downtime | time the target was down ("25 min", "1 h 5 min", "2 d 3 h") |
| Incidents | how many outages started in the month ("2"); every incident is an outage, so the CSV's `down_incidents` always equals it |
| MTTR | mean time to recover: the mean length of the outages that ended in the month, whenever they started; ongoing ones are left out; "—" when none ended |
| Longest | the longest outage overlapping the month, an ongoing one measured to the month's end (or now); "—" when there was none |

The figures come from the same recorded state changes as the home page's
incidents and timeline, so a month's report always agrees with them.
Degraded counts as up, as in the target page's uptime. A target is down
while any of its metrics is confirmed down, and two metrics down at once
count once. On a metric's line, time BEACON could not measure (the metric
not yet known, or a BEACON fault outside an outage) is left out of
measured time, never counted as up; a fault during an outage leaves the
outage counted. A target's time counts as measured while any of its
metrics was measured, so one metric's unmeasured time still counts on the
target's line when another metric measured it: a two-hour BEACON fault on
`uptime` while `domain_expiry` reads up is two measured hours for the
target, and the target is up then unless a metric was down. The metric
lines under it show which metric was measured. An
incident is as on the home page: an outage, from its first failing probe
to the first good probe of a direct recovery to up, or to the probe that
confirmed up for a recovery through degraded, so incident counts, MTTR
and Longest count down runs only. A metric that was only ever degraded adds no incident, and a
degraded spell inside an outage is part of it. BEACON faults are never
incidents. One
that crosses a month end counts as an incident in the month it started,
counts towards MTTR in the month it ended, and its downtime splits between
the two. Every report is folded afresh, so past months follow the same
rule; changes recorded before this version keep the time of the probe
that confirmed them, so an older outage can start up to
`failure_threshold` probes late. Reports measure time between recorded
changes, as the target page's header uptime does, so the two agree for the
same window; the "This check" line by the chart counts probes, so it can
differ slightly.

**Download CSV** saves the month on screen as `beacon-report-YYYY-MM.csv`:
one line per target, then one per metric under it, with the columns
`month, from, to, target, plugin, metric, uptime_pct, measured_secs,
down_secs, incidents, down_incidents, mttr_secs, longest_secs`. `month` is
`YYYY-MM`; `from` and `to` are the window as the server served it (RFC
3339 UTC, the current month's `to` being the moment it was loaded). A
target's line leaves `plugin` and `metric` empty. Durations are whole
seconds, `uptime_pct` is unrounded, and a value with nothing to report
(uptime with nothing measured, MTTR with nothing ended) is an empty cell.
The file follows RFC 4180 (quoted where needed, CRLF line ends), and a text
cell starting with `=`, `+`, `-` or `@` is prefixed with `'` so a
spreadsheet never runs it as a formula; numbers are written as numbers.

**Printing.** The **Print / PDF** button (or the browser's Print) on the Reports
page prints the report alone: the sidebar, top bar, month picker and buttons
are hidden, the table takes the full width and every target's metric rows are
shown.

**Retention and accuracy.** A report is folded afresh from the recorded
state changes on every load, so it is only as complete as what the hourly
prune has kept (`[store] retention`, 90 days by default; the note under
the picker says so). Time before the prune horizon is counted as not
measured, because its changes may have been pruned: a month that has aged
out reads "No data", and a month partly out of retention is measured over
the part still kept. The horizon is now minus `[store] retention`, or the
oldest probe result still stored if that is later. So after raising
`[store] retention`, months the old setting already pruned keep reading
"No data" rather than a clean month: pruned history does not come back.
Within the horizon the figures are exact, even for a month whose earliest
changes have been pruned, because each kept change records the state
before it. An incident still counts in a month that reads "No data" when
its changes were kept (one still open when the prune ran keeps them back
to its start). To keep a month's report, download its CSV before it ages
out. Months before the upgrade that started recording state changes
(store schema v8, the release that added the home page's incidents) take
the first recorded change's earlier state as the state since the month
began, so they can be approximate.

**Phone width and keyboard.** Below 720 px wide the sidebar gives way to a
top bar with the wordmark, the worst state across every target and a
**Menu** button that opens the sidebar over the page; choosing an entry,
pressing Escape or clicking outside closes it. Notices about BEACON as a
whole ("Can't reach BEACON", and BEACON's own trouble) sit at the top of
the main pane, so they show at every width. The metric cards sit two
to a row (one to a row below 360 px), and a wide table scrolls sideways
inside its own box instead of widening the page. Everything is reachable
with Tab, with a visible focus ring, and a "Skip to content" link comes
before the sidebar. A heartbeat's example check-in commands are a
focusable region ("Example check-in commands"), so a keyboard can scroll
their long lines.

**Uptime.** The dashboard shows two figures, each "no data" (never 0%)
for a window in which nothing was measured, and in both degraded counts
as up and time or probes BEACON could not measure are left out, so BEACON
being unable to measure never lowers a site's uptime:

- **The target's uptime**, in a target page's header, is time-based and
  comes from the same fold as Reports: the share of measured time in which
  none of the target's metrics was down, each outage counted from its
  first failing probe. A check down from its very first probe reads about
  0%, as it does in Reports.
- **A check's uptime**, the "This check" line by the chart, is the share of
  that metric's measured probes that were up: up and degraded count as up,
  down counts against, and `unmeasured` probes (BEACON's own fault) and
  `skipped` probes are left out entirely. It is counted by probes, which
  equals time-weighted uptime at a fixed interval.

**Editing a target.** The edit form shows the target's own configuration:
its tuning overrides (timeout, the three thresholds and alert cooldown)
and every plugin setting it sets. The legacy `[[target]]` keys
`connect_timeout`, `degraded_above` and `expect_status` have no effect (the
live values are plugin settings, such as `[target.settings.web-vitals.uptime]`),
so the form does not show them; `GET /api/targets/{id}/config` still reports
them, and a save keeps them. The target-wide `interval` has no effect
either (each metric's own `interval` sets how often it runs; see
"[Configuration](configuration.md)"), so the form has no probe interval field; the
config view still reports it, and a save keeps it.

A save BEACON could not start (a setting a plugin refuses, such as an
exporter URL with no `http://`) is refused: the plugin's message shows just
above the Save button, after "Could not save target:", and is announced to a
screen reader; nothing is written, and the target keeps its running checks.

**One rule for a blank field: it uses the default.** Each field shows the
value the target sets, or nothing when it sets none. A blank field's
placeholder is the default it will use, such as "30s (default)": the core
tuning fields take theirs from the Settings page's defaults
(`GET /api/settings`), and a plugin setting from its plugin's declared
default. A field with no default (an opt-in, such as an exporter URL)
shows the kind of value it takes instead. If the defaults cannot be read
(the request fails or answers 401), the core fields
show plain hints such as "duration, e.g. 30s", and the form still loads
and saves. An on/off setting is a choice of "Default (on)" (or
"Default (off)"), "On" and "Off". Emptying a field the target set and
saving removes that key from `beacon.toml`, so the default applies again;
this holds for the tuning overrides, plugin settings and a host's Port
alike. A field that was blank and stays blank is not sent. If the
target's configuration could not be loaded, the form sends no removals at
all, so saving it never wipes a setting it did not show; its banner says
blank fields keep their current values. The note under **What to check**
reads "A blank field uses the default shown."

**Advanced.** A closed **Advanced** section at the end of the form holds
the fields most people never change: timeout, the failure, recovery and
degraded thresholds, alert cooldown, and every plugin's `interval`
settings, grouped by plugin and, within a plugin, by metric: each metric's
settings sit under its name, such as "web-vitals / tls", the name its card
has on the target page. On an edit it opens by itself when the target
sets any field inside it, so an override is never hidden. A heartbeat
target never fetches anything or reads as degraded, so its form has no
timeout or degraded threshold.

**What stands behind it.** Advanced also holds the target's
`[target.scope]`, which the cause verifier reads when the target goes
down (see "[The cause verifier](cause-verifier.md)"). It has five fields: **Proxmox guest**
(`pve1/ct/101`), **Proxmox node** (`pve1`), **Host target with the exporter**
(the name of a host target), and **systemd units** and **Docker containers**,
each a list separated by commas. The group shows for a website and a host; a
heartbeat is never diagnosed, so its form has none and a save keeps
whatever scope it has. Left untouched, the scope is not sent. Emptying all
five fields removes `[target.scope]` from `beacon.toml`. BEACON checks the
scope when you save, and a refusal appears under the field it is about
(the guest, node, or the exporter for anything about the exporter or its
lists) as well as above the Save button. Whether Proxmox or the exporter
can be read is not checked on save: the notes under the two fields say
what each needs.

The URL field shows the URL with any credentials, query and fragment
hidden, and a note says so when anything was hidden. Moving focus off the
URL field (or clicking **Check URL**) probes the first HTTP hop via
`POST /api/targets/probe-url` without following redirects; if the server
answers with a `301`/`302`/`303`/`307`/`308` redirect, an inline callout
shows the destination and lets you explicitly choose **Use `<location>`**
(updates the URL field), **Follow redirects instead** (sets `follow_redirects`
to `5` on `web-vitals / uptime` and `web-vitals / perf` while keeping the
original URL), or **Keep as-is** (dismisses the callout without changing
anything). Ignoring the callout and clicking Save never silently modifies
your URL or settings. When a plain `http://` URL is entered, an inline hint
under `web-vitals / headers` notes that TLS checks are skipped and security
headers are advisory-only unless you explicitly require headers below.
The URL is sent only
if you change its text to something other than blank, so saving an edit, a
rename included, keeps the configured URL and its credentials. That holds
when the configuration could not be loaded too: the URL field is then
empty, and left empty it keeps the configured URL. To change the URL, type the whole new
one, credentials included.

**Website, host or heartbeat.** The add and edit forms ask **What to check**:
**Website (URL)** shows the URL field, **Host** shows a Host field
(a DNS name or IP address) and an optional Port field (1-65535; emptying
a configured port and saving removes it), and **Heartbeat** creates a scheduled
check-in target with a generated ping URL (see "[Heartbeats](heartbeats.md)"). Editing a
host target opens on Host. On Host targets, leaving the Exporter URL blank and
moving focus off the Host field (or clicking **Detect exporter**) automatically
probes `:9100/metrics` and `:9182/metrics` via `POST /api/targets/probe-exporter`,
filling the URL when an exporter answers or revealing an inline install hint
with a **Re-check** button when neither answers. Only the plugin settings that can apply to the
chosen kind are shown -- Web Vitals for a website, Network and Host for a
host --
and switching kind hides the other kind's settings, which are then not
sent. The form checks a host as the server does, before saving: a scheme,
a path, a space or a port written into the Host field (`db.internal:5432`)
is a field error saying what to write instead, as is a port outside
1-65535. Each plugin's settings are grouped under the same metric names,
so a repeated label such as "Warn at (days remaining)" is told apart by its
group. Switching a URL target to Host and saving drops its URL from
`beacon.toml`; switching back to Website needs the whole URL typed in,
because the form never had the redacted one to send.
