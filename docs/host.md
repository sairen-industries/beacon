# Host resources (exporters)

`ping` and `port` see a server from outside, but outages usually start
inside: a disk filling, memory running out, a CPU pinned, a service that
crashed, errors climbing. The `host` plugin reads those from a Prometheus
exporter the server already runs, with no agent of BEACON's own:

| Metric | Reads | Samples |
|---|---|---|
| `exporter` | the scrape itself: does the exporter answer with Prometheus text? | `scrape_ms`, `series` |
| `cpu` | how busy the CPUs were between two scrapes | `cpu_pct` |
| `memory` | memory in use, counting caches the OS gives back as free | `used_pct`, `available_bytes` |
| `disk_space` | how full each disk is, and when it will fill | `used_pct`, `free_bytes`, `hours_to_full` |
| `disk_io` | how busy the busiest disk was between two scrapes | `busy_pct` |
| `service` | whether the services you name are running | `running`, `expected` |
| `traffic` | HTTP requests per second and the share failing with 5xx, from an app's own metrics URL | `requests_per_s`, `error_pct` |

Exporter-backed metrics (`exporter`, `disk_io`, `service`, `traffic`, plus exporter-backed `cpu`/`memory`/`disk_space`) apply to **Host** targets (see "[Host targets](network.md#host-targets)"). Zero-agent Proxmox `cpu`, `memory` and `disk_space` apply to both **Host** and **Website (URL)** targets carrying a Proxmox scope. The `host` plugin has no analysts yet.

## Zero-agent Proxmox hosts & guests

If BEACON already has `[evidence.proxmox]` and `BEACON_PROXMOX_TOKEN`
configured for the cause verifier (see "[The Proxmox source](cause-verifier.md#the-proxmox-source)"), targets linked to a Proxmox guest or node
get live `cpu`, `memory` and `disk_space` telemetry with **no exporter on the
guest or node**. Link the target with `[target.scope]`:

```toml
[[target]]
name = "app02"
url  = "https://app02.example.com/"

[target.scope]
guest = "pve1/ct/101"
```

or for a Proxmox hypervisor node itself:

```toml
[[target]]
name = "pve1"
host = "10.0.0.10"

[target.scope]
node = "pve1"
```

This works for both **Host** and **Website (URL)** targets carrying a Proxmox
scope. `cpu`, `memory` and `disk_space` emit the exact same sample names as
`node_exporter` (`cpu_pct`, `used_pct`, `available_bytes`, `free_bytes`,
`hours_to_full`), so the target page, reports and `#/display` Host Instruments
light up automatically. `disk_space` feeds the same fill forecast.

**Precedence:** whenever `[target.settings.host.exporter] url` is set,
Prometheus `node_exporter` / `windows_exporter` always wins. Proxmox is used
only when no exporter URL is configured and the target has a Proxmox `guest`
or `node` scope. `exporter`, `disk_io`, `service` and `traffic` remain
exporter-only.

**Honest semantics:** a stopped guest (`running == false`) emits `Skipped`
(`guest is stopped`) rather than fake `0%` figures. For a running QEMU VM,
Proxmox `/status/current` reports `disk = 0` alongside the configured virtual
disk size (`maxdisk`), so `disk_space` emits `Skipped` with a reason naming
QEMU and `node_exporter` instead of a fake `0% used`. QEMU memory is reported
from `freemem` when Proxmox supplies guest memory stats (`mem_used =
maxmem - freemem`); when ballooning is disabled (`balloon` absent or `0`) or
`mem >= maxmem` without `freemem`, `memory` emits `Skipped` with a reason
naming ballooning and `node_exporter` instead of clamping host QEMU RSS to a
false `100%` Degraded warning. LXC guests and Proxmox nodes keep their exact
existing behavior. A Proxmox API error emits `Unmeasured` with the reason.
One cached GET per node/guest is shared for 10 seconds across `cpu`, `memory`
and `disk_space`, so a tick never asks Proxmox three times.

