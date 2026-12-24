# Monitoring BEACON

BEACON watches your sites; these two endpoints let the rest of your stack
watch BEACON.

## `/api/ready` and `/api/health`

| | `/api/health` | `/api/ready` |
|---|---|---|
| Asks | Is the process up? (liveness) | Can BEACON still do its job? (readiness) |
| Checks | Nothing: it always answers `200 {"status":"ok"}` while the server runs. | The store can read **and** write, no probe task has stopped, and every configured target is running. |
| Token | None | None |

`/api/ready`'s store check reads the database and then updates a one-row
`heartbeat` table. The write is the point: a full disk, a read-only
filesystem or a locked database fail it while reads still pass. The task
check counts BEACON's probe tasks, one per (target, metric), and fails when
any has stopped (a panic, say) and so leaves its target unmonitored.

- **200**, every check passed:
  `{"status":"ready","store":"ok","tasks":{"running":3,"stopped":0},"targets_not_running":0}`
- **503**, anything else:
  `{"status":"not_ready","store":"write failed","tasks":{"running":3,"stopped":0},"targets_not_running":0}`
  or
  `{"status":"not_ready","store":"ok","tasks":{"running":3,"stopped":0},"targets_not_running":1}`

`store` is `ok`, `read failed`, `write failed` or `timed out`. Each check
has 2 seconds, so a stuck store reports `timed out` rather than hanging the
caller. If a reload holds the probe tasks longer than that, `tasks` is
`null` and readiness does not fail on it, since a reload in progress is not
a fault. The endpoint needs no token, so its body never carries error text,
paths or target names: the full error goes to BEACON's log at `warn`.
The dashboard reads `/api/ready` every 15 seconds, with every third status
poll (each read writes the heartbeat row), and shows what it reports on
every page (see "[Web interface](web-interface.md#dashboard)").

**A target that is configured but not running.** A setting in
`beacon.toml` that its plugin refuses (a ping `count` of 500, an exporter
URL with no `http://`), found at start or on a reload, leaves that target
configured with nothing probing it. A target save from the dashboard or
the API is refused before it can write such a setting, so this comes from
a hand edit, a save of the defaults (Settings, `PUT /api/settings`, which
is not checked this way), or a build that fails only after the file was
written (that save answers `502`). It shows in three places: `targets_not_running` here counts it (a
count only, never its name), `/api/status` lists every metric of it as
`unknown` with `last_reason` `not running: <why>` whatever was stored
before, and BEACON logs one `ERROR` line naming it and the reason at each
start or reload (see "Logs"). It clears when the setting is fixed, from
the target's edit form or in the file and then any save or a restart, or
when the target is deleted. A target already running whose new settings
cannot be built keeps running on its previous ones and does not fail
readiness, but it logs an `ERROR` line too, since it will not start after
a restart.

**Until it clears, the container reads unhealthy.** A tool that restarts
unhealthy containers (autoheal, an orchestrator's liveness probe pointed
at `/api/ready`) will restart BEACON in a loop while a target cannot be
built: each start finds the same setting and fails readiness again. A
restart fixes nothing. The fix is that target's settings, which the
`ERROR` line and `/api/status`'s `last_reason` name.

Readiness does not repair anything. A stopped probe task is started again
by the next configuration change made through the GUI or API (a target
added, edited or removed, or a settings save), or by restarting BEACON. A
target that is not running because its settings cannot be built is not
started by a restart either: only fixing the setting starts it.

**The container `HEALTHCHECK` asks readiness.** It runs
`beacon --health-check` every 30 seconds (3-second timeout, 3 retries),
which GETs `/api/ready` on loopback. A non-2xx answer marks the container
unhealthy, and `docker inspect` shows the line it printed, such as
`health check failed: 503 Service Unavailable {"status":"not_ready",...}`.
Docker itself only reports the container as unhealthy; restarting it is up
to whatever watches that status. Point a load balancer or orchestrator at
`/api/ready` to route on readiness, and at `/api/health` for a check that
only restarts a hung process.

## When the database cannot be written

A full disk or a read-only data volume stops BEACON writing its database.
Alerting carries on:

- **What still works.** Probes run, thresholds keep counting, and each
  change of state is alerted once, as with a healthy database. BEACON keeps
  each check's newest state in memory and carries on from it.
- **What does not.** Probe results and state changes are not recorded, so
  charts, incidents and reports have a gap for the time it lasts. The
  dashboard and `/api/status` show each check's last saved state and last
  recorded probe, not what the probes see now. The dashboard says so at
  the top of every page once `/api/ready` has reported it three times in a
  row (about 45 seconds), until it reports the store ok again. Reminders are not sent,
  since BEACON cannot record that it sent one.
