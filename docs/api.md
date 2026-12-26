# API

The read API reports every applicable metric of every registered plugin, per
target. For `web-vitals` that is `uptime`, `perf` and `headers` on every
URL target, `tls` on an https target, `dns` on a target named by host name,
`domain_expiry` on a target whose host name has at least two labels and is
not under a private or special-use suffix (see
[Configuration](configuration.md#web-vitalsdomain_expiry)), or whose
settings name a `domain`, and `content` on a target whose `content` settings name a phrase; no
`web-vitals` metric applies to a host or heartbeat target. For `network` it
is `ping` on every host target and `port` on a host target with a port. For
`heartbeat` it is `checkin` on every heartbeat target, and on nothing else.
For `host` it is `exporter`, `cpu`, `memory`, `disk_space` and `disk_io` on a
host target whose `exporter.url` is set, `service` on such a target when
`names` is also set, `traffic` on a host target whose `traffic.url` is
set, and Proxmox-backed `cpu`, `memory` and `disk_space` on any host or URL
target without `exporter.url` that carries a Proxmox `guest` or `node` scope
when `[evidence.proxmox]` and `BEACON_PROXMOX_TOKEN` are configured; no
`host` metric applies to a heartbeat target.
A metric that
does not apply to a target (TLS on a plain-http target, DNS on an
IP-address target, `port` on a URL target) is not listed for it.

Every target in `/api/status` and `/api/targets` carries `address` and
`kind`. `kind` is `"url"`, `"host"` or `"heartbeat"`. `address` is what the
target points at: for a URL target, the URL with credentials, query and
fragment removed; for a host target, the host, with `:port` when it has one
(`db.internal`, `db.internal:5432`, `[2001:db8::1]:22` for IPv6); for a
heartbeat target, the literal `heartbeat`, never its token. It replaces the
`url` field earlier versions returned, with no alias.

Without the API token every path under `/api` answers `401`, whether or not
it exists; only `/api/health` and `/api/ready` need no token. When
`BEACON_DISPLAY_TOKEN` (`--display-token`) is set, it unlocks strictly `GET`
on `/api/status`, `/api/incidents`, `/api/timeline`, `/api/uptime`,
`/api/silences`, `/api/targets/{name}/series` and `/api/targets/{name}/uptime`
for always-on wall screens, and receives `401` on `/api/settings`,
`/api/targets/{name}/config`, `/api/targets/probe-exporter`,
`/api/targets/probe-url`, `/metrics`, and every write route. An unknown
path is a JSON `404` (`{"error":"not found"}`) only with the token. After
ten different wrong tokens from one address within a minute, every request
from that address that carries a token is answered `429` for one minute,
with a `Retry-After` header giving the whole seconds left and the body
`too many wrong tokens from this address; retry in N seconds`. See "[Web
interface](web-interface.md)".

| Route | Returns |
|---|---|
| `GET /api/status` | Each target's config (`name`, `address`, `kind`, the resolved tuning values) plus a `metrics` array: one entry per applicable (plugin, metric) with its state, last probe and latest samples (e.g. `"samples": {"days_remaining": 11.0}`). `since` is when the metric entered its state: for a down metric, the first failing probe of its current down run (as its alert reads it; after down, degraded and down again this is the second run's start, later than its incident's `started_at`); for any other state, the probe that confirmed it. `last_reason` says, readably, why the latest probe was down, unmeasured or skipped (`null` after a success), and `beacon_fault_since` is when an open BEACON fault began (`null` when none is open; a BEACON fault is BEACON's own inability to measure, never the site's state). A metric not yet checked is listed as `unknown`, never omitted. A target BEACON could not start (its metrics failed to build at start or on a reload, and no older definition of it is still running) lists every metric as `state` `unknown`, `last_outcome` `unmeasured`, `since`, `last_probe_at`, `last_latency_ms` and `beacon_fault_since` `null`, `samples` empty, and `last_reason` `not running: <why>`, whatever was stored before; `/api/ready` answers `503` meanwhile. A reload lists such a target, as a restart does. `declared_samples` lists every sample the metric declares, in declared order, each as `{name, unit, label}`: `name` is the stored name (the key in `samples` and history), `label` the name a person reads (`"Disk free"`, `"Strict-Transport-Security"`), and `unit` one of `"ms"`, `"seconds"`, `"hours"`, `"bytes"`, `"percent"`, `"per_second"`, `"days"`, `"count"` or `"check"` (a pass/fail, 1 or 0). For example `"declared_samples": [{"name": "free_bytes", "unit": "bytes", "label": "Disk free"}]`. The dashboard's chart opens on the first of them the latest probe reported. |
| `GET /api/targets` | Each target's config only, with `address` and `kind`. |
| `POST /api/targets/probe-exporter` | Probe a bare hostname or IP for `node_exporter` on `:9100` or `windows_exporter` on `:9182`. Body `{"host": "<hostname-or-ip>"}` only: schemes, paths, queries, credentials, ports, whitespace and control characters are a `400`. Probes only `http://<host>:9100/metrics` and `http://<host>:9182/metrics`, concurrently, with no redirects, a 2 s timeout and a 512 KiB body cap. Returns `200` with `{found, url, platform, has_services}`: `platform` is `"node_exporter"` or `"windows_exporter"` (`null` when not found), `url` is the detected metrics URL (`null` when not found), and `has_services` says whether `node_systemd_unit_state` or `windows_service_state` is present. No exporter found is `200` with `found: false`; transport errors are never returned. Requires the API token (`BEACON_DISPLAY_TOKEN` is denied). |
| `POST /api/targets/probe-url` | Probe a website URL for a first-hop redirect without following it or reading the response body. Body `{"url": "<http-or-https-url>"}`. Empty URLs, control characters, non-`http(s)` schemes (`file://`, `ftp://`, etc.) and URLs without a host are a `400`. Uses a single `GET` with redirects disabled, a 1.5 s connect timeout and a 3 s total timeout. Returns `200` with `{status, redirected, location, scheme_upgrade}`: `status` is the first-hop HTTP status (`null` when unreachable), `redirected` is true for `301`/`302`/`303`/`307`/`308` with a valid `http(s)` `Location`, `location` is the resolved redirect target with credentials redacted (`null` when not redirected), and `scheme_upgrade` is true when redirecting from `http://` to `https://`. Transport/DNS/TLS errors return `200` with `status: null` and never leak internal details. Requires the API token (`BEACON_DISPLAY_TOKEN` is denied). |
| `GET /api/targets/{name}/history?plugin=&metric=&limit=&before=` | One metric's probe history, newest first, with samples. `plugin` and `metric` are required. `limit` defaults to 100 (at most 1000). `before`, an RFC 3339 time, returns only rows strictly older than it, for paging; a malformed `before` is `400`. Rows share whole-second timestamps, so to page without skipping rows, pass the oldest row's `at` plus one second and drop the rows you already hold, as the GUI does. An unregistered (plugin, metric) pair is `400`; a registered metric that does not apply to the configured target is `404`. |
| `GET /api/targets/{name}/series?plugin=&metric=&sample=&range=` | One sample of one metric, bucketed for a chart: `{range, bucket_secs, points}`. `range` is `24h` (the default, 5-minute buckets), `7d` (hourly) or `30d` (4-hourly); anything else is `400`. `sample` is required and must be one the metric declares, or it is a `400` naming the allowed samples. Each point is `{at, min, avg, max, count}`, where `at` is the bucket start, aligned to a multiple of `bucket_secs` since the Unix epoch so a chart does not shift between polls. Points are oldest first, and buckets with no samples are omitted. `plugin` and `metric` are validated as for `history`. |
| `GET /api/uptime` | Uptime for every configured target and applicable metric, in `/api/status` order: `{target, plugin, metric, windows}`, where `windows` has `24h`, `7d` and `30d`, each `{up, counted, pct}`. `up` counts up and degraded probes, `counted` counts up, degraded and down probes, and `pct` is `up / counted * 100`, or `null` when nothing was counted. `unmeasured` and `skipped` probes are counted nowhere. See "[Uptime](web-interface.md#dashboard)". |
| `GET /api/targets/{name}/uptime` | One target's time-based uptime, as a target page's header shows it: `{"windows": {"24h": …, "7d": …, "30d": …}}`, each window `{pct, measured_secs, down_secs}` over the last 24 hours, 7 days or 30 days up to now. Each is folded exactly as `/api/reports` folds that target over the same window (the same recorded changes, the same prune horizon, the same roll-up), so the two agree: `measured_secs` is time any of its metrics was measured, `down_secs` time any was confirmed down (two at once count once), and `pct` is `(measured_secs - down_secs) / measured_secs * 100`, or `null` when nothing was measured, never 0 or 100 for time nothing measured. Degraded counts as up. An unconfigured target is a JSON `404`. See "[Uptime](web-interface.md#dashboard)" and the example below. |
| `GET /api/targets/{name}/config` | The target's own `[[target]]` section, as configured and not resolved against `[defaults]`: `name`, `kind` (`"url"`, `"host"` or `"heartbeat"`), `url`, `url_redacted`, `host` and `port`, the tuning overrides (`interval`, `timeout`, `failure_threshold`, `recovery_threshold`, `degraded_threshold`, `alert_cooldown`; `null` when not set; `interval` has no effect, see "[Configuration](configuration.md)"), `scope` (the target's `[target.scope]` as written: `guest`, `node`, `exporter`, `units` and `containers`; `null` when it has none), the legacy `[[target]]` keys `connect_timeout`, `degraded_above` and `expect_status` (reported as configured, but with no effect: their live values are in `settings`, under `web-vitals -> uptime`) and `settings` (`plugin -> metric -> {key: value}`), and `ping_path`. `url` has credentials, query and fragment removed, and `url_redacted` is `true` when that removed anything. For a host target `url` is `""`, `url_redacted` is `false`, `host` is the host as written and `port` is the port, or `null` when unset; for a URL target `host` and `port` are `null`. For a heartbeat target `url` is `""`, `url_redacted` is `false`, `host` and `port` are `null`, and `ping_path` is `/ping/<token>`, the path its job calls; `ping_path` is `null` for every other target. This is the only response that carries a heartbeat token, so the GUI can show the ping URL to copy into the job. An unconfigured target is `404`. |
| `GET /api/plugins` | Every registered plugin's UI manifest, in registration order: `plugin_id`, `nav_label`, `settings_schema` (one `{key, label, kind, help, metric_id, default}` per setting the form offers, where `default` is the value the setting takes when unset, written as a person would type it (`"30s"`, `"90"`, `"true"`), or `null` for a setting with none, such as an opt-in URL; the target form shows it as a blank field's placeholder) and `target_kinds`, the address kinds the plugin's metrics can apply to: `["url"]` for `web-vitals`, `["host"]` for `network`, `["heartbeat"]` for `heartbeat`, `["host"]` for `host`. The target form shows a plugin's settings only for a target of one of those kinds. |
| `GET /api/targets/{name}/signals?limit=` | Advisory signal episodes from analysts, newest first (`limit` defaults to 50). Each entry has `target` (the target's name), `first_at` and `last_at` (RFC 3339: when the episode's first and latest signal were observed), `count` (how many signals it holds), `plugin`, `analyst`, `severity` (`info`, `warning` or `critical`: the worst seen in the episode), and the latest signal's `summary` and `detail`. Signals never change a state and never appear in `/api/status`. See "[Episodes](intelligence.md#episodes)". |
| `GET /api/signals?limit=` | Advisory signal episodes across every configured target, newest `last_at` first: the home page's signals section. `limit` defaults to 50 and is clamped to 1..=1000. Each entry is as for `/api/targets/{name}/signals`, `target` included. A removed target's episodes are not listed. |
| `GET /api/incidents?range=` | Incidents and BEACON faults overlapping the last `range`, newest `started_at` first; ongoing ones are always included. `range` is `24h`, `7d` (the default) or `30d`; anything else is `400`. Each entry has `kind` (`incident` or `beacon_fault`), `target`, `plugin`, `metric`, `started_at` and `ended_at` (RFC 3339; `ended_at` is `null` while ongoing), `worst` (always `down` for an incident, since incidents are outages; `null` for a BEACON fault), `reason` (readable, as `last_reason`: the incident's first down reason, or the fault's reason; `null` when there is none), and `cause` (the deterministic Cause Verifier diagnosis `{cause, pending, evidence, changes, also_down, answer}`, or `null` for a BEACON fault; see "[The cause verifier](cause-verifier.md)"). An incident opens on a confirmed down, stays open through degraded, and closes on a confirmed up; `started_at` is the outage's first failing probe; `ended_at` is the first good probe of the recovery for a direct down to up, or the probe that confirmed up for a recovery through degraded. A metric only ever degraded has no incident. A BEACON fault never opens, extends or closes one. Configured targets and their applicable metrics only. See the example below. |
| `POST /api/incidents/answer` | Record whether a `clean_stop` outage was planned (`{"target_id", "plugin", "metric", "started_at", "answer": "planned" \| "not_planned", "answered_by"}`), applying to every incident in the same diagnosis group. Returns the updated `cause` object (`200`), or `400`/`404` on invalid input or unknown incident. See "[The cause verifier](cause-verifier.md)". |
| `GET /api/reports?from=&to=` | Uptime, downtime, incidents, mean time to recover and the longest incident over one window, per configured target and per applicable metric: the Reports page's data. `from` and `to` are RFC 3339 times with any offset, kept to the whole second; `to` is clipped to now. `400`, with a message naming the problem, when either is missing or does not parse, `from` is in the future, `from` is not before `to` after clipping, or the window is over 366 days. The response is `{from, to, targets}`: `from` and `to` as served (RFC 3339 UTC), and `targets` in `/api/status` order, each `{name, uptime_pct, measured_secs, down_secs, incidents, down_incidents, mttr_secs, longest_secs, metrics}`, with `metrics` holding one `{plugin, metric, ...}` line per applicable metric with the same figures. `measured_secs` is the window minus time BEACON could not measure; `down_secs` is time confirmed down (a target's counts two metrics down at once once); `uptime_pct` is `(measured_secs - down_secs) / measured_secs * 100`, or `null` when nothing was measured; `incidents` started in the window, and `down_incidents` equals it, since every incident is an outage (the field keeps the response's shape); `mttr_secs` is the mean length of incidents that ended in the window (`null` when none did); `longest_secs` is the longest incident overlapping the window, an ongoing one measured to `to` (`null` when none). A removed target is not reported. See "[Reports](web-interface.md#dashboard)" and the example below. |
| `GET /api/timeline?range=` | Every configured target's state over the last `range`: `{range, from, to, targets}`. `range` is `24h` (the default), `7d` or `30d`; anything else is `400`. `from` and `to` are the window's RFC 3339 bounds, `to` being now. `targets` lists `{name, metrics}` in `/api/status` order, and each metric is `{plugin, metric, segments, faults}`: `segments` are `{from, to, state}` (`state` is `up`, `degraded`, `down` or `unknown`), oldest first, covering exactly `from` to `to`, and `faults` are the `{from, to}` intervals of BEACON faults, clipped to the window. It stays per metric; the GUI rolls each target up to its worst metric. See the example below. |
| `GET /api/targets/{name}/analysts` | Each analyst's learning status for the target, sorted by plugin then analyst: `plugin`, `analyst` and `status`, whose `state` is `learning` (with `seen` and `needed`), `ready`, `not_applicable` (with `missing`) or `disabled` (with `reason`). An unconfigured target is `404`. See "[Learning status](intelligence.md#learning-status)". |
| `GET /api/silences` | Active and upcoming silences, soonest start first: `{id, target, starts_at, ends_at, reason, status}`. `target` is the target's name, or `null` for a silence on every target. `starts_at` and `ends_at` are RFC 3339 in UTC, and `ends_at` is exclusive. `status` is `active` or `upcoming`. See "[Silences](alerting.md#silences)". |
| `POST /api/silences` | Create a silence from `{target, starts_at, ends_at, duration, reason}`. `target` is a configured target's name; `null` or absent silences every target. `starts_at` (RFC 3339, any offset) defaults to now. Give exactly one of `ends_at` (RFC 3339) and `duration` (a humantime duration such as `"1h"`). `reason` is optional, at most 200 characters. Times are kept to the whole second. `201` with the silence as `GET` reports it. `400`, storing nothing, when the target is not configured, a time or duration does not parse, both or neither of `ends_at` and `duration` are given, the end is not after both the start and now, or the silence is longer than 7 days. |
| `DELETE /api/silences/{id}` | End an active silence now, or cancel an upcoming one: `204`. `404` when it has already ended or never existed. |
| `POST /api/notifiers/test` | Send one test alert through every configured notifier: `200` with one `{kind, host, ok, error}` per notifier, in the order they are built (webhooks in file order, then email), for example `[{"kind": "email", "host": "smtp.example.com", "ok": false, "error": "…"}]`. `kind` is `webhook` or `email`, `host` is the host it delivers to (never a full URL), and `error` is `null` when `ok`. An empty list when nothing is configured. See "[Test alerts](alerting.md#test-alerts)". |
| `GET /api/ready` | Readiness, with no token: `200` when the store can read and write, no probe task has stopped and every configured target is running, else `503`. `targets_not_running` counts the configured targets whose metrics could not be built. The body holds fixed strings and counts only. See "[Monitoring BEACON](monitoring-beacon.md)". The dashboard reads it with every third status poll, every 15 seconds. |
| `GET /metrics` | Every target's state, latency, readings and uptime in Prometheus text format. It sits at the root, not under `/api`, and takes the metrics token or the API token. See "[Monitoring BEACON](monitoring-beacon.md)". |
| `GET`, `POST` or `HEAD /ping/{token}` and `/ping/{token}/fail` | A heartbeat job's check-in, with no API token: the heartbeat token in the path is the secret. `200` with `OK`, or an empty `404` for a token no target holds. It sits at the root, not under `/api`. See "[Heartbeats (cron jobs and backups)](heartbeats.md)". |

Example responses, trimmed. `GET /api/incidents` with one closed outage and
one BEACON fault still open:

```json
[
  {
    "kind": "beacon_fault",
    "target": "shop",
    "plugin": "web-vitals",
    "metric": "tls",
    "started_at": "2026-09-26T16:40:05+00:00",
    "ended_at": null,
    "worst": null,
    "reason": "probe could not run"
  },
  {
    "kind": "incident",
    "target": "api",
    "plugin": "web-vitals",
    "metric": "uptime",
    "started_at": "2026-09-26T14:02:11+00:00",
    "ended_at": "2026-09-26T14:20:41+00:00",
    "worst": "down",
    "reason": "unexpected status 503"
  }
]
```

`GET /api/timeline` for that `api` outage (one metric shown):

```json
{
  "range": "24h",
  "from": "2026-09-25T17:00:00+00:00",
  "to": "2026-09-26T17:00:00+00:00",
  "targets": [
    {
      "name": "api",
      "metrics": [
        {
          "plugin": "web-vitals",
          "metric": "uptime",
          "segments": [
            { "from": "2026-09-25T17:00:00+00:00", "to": "2026-09-26T14:02:11+00:00", "state": "up" },
            { "from": "2026-09-26T14:02:11+00:00", "to": "2026-09-26T14:20:41+00:00", "state": "down" },
            { "from": "2026-09-26T14:20:41+00:00", "to": "2026-09-26T17:00:00+00:00", "state": "up" }
          ],
          "faults": []
        }
      ]
    }
  ]
}
```

`GET /api/reports?from=2026-09-01T00:00:00Z&to=2026-10-01T00:00:00Z`,
asked on 26 September, so `to` is clipped to now (one target shown, with
two of its metrics; its `domain_expiry` has only ever been "not checked",
as its TLD has no RDAP service, so it has nothing measured and its uptime
is `null`):

```json
{
  "from": "2026-09-01T00:00:00Z",
  "to": "2026-09-26T14:02:11Z",
  "targets": [
    {
      "name": "shop",
      "uptime_pct": 99.94,
      "measured_secs": 2200000,
      "down_secs": 1220,
      "incidents": 2,
      "down_incidents": 2,
      "mttr_secs": 610,
      "longest_secs": 1100,
      "metrics": [
        {
          "plugin": "web-vitals",
          "metric": "uptime",
          "uptime_pct": 99.95,
          "measured_secs": 2200000,
          "down_secs": 1100,
          "incidents": 1,
          "down_incidents": 1,
          "mttr_secs": 1100,
          "longest_secs": 1100
        },
        {
          "plugin": "web-vitals",
          "metric": "domain_expiry",
          "uptime_pct": null,
          "measured_secs": 0,
          "down_secs": 0,
          "incidents": 0,
          "down_incidents": 0,
          "mttr_secs": null,
          "longest_secs": null
        }
      ]
    }
  ]
}
```

`GET /api/targets/shop/uptime` (the header's line then reads
`Up 99.9% 24 h · 99.7% 7 d · 99.9% 30 d`; for a target added a minute ago
and not yet probed, every `pct` is `null` and each window reads
`no data`):

```json
{
  "windows": {
    "24h": { "pct": 99.94, "measured_secs": 86400, "down_secs": 50 },
    "30d": { "pct": 99.95, "measured_secs": 2592000, "down_secs": 1220 },
    "7d": { "pct": 99.79, "measured_secs": 604800, "down_secs": 1220 }
  }
}
```

`GET /api/signals?limit=1`:

```json
[
  {
    "target": "api",
    "first_at": "2026-09-26T15:10:02+00:00",
    "last_at": "2026-09-26T15:31:47+00:00",
    "count": 12,
    "plugin": "web-vitals",
    "analyst": "baseline",
    "severity": "info",
    "summary": "latency 412ms is above the 90th percentile of recent history (180ms)",
    "detail": null
  }
]
```

`POST /api/targets` adds a target, `PUT /api/targets/{name}` replaces one
(renaming it if the body's `name` differs) and `DELETE /api/targets/{name}`
removes one. Renaming a target via `PUT /api/targets/{name}` atomically
migrates its probe history, uptime, reports, silences, and diagnosed
incidents in SQLite to the new name (along with any `scope.exporter`
references in `beacon.toml`). On `PUT`, `"name"` is always required in the
body (pass the existing name when not renaming); every other omitted field
keeps its configured value:

- **The address.** A body gives a `url`, a `host` with an optional
  `port`, or `heartbeat: true`. On `POST` exactly one of the three is
  required: none is a `400` (`give a url, a host or heartbeat`), more than
  one is a `400` (`give a url, a host or heartbeat, not more than one`), a
  `port` number beside `url` is a `400` (`port applies to a host; a url
  carries its own port`) and a `port` number beside `heartbeat` is a `400`
  (`port applies to a host`); `port: null` beside either is ignored.
  `heartbeat: false` counts as not given. A `host` with a scheme, a path, a
  space or a `:port` in it, one that is not a valid name or address, or
  `port: 0` is a `400` with the same message as in `beacon.toml` (see
  "[Hosts and network checks](network.md)"). `host` is a DNS name, an IPv4
  address, or an IPv6 address bare or in brackets.
- **`url` is optional on `PUT`.** With neither `url` nor `host` sent, the
  configured address is kept: a URL target keeps its URL with its
  credentials and query, across a rename too, and a host target keeps its
  host. A `host` sent is the whole new host: it switches a URL target to a
  host target, or changes a host target's host.
- **`port` beside `host`.** On a host target, whether or not the body sends
  `host`, a `port` number sets the port, `port: null` removes it from
  `beacon.toml`, and an absent `port` keeps the configured one. A URL or
  heartbeat target switched to a host has no port unless the body sends a
  number. A `url` sent switches a host target back to a URL target. A kind
  switch removes the other kind's keys from `beacon.toml`, and the target
  restarts with the metrics that apply to its new kind.
- **`scope`.** The target's `[target.scope]`, what stands behind it for
  the cause verifier and zero-agent Proxmox telemetry: `{"guest": "pve1/ct/101",
  "node": null, "exporter": "media-ct", "units": ["media.service"],
  "containers": ["media"]}`, each key optional (`guest` and `node` are mutually
  exclusive). Absent keeps the configured table. An object replaces the whole
  table, after every name is trimmed and blank ones are dropped; `null`,
  or an object that then names nothing, removes the table. A scope the
  daemon would report or ignore is a `400` and the file is left as it was:
  `target 'app' is invalid: [target.scope] guest "pve1/105" is not
  <node>/<ct|vm>/<vmid>, as in "pve1/ct/101"`, `… [target.scope] node "pve1/ct"
  is not a Proxmox node name without '/'`, `… [target.scope] sets both guest
  and node; set only one of them`, `… [target.scope] lists units
  or containers but names no exporter (the host target whose exporter
  reports them)`, `… [target.scope] names an exporter but lists no units
  or containers`, or `… [target.scope] exporter "app01" is not a running
  target`. These apply to the scope the save would leave, so a target
  whose hand-written scope has one of these mistakes refuses every save
  until a save sends a corrected `scope` (or `null`). A key other than the
  five is a `422`. Whether Proxmox or the exporter can be read is not
  checked. Renaming a target with `PUT` updates `exporter` in every scope
  that names it, in the same write; `DELETE` leaves those scopes as
  written, and the next save of a target naming the deleted one is refused
  with the last message.
- **`heartbeat: true`.** On `POST`, BEACON mints a random token (22
  characters) and writes `heartbeat = "<token>"` into the new section; read
  it back as `ping_path` from `GET /api/targets/{name}/config`. On `PUT` of
  a heartbeat target the token is kept, across a rename and a settings
  edit too, so its job's ping URL and check-ins carry on. On `PUT` of a URL
  or host target it mints a token and removes `url`, `host` and `port`. A
  `url` or `host` sent for a heartbeat target switches it and removes
  `heartbeat`. The API cannot set a token of your choosing or replace a
  token with a new one: edit `heartbeat = …` in `beacon.toml` for either,
  which takes effect at the next reload or restart.
- **The tuning overrides.** `timeout`, `failure_threshold`,
  `recovery_threshold`, `degraded_threshold` and `alert_cooldown` each take
  a value, which sets it; JSON `null`, which removes the key from the
  target's section so the `[defaults]` value applies; or nothing, which
  keeps the configured value. `null` for a key that is not set does
  nothing. `interval` still takes a value and is kept when absent, but it
  has no effect (see "[Configuration](configuration.md)").
- **`settings` merges key by key.** A plugin, metric or key the body does
  not name is unchanged. A key sent as JSON `null` is removed from
  `beacon.toml`, and a metric block, then a plugin block, that this leaves
  empty is removed too. `null` for a key that is not set does nothing.
- **A target BEACON could not start is refused.** A save whose metrics
  cannot be built (a setting out of range, an exporter URL with no scheme)
  is a `400`, `target '<name>' is invalid: could not prepare
  <plugin>/<metric> for target <name>: <why>`, and the file is left as it
  was. It is judged on the target the save would leave, merged with what
  is configured, so a target whose settings in `beacon.toml` already
  cannot be built refuses every save until one corrects them. Only the
  target being saved is judged: another target that cannot be built
  blocks nothing. `502 target '<name>' was written but could not be
  started: …` remains for a build that fails only after the write.

Webhook URLs are write-only: a webhook configured in `beacon.toml`, or set
through `PUT /api/settings`, is used for alerting but is never sent back to
the GUI or the API (`GET /api/settings` omits it entirely) -- credentials in a
webhook URL must not leave the process. This means the GUI cannot show you the
webhook URL you already have configured. To change it you re-enter the full
URL in the Settings screen; leaving that field blank there keeps the existing
webhook unchanged rather than clearing it.

The SMTP password is write-only in the same way. `GET /api/settings`
reports `email` (`null` when no `[notifier.email]` is configured) with
`host`, `port` (the configured one or the security's default), `security`,
`username`, `from`, `to` and `password_set`, never the password itself.
`password_set` is `true` when a password is in effect, from `beacon.toml`
or from `BEACON__NOTIFIER__EMAIL__PASSWORD`. `PUT /api/settings` takes an
optional `email`: absent leaves email unchanged, an object replaces the
`[notifier.email]` table, and `null` removes it. In that object a blank or
absent `password` keeps the stored one (absent stays absent), so the
Settings screen leaves its password field empty and saving never clears the
password. An `email` that fails the rules in "[Email](alerting.md#email)" is a `400`, and
nothing is written.

The defaults `PUT /api/settings` saves (`timeout`, the three thresholds, and
`alert_cooldown`) are required as **flat top-level fields** (not nested under
`defaults`). `interval` and `connect_timeout` are optional: absent or blank
leaves each key untouched in `beacon.toml` (neither `[defaults] interval` nor
`[defaults] connect_timeout` is used by active checks; see
"[Configuration](configuration.md)"). `webhook_url` is optional (blank or
absent leaves the existing webhook unchanged), and `webhook_follow_ups` is an
optional boolean that sets `follow_ups` on the first configured webhook
(`GET /api/settings` reports it as `webhook_follow_ups`).

### Request body examples

`POST /api/targets`:

```json
{
  "name": "app",
  "url": "https://app.example.com/",
  "scope": {
    "guest": "pve1/ct/101",
    "exporter": "media-ct",
    "containers": ["media"]
  }
}
```

`PUT /api/targets/{name}` (omitted fields keep their configured values; changing `name` renames the target and migrates its history, uptime, reports, silences, and incidents):

```json
{
  "name": "app-main",
  "timeout": "15s",
  "failure_threshold": 3
}
```

`PUT /api/settings` (flat top-level fields):

```json
{
  "timeout": "10s",
  "failure_threshold": 3,
  "recovery_threshold": 2,
  "degraded_threshold": 2,
  "alert_cooldown": "15m",
  "webhook_url": "https://hooks.example.com/beacon",
  "webhook_follow_ups": true
}
```

`POST /api/silences`:

```json
{
  "target": "app",
  "duration": "30m",
  "reason": "planned maintenance"
}
```

**Security headers.** Every response carries four headers, including the
GUI's assets, 404s, 401s and 429s, and each replaces any value a handler set:

| Header | Value |
|---|---|
| `X-Content-Type-Options` | `nosniff` |
| `Referrer-Policy` | `no-referrer` |
| `X-Frame-Options` | `DENY` |
| `Content-Security-Policy` | `default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'` |

The GUI runs under that policy as shipped. There is no
`Strict-Transport-Security`: BEACON serves plain HTTP, so set HSTS on the
TLS-terminating reverse proxy in front of it.

**Caching.** The GUI's page and its files carry a `Cache-Control` header,
so an upgrade shows the new dashboard on the next load, with no forced
reload:

| Served | `Cache-Control` |
|---|---|
| `index.html`, for `/`, a client route such as `/targets/shop`, or an asset name the running build no longer has | `no-cache`: the browser revalidates it on every load |
| `/assets/*`, whose names carry a hash of their contents | `public, max-age=31536000, immutable`: cached for a year, since a new build gives a changed file a new name |

The header follows the file actually served, not the path asked for, so
an old asset name that falls back to the page is never cached as
immutable. `/api/*`, `/metrics` and `/ping/*` responses carry no
`Cache-Control`.