## Installing an exporter

- **Docker host running BEACON (quickest):** start the optional sidecar with
  `docker compose --profile host-metrics up -d`, then point a Host target's
  exporter URL at `http://node-exporter:9100/metrics`. The containerized
  sidecar reads host CPU, memory, disk space and disk I/O without installing
  packages on the host. Systemd unit monitoring (`--collector.systemd`) still
  requires a native host `node_exporter`.
- **Linux or macOS:**
  [node_exporter](https://github.com/prometheus/node_exporter), which
  listens on port **9100** and serves `/metrics`. Most distributions
  package it (`prometheus-node-exporter` on Debian and Ubuntu); run it on
  the host itself rather than in a container, so it sees the host's disks
  and services. For `service`, start it with **`--collector.systemd`**:
  the systemd collector is off by default. `--collector.systemd.unit-include`
  keeps the output to the units you care about. On Debian and Ubuntu, add the
  flag in `/etc/default/prometheus-node-exporter` and restart the service:

  ```sh
  echo 'ARGS="--collector.systemd"' | sudo tee /etc/default/prometheus-node-exporter
  sudo systemctl restart prometheus-node-exporter
  ```
- **Windows:**
  [windows_exporter](https://github.com/prometheus-community/windows_exporter),
  which listens on port **9182** and serves `/metrics`. BEACON reads its
  `cpu`, `memory`, `logical_disk` and `service` collectors (and, before
  v0.29, `cs` for the memory total), so make sure `--collectors.enabled`,
  or its config file, keeps them.

Open the port to BEACON's address only (see "Credentials" below).
BEACON asks for text format 0.0.4 (`Accept: text/plain;version=0.0.4`),
which every exporter here serves.

In the dashboard's **Add target** and **Edit target** forms, entering a Host
and leaving the Exporter URL blank probes `:9100` and `:9182` automatically
once on blur (or on **Detect exporter**). If an exporter answers, its URL is
filled in and a status note says whether service/systemd metrics are active.
If neither answers, an inline hint shows the install command and a
**Re-check** button.

## The opt-in

A host target runs only `ping` and `port`, as before, until its
`[target.settings.host.exporter]` table sets `url` (or it carries a Proxmox
`guest`/`node` scope with Proxmox telemetry configured, which supplies only
`cpu`, `memory` and `disk_space`). That one key turns on
`exporter`, `cpu`, `memory`, `disk_space` and `disk_io`, and `service` too
once `[target.settings.host.service]` names at least one service.
`traffic` has its own opt-in, `[target.settings.host.traffic] url`, and
needs no exporter.

```toml
[[target]]
name = "db-server"
host = "db.internal"

[target.settings.host.exporter]
url = "http://db.internal:9100/metrics"

[target.settings.host.service]
names = "postgresql, nginx"
```

Write the URL as you would open it in a browser, scheme and `/metrics`
included. The exporter's port lives in the URL: the target's own `port`
is still `network.port`'s, so a database target can have `port = 5432` and
an exporter on 9100. A `url` that is set but wrong still opts in, so the
mistake is loud rather than the checks silently not running:

- `db.internal:9100`, with no scheme, is refused with `exporter url must
  start with http:// or https://` when saved from the dashboard or the
  API, and nothing is written. Written by hand, it fails the target, which
  is then configured but not running (see
  "[Monitoring BEACON](monitoring-beacon.md)").
- `http://db.internal:9100`, with no `/metrics`, reaches node_exporter's
  HTML landing page, and `exporter` is Down with `the reply is not
  Prometheus text (content-type text/html); did you mean
  http://db.internal:9100/metrics?` (with the content-type as the
  exporter sent it).

As for `network.port` and `network.ping`, a host settings block that does
not parse (an unknown key such as a misspelt `degraded_abve`, a value of
the wrong type), a threshold out of range, or a URL that is not `http` or
`https` or that carries a username or password fails the target with an
error saying which, rather than falling back to defaults you did not ask
for. The GUI's target form shows these settings in a **Host** section
for host targets.

## The scrape

`exporter` scrapes afresh every tick: a `GET` bounded by the target's
`timeout` (default `10s`), with the connect bounded at half of it, as
`web-vitals.uptime` bounds its own. `cpu`, `memory`, `disk_space`,
`disk_io` and `service` read that same scrape rather than asking the
exporter again: each accepts a scrape up to half its own `interval` old,
so at the default intervals they share the exporter's scrape. A scrape
that failed is shared the same way, so a dead exporter is asked once a
tick, not six times. A redirect is not
followed (an exporter never redirects, so a 3xx means the URL points
somewhere else) and is reported with its status. A reply over 8 MiB is
refused. Rates and the forecast use BEACON's clock at each scrape, never
an exporter's timestamps.

The exporter's platform is read from the scrape: `node_*` metrics are
node_exporter (Linux, or macOS when there is no `iowait` CPU mode), and
`windows_*` metrics are windows_exporter. Nothing needs configuring.

## Settings

Every table also takes `interval`, default `"30s"`. Each check runs at
its own interval: `exporter.interval` sets only how often the `exporter`
check scrapes, and each other check scrapes again when the latest scrape
is older than half its own interval. To scrape a busy host less often,
raise every check's `interval`, not the exporter's alone. Thresholds are
whole percentages, 1 to 100.

`[target.settings.host.exporter]`:

| Setting | Default | Meaning |
|---|---|---|
| `url` | unset | the exporter's metrics URL; the opt-in |
| `degraded_above` | unset | Degraded when a scrape takes longer than this duration |

`[target.settings.host.cpu]`, `[target.settings.host.memory]` and
`[target.settings.host.disk_io]` each:

| Setting | Default | Meaning |
|---|---|---|
| `degraded_above` | `90` | Degraded at or over this % busy (`cpu`, `disk_io`) or used (`memory`) |
| `down_above` | unset | Down at or over this % |

`[target.settings.host.disk_space]`:

| Setting | Default | Meaning |
|---|---|---|
| `degraded_above` | `85` | Degraded at or over this % full on any mount |
| `down_above` | `95` | Down at or over this % full on any mount |
| `fill_warning` | `"24h"` | Degraded when a mount is forecast to fill within this; `"0s"` turns the forecast off |
| `mounts` | unset | comma-separated mount points (`"/, /var"`) or Windows volumes (`"C:, D:"`) to check; every disk when unset |

`[target.settings.host.service]`:

| Setting | Default | Meaning |
|---|---|---|
| `names` | unset | comma-separated services that must be running; the check's opt-in |

`[target.settings.host.traffic]`:

| Setting | Default | Meaning |
|---|---|---|
| `url` | unset | the metrics URL carrying the request counter; the check's opt-in |
| `counter` | `"http_requests_total"` | the request counter, summed over all its series |
| `status_label` | `"code"` | the counter's label holding the HTTP status |
| `error_degraded_pct` | `5` | Degraded at or over this % of requests failing with 5xx |
| `error_down_pct` | `50` | Down at or over this % |
| `min_requests` | `20` | fewer requests than this between two scrapes: the rate only, no verdict (1 to 100000) |

## Verdicts

Reasons name the mount, device or service at fault, and percentages in
them are rounded to one decimal.

| Metric | Up | Degraded | Down |
|---|---|---|---|
| `exporter` | a Prometheus reply, with the scrape time as latency | the scrape took longer than `degraded_above` | no answer (`dns resolution failed`, `connection refused`, `connection timed out`, `could not connect: …`, `response timed out`), `the exporter answered 503`, `the reply is not Prometheus text (content-type …)`, `the reply is larger than 8 MiB`, `the reply has no Prometheus samples` |
| `cpu` | under `degraded_above` | at or over `degraded_above` | at or over `down_above`: `CPU 97.3% busy` |
| `memory` | under `degraded_above` | at or over `degraded_above` | at or over `down_above`: `memory 96.1% used (612.0 MiB free)` |
| `disk_space` | every mount under `degraded_above`, with no fill forecast inside `fill_warning` | a mount at or over `degraded_above` (`/var is 88.0% full`), or forecast to fill within `fill_warning` (`/var will fill in 3h 40m`) | a mount at or over `down_above`: `/var is 96.2% full`; a mount named in `mounts` that the exporter does not list: `/data is not in the scrape` |
| `disk_io` | the busiest disk under `degraded_above` | at or over `degraded_above` | at or over `down_above`: `sda 99.0% busy` |
| `service` | every named service running (systemd `active`, Windows `running`) | one starting or stopping (`activating`, `deactivating`, any Windows `… pending`), or in a state BEACON does not know | one stopped (`inactive`, `failed`, `stopped`, `paused`): `postgresql.service is failed`; one the exporter does not list: `pgsql is not listed by the exporter` |
| `traffic` | under `error_degraded_pct`, or too few requests to judge | at or over `error_degraded_pct` | at or over `error_down_pct`: `62.5% of requests failed with 5xx (25 of 40)`; its URL failing as `exporter`'s would, unless it is the exporter's URL |

- **CPU** busy is the change in non-idle time over the change in all
  time, over the CPUs present in both scrapes, so a CPU going offline
  never reads as a drop. Linux's `iowait` counts as idle: a host waiting
  on its disk is not CPU-bound, and `disk_io` reports the disk.
- **Memory** in use is `1 − available / total`, with available as the OS
  can hand it out now: Linux's `MemAvailable`, macOS's free, inactive and
  purgeable pages, and windows_exporter's available bytes (over
  `windows_memory_physical_total_bytes`, or `windows_cs_physical_memory_bytes`
  before v0.29).
- **Disk space** judges each real disk and reports the worst. On
  node_exporter, `tmpfs`, `ramfs`, `overlay`, `squashfs`, `nsfs` and
  `devtmpfs` filesystems and read-only mounts are left out; on
  windows_exporter, `_Total` and the unlettered `HarddiskVolume*`
  partitions. A mount whose figures cannot be judged (`NaN`, a size of 0,
  or more available than its size, as quota filesystems report) is left
  out too, never read as empty or full. When several mounts breach, the
  reason lists each, worst first (`/var is 96.2% full; / will fill in
  5h`). Windows volume names in `mounts` match in any case.
- **Disk busy time** is the share of the time between two scrapes a
  device spent doing I/O (Linux), or `1 −` the share a volume sat idle
  (Windows), over the devices present in both scrapes.
- **Services** are named as you write them: on systemd, `nginx` means
  `nginx.service` (a name with a dot is taken whole, as in
  `postgresql@15-main.service`), and Windows names compare in any case (`PostgreSQL` finds
  `postgresql`). Spaces after commas and a trailing comma are ignored. The
  reason names every service that is not running, in your order:
  `postgresql.service is failed; nginx.service is activating`.
- **Traffic** sums the counter over all its series (every method, path
  and handler), and a series whose `status_label` value starts with `5` is
  a server error, which covers NGINX Plus's `5xx` class too. The error
  share is judged only when both scrapes carry `status_label` and at least
  `min_requests` requests arrived between them; otherwise `traffic` is Up
  with the rate alone.

The headlines read `db-server: CPU 97.3% busy`, `db-server: memory 96.1%
used`, `db-server: /var will fill in 3h 40m`, `db-server: sda 99.0% busy`,
`db-server: postgresql.service is failed`, `db-server: 12.0% of requests
fail with 5xx`, `db-server: the exporter is not answering (connection
refused)` and `db-server: the exporter is slow (2140 ms)`, and on recovery
`db-server: CPU is back to normal`, `db-server: the exporter answers
again` and so on. The target page shows a card per metric: `scraped in 40
ms · 1,204 series`, `43% busy`, `71% used` over `4.6 GiB free`, `82% full`
over `fills in 3h 40m`, `12% busy`, `3 of 3 running`, `12 req/s · 0.4%
errors` (or `12 req/s` with no status codes). A Down card puts its reason,
naming the mount, device or service, under the number (`/var 97% full`
over `/var is 97.0% full`). A Degraded card reads the number alone, since
BEACON keeps no reason for a Degraded check; its alert names what is at
fault. A Skipped or Unmeasured check's card reads its reason in grey,
never a number.

## The fill forecast

For each mount, BEACON keeps the free space from the last 60 minutes of
scrapes (points up to 65 minutes old, one interval's slack) and fits a
least-squares line through them, so one noisy reading, a log rotated or a
temporary file written and deleted, does not swing it. It forecasts only
from at least 5 points spanning at least 60 minutes, and only while free
space is shrinking: `hours_to_full` is the free space over the rate it is
falling. A forecast inside `fill_warning` makes the mount Degraded, never
Down, since a burst of writes can forecast a fill that does not come; the
percentage thresholds still apply.

The history is kept in memory only, so it starts empty whenever BEACON
starts, and the first forecast comes an hour later; until then
`disk_space` judges by percentage alone. Pointing `exporter.url` at
another URL starts the history again, since another host's `/` is not
this one's; an edit that keeps the URL keeps it. Removing or renaming the
target drops its history too. A save BEACON cannot start (an invalid
`traffic` URL, say) is refused before anything is written: the target
keeps its running checks, its forecast history and its counter readings.
A setting written into `beacon.toml` by hand that cannot be built, picked
up by a reload, still starts the history and the readings again at each
reload while it stays there, so fix it to get the forecast back.

## Skipped and Unmeasured

A check that cannot judge this tick is **Skipped**: it raises no alert, is
not a BEACON fault, and its card shows why. Its status icon keeps its last
confirmed state (a new check's "not yet known"), never "not measured",
and it makes no problem card. A check BEACON cannot measure
as configured is **Unmeasured**: after the target's `failure_threshold` of
them in a row, BEACON sends a `beacon_fault` alert (see "[Alerting
behavior](alerting.md)"), never a customer outage alert.

| Case | Outcome and reason | What to do |
|---|---|---|
| The scrape failed | `exporter` is Down with why; `cpu`, `memory`, `disk_space`, `disk_io` and `service` are Skipped: `no scrape: the exporter check reports why` (and `traffic` too when its URL is the exporter's) | fix what `exporter` reports; one cause pages once |
| The first reading after BEACON starts, after a failed scrape, or after an edit changes the URL (or `traffic`'s `counter` or `status_label`) (`cpu`, `disk_io`, `traffic`) | Skipped: `waiting for a second sample` | nothing: a rate needs two scrapes, so it clears on the next tick |
| A counter went down, as when the exporter or app restarts (`cpu`, `disk_io`, `traffic`) | Skipped: `counter reset; waiting for a second sample` | nothing: it is never read as a negative or huge rate, and clears on the next tick |
| `disk_io` on macOS | Skipped: `node_exporter on macOS does not report disk busy time` | nothing (below) |
| node_exporter without the systemd collector (`service`) | Unmeasured: `node_exporter has no systemd collector: start it with --collector.systemd` | add the flag and restart node_exporter |
| windows_exporter without the service collector | Unmeasured: `no windows_service_state in the scrape: enable windows_exporter's service collector` | enable it |
| Other families missing, such as a disabled collector or a renamed metric after an exporter upgrade | Unmeasured, naming the families it tried: `the scrape has no windows_logical_disk_size_bytes or windows_logical_disk_free_bytes: enable windows_exporter's logical_disk collector` | enable the collector the reason names |
| `service` on macOS | Unmeasured: `node_exporter on macOS has no service states` | remove the `service` block |
| `url` names an app's or nginx's endpoint, not an exporter | Unmeasured: `the scrape has neither node_exporter nor windows_exporter metrics` | point `exporter.url` at node_exporter or windows_exporter, and the app's endpoint at `traffic.url` |
| Every disk is left out by the rules above | Unmeasured: `no disk to check: every filesystem in the scrape is excluded or unreadable` | check node_exporter's `--collector.filesystem.mount-points-exclude` and `--collector.filesystem.fs-types-exclude`, or name the disks in `mounts` |
| `traffic`'s counter is not in its scrape | Unmeasured: `no http_requests_total in the scrape: set traffic's counter` | set `counter` (and `status_label`) to what the app serves |
| BEACON could not build its HTTP client | Unmeasured, with the error | BEACON's own fault; see its logs |
| Proxmox guest is stopped (`cpu`, `memory`, `disk_space`) | Skipped: `guest is stopped` | nothing: availability probes report the outage |
| Proxmox QEMU VM reports no disk usage (`disk == 0` or `maxdisk == 0`, `disk_space`) | Skipped: `proxmox does not report filesystem usage for QEMU VMs; install node_exporter for disk metrics` | install `node_exporter` on the guest for disk metrics |
| Proxmox QEMU VM reports no guest memory usage (`balloon` absent/`0` or `mem >= maxmem` without `freemem`, `memory`) | Skipped: `proxmox does not report guest memory usage for QEMU VMs without ballooning/guest memory stats; install node_exporter for RAM metrics` | enable ballooning/guest memory stats or install `node_exporter` on the guest for RAM metrics |
| Proxmox API unreachable or refused (`cpu`, `memory`, `disk_space`) | Unmeasured with the Proxmox reason | check `[evidence.proxmox]`, `BEACON_PROXMOX_TOKEN` and `ca_file` |

**macOS has no disk busy time.** node_exporter on macOS serves no
`node_disk_io_time_seconds_total`, so `disk_io` is Skipped there on every
tick, with no alert. Everything else works on macOS except `service`.

## Credentials

The exporter and traffic URLs cannot carry credentials. A URL with a
username or password fails the target with `exporter url must not carry a
username or password` (or `traffic url …`), since settings are shown
unredacted in the target's configuration view. Basic auth, bearer tokens
and TLS client certificates are not supported. Keep the exporter's port
reachable from BEACON's address only, with a firewall or security group,
or put the exporter on a private network BEACON can reach.

## `traffic`: promhttp, OpenTelemetry and nginx

`traffic` reads its own URL, which can be the exporter's when the app
exports through it; when the two URLs are the same, a failed scrape is
`exporter`'s to report and `traffic` is Skipped. Otherwise `traffic` owns
its URL, and reports it Down as `exporter` would.

- **promhttp** (Go's client_golang, and client libraries that follow its
  names): the defaults, `counter = "http_requests_total"` and
  `status_label = "code"`, read it as it is.
- **OpenTelemetry** (exported through the Prometheus exporter): set
  `counter = "http_server_request_duration_seconds_count"` and
  `status_label = "http_response_status_code"`.
- **nginx `stub_status`**, through
  [nginx-prometheus-exporter](https://github.com/nginx/nginx-prometheus-exporter)
  on port 9113: set `counter = "nginx_http_requests_total"`. `stub_status`
  counts requests but not their status codes, so `traffic` reports the
  request rate only and is always Up while its URL answers.

```toml
[target.settings.host.traffic]
url          = "http://app.internal:8080/metrics"
counter      = "http_server_request_duration_seconds_count"
status_label = "http_response_status_code"
```

A pair of scrapes with more new 5xx than new requests (a non-5xx series
went down or vanished) is Skipped as a counter reset, never judged.