- **Heartbeat check-ins.** A job's check-in is answered `503` with `store
  unavailable` and is not stored, so the job's `curl -f` sees the error.
  BEACON still counts the check-in while it keeps running, so the
  heartbeat does not read Down for it. A `/fail` check-in is counted the
  same way and reads Down as usual.
- **A restart meanwhile.** The state held in memory is lost: each check
  resumes from its last saved state, so a change confirmed during the
  failure may be announced again, or its recovery missed. Check-ins that
  were answered `503` are lost too.
- **How it ends.** Once writes work again, each check's state is saved on
  its own next probe.

**How you are told.** BEACON checks every 30 seconds that it can write its
database (the same read and heartbeat write `/api/ready` makes). After
three failed checks in a row it logs, once, at `error`:

```
BEACON cannot write its database (write failed): probes are not being recorded, and each check's state is held in memory only, so a restart now would lose it. Alerts are still sent. This is BEACON's own fault, not any target's: check the disk and the data volume.
```

The bracket says which part failed: `write failed`, `read failed` or
`timed out` (a check that takes over 10 seconds). After three good checks
in a row it logs, once, at `warn`:

```
BEACON can write its database again: each check's state is saved on its next probe.
```

The dashboard shows, on every page:

```
BEACON cannot write its database (write failed). Alerts are still sent, but nothing new is being recorded: what the dashboard shows is each check's last saved state, not what the probes see now. This is BEACON's own problem, not any target's: check the disk and the data volume.
```

A disk that flips between full and not faster than that is not announced.
Meanwhile `/api/ready` answers 503 with `"store":"write failed"`, and the
container turns unhealthy. No alert is sent to a notifier for it: the
alerts you route are about your targets, and this is BEACON's own problem.

The same carry-on covers one check whose stored state cannot be read: its
probes continue from the state BEACON holds for it, and the next save
rewrites the row. A row that cannot be read from the first probe after a
start has nothing held to carry on from, so that check's probes are skipped
and logged (`could not load state; skipping evaluation`) until the row is
fixed.

## `/metrics`

`GET /metrics` returns Prometheus text format 0.0.4
(`text/plain; version=0.0.4; charset=utf-8`). It covers exactly the pairs
`/api/status` lists: each configured target with each metric that applies
to it. Every family is a gauge. Each series of these carries `target`
(the target's name), `plugin` and `metric` labels:

| Family | Extra labels | Value |
|---|---|---|
| `beacon_target_state` | `state`: `up`, `degraded`, `down`, `unknown` | `1` for the pair's current confirmed state and `0` for the other three. A pair never probed is `unknown`. |
| `beacon_target_state_since_seconds` | | When the pair entered its state, as Unix time: for a down pair, the first failing probe of its current down run, as `/api/status`'s `since`. Absent until it has a state. |
| `beacon_probe_last_timestamp_seconds` | | When the pair was last probed, as Unix time. Absent until the first probe. |
| `beacon_probe_latency_seconds` | | The latest probe's round-trip latency, in seconds. Absent when it had none. |
| `beacon_probe_sample` | `sample` | Each named reading of the latest probe, as stored and in its own unit (`latency_ms`, `days_remaining`, ...). |
| `beacon_fault_open` | | `1` while BEACON cannot measure the pair (its own fault, not the site's), else `0`. |
| `beacon_uptime_ratio` | `window`: `24h`, `7d`, `30d` | (up + degraded) / (up + degraded + down), from 0 to 1. |

Three more carry no pair labels:

| Family | Labels | Value |
|---|---|---|
| `beacon_ready` | | `1` when `/api/ready` would answer 200, else `0`. |
| `beacon_tasks_stopped` | | Probe tasks that have stopped. Absent when a reload left the count unknown. |
| `beacon_build_info` | `version`, `commit` | Always `1`; `version` is BEACON's version and `commit` the commit it was built from (see "Which build is running"). |

`beacon_uptime_ratio` uses the same definition as `/api/uptime` (see
"[Uptime](web-interface.md#dashboard)"): degraded counts as up, and `unmeasured` and `skipped`
probes are counted nowhere, so BEACON's own inability to measure never
lowers a site's figure. **A window in which nothing was counted has no
series at all**, never `0`: 0 would read as a total outage, when the truth
is that there is no data. Alert on `beacon_uptime_ratio` falling, and on
`beacon_fault_open` or a missing series separately.

**A stopped probe task leaves its pair's last state in place.** If the
task probing a pair dies, nothing records a new result for it, so
`beacon_target_state` keeps reporting the last confirmed state (`up`
included) and `beacon_uptime_ratio` keeps its last figure, while the site
itself is no longer watched. The state series cannot catch an outage that
starts after that, so alert on these as well:

- `beacon_ready == 0` (a probe task has stopped, the store cannot be
  written, or a configured target is not running because its settings
  cannot be built), or `beacon_tasks_stopped > 0` (a probe task has
  stopped). `/metrics` keeps a not-running target's pairs at their last
  stored state, as it does for a stopped task; `/api/status` reads them
  `unknown`.
- A stale `beacon_probe_last_timestamp_seconds`: for example
  `time() - beacon_probe_last_timestamp_seconds > 3 * <interval>`, with the
  pair's probe interval in seconds, so a pair nothing is probing any more
  alerts even when the task count is unknown.

Every family keeps its `# HELP` and `# TYPE` lines even when it has no
series. Label values are escaped (`\\`, `\"`, `\n`), so any target name is
safe, and a reading that is not a finite number is written `NaN`, `+Inf` or
`-Inf`. If the store cannot be read, `/metrics` answers `500`.

**The metrics token.** Set `BEACON_METRICS_TOKEN` (or `--metrics-token`) to
give a scraper a credential that unlocks `/metrics` and nothing else:
`/api/*` never accepts it. `/metrics` accepts either the metrics token or
the API token as `Authorization: Bearer <token>`, and refuses anything else
with `401`, including a missing header and any scheme other than `Bearer`.
Without a metrics token, `/metrics` needs the API token. An empty
`BEACON_METRICS_TOKEN` counts as unset. The metrics token does not let
BEACON listen on a non-loopback address: only `BEACON_API_TOKEN` does. With
neither token set, BEACON is loopback-only and `/metrics` is open, as
`/api` is.

A wrong token on `/metrics` counts toward the same back-off as one on
`/api/*` (see "[Web interface](web-interface.md)"), and a scrape from a refused address
is a `429`, with either token. A scraper configured with one wrong token
repeats that one token, so it counts once a minute and is never refused for
it.

A Prometheus job, reading the token from a file so it stays out of the
config:

```yaml
scrape_configs:
  - job_name: beacon
    authorization:
      credentials_file: /etc/prometheus/secrets/beacon-metrics-token
    static_configs:
      - targets: ["beacon.internal:8080"]
```

`authorization` sends `Bearer` by default, and `/metrics` is the default
path, so nothing else is needed.

## Which build is running

Every build between releases has the same version, so each build is also
stamped with the commit it was built from. `beacon --version` prints
`beacon 0.1.0 (0123456789ab)`, the `beacon started` log line carries
`version` and `commit` fields, and `/metrics` has
`beacon_build_info{version="0.1.0",commit="0123456789ab"} 1`.

A build from a git checkout (`cargo build`) takes the commit from git on
its own. A Docker build cannot, because `.git` is not in its build context,
so pass the commit in when building from source:

```bash
docker build --build-arg BEACON_COMMIT=$(git rev-parse --short=12 HEAD) -t beacon:latest .
```

Without `--build-arg`, the commit reads `unknown`. The commit is HEAD's,
so a build with uncommitted changes reports the commit they sit on.

## Logs

BEACON logs to standard output: one line per probe, plus lines for targets
added or removed, alerts held by a silence or a cooldown, alerts no
notifier took, and the hourly prune. A probe line is about
200 bytes in Docker's log file, and a web target at the default intervals
is probed about four times a minute, so ten web targets write about 12 MB a
day.

Docker's default `json-file` log driver never rotates or deletes a log, so
cap it: `--log-opt max-size=20m --log-opt max-file=5` on `docker run`, or
the `logging:` block in `docker-compose.example.yml`, keeps at most five
20 MB files, about a week at that size. The log is for diagnosing BEACON
itself: probe results, state changes and alerts are in the database either
way. `RUST_LOG=warn` drops the per-probe lines entirely.

Two `warn` lines report wrong tokens (see "[Web interface](web-interface.md)"):

- `wrong token presented`, once for each wrong token that is counted, with
  `addr` (the address the connection came from, or `unknown`) and `on`
  (`api` or `metrics`). The same wrong token sent again within the minute
  writes no second line.
- `refusing tokens from this address`, once when a refusal starts, with
  `addr`, `on` and `secs`, the length of the refusal. Requests refused
  during it write nothing.

No log line carries a token: not the one presented, not a configured one.

Two lines say when BEACON cannot write its database, each logged once (see
"[When the database cannot be written](#when-the-database-cannot-be-written)"):

- `BEACON cannot write its database (…)`, at `error`, after three failed
  checks 30 seconds apart.
- `BEACON can write its database again`, at `warn`, after three good ones.

While it lasts, `could not record probe result` and `could not save state`
are still logged at `error` for every probe.

At start and after every save from the web interface, BEACON logs one
`warn` line for each key in `beacon.toml` it does not read:
`beacon.toml: <table> has an unknown key "<key>"; …` (see "[Keys BEACON
does not know](configuration.md)").

Two `ERROR` lines report a target whose settings could not be built, once
per start or reload, each with `target` (the name) and `error` (the
plugin's reason, as `could not prepare <plugin>/<metric> for target
<name>: <why>`):

- `target is configured but not running: its metrics could not be built,
  so nothing probes it`: nothing probes the target, and readiness fails
  (see "A target that is configured but not running" above).
- `target keeps running with its previous settings: its saved settings
  could not be built, and it will not start after a restart`: a reload
  found the target's new settings unbuildable while its older ones still
  run.

A save refused for the same reason (a `400` from the dashboard or the API)
logs neither: nothing was written and nothing changed.
