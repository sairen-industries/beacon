# Overview

BEACON is built around a plugin architecture: a `Plugin` owns one or more
`Metric`s (what gets probed and how), an optional advisory `Analyst` layer
(models that flag anomalies but can never themselves declare a target up or
down), and its own dashboard contribution (`UiManifest`). The core --
scheduling, the state machine, SQLite persistence, alert cooldowns, webhook
and email delivery -- knows only these traits, never a specific plugin, so adding one
needs no core change; see `docs/plugin-template/` for a complete, compiling,
CI-tested skeleton to copy.

The `web-vitals` plugin ships today with seven metrics -- HTTP uptime/latency
(`uptime`), TLS certificate expiry (`tls`), page performance broken down by
phase (`perf`), security headers and cookie flags (`headers`), DNS
resolution (`dns`), an opt-in check that the page says what it should
(`content`) and domain registration expiry (`domain_expiry`) -- probed on a
schedule, recorded to SQLite, with
an alert POSTed to a webhook, emailed, or both, when a target's state
changes and stays changed. A silence holds alerts during a planned deploy
-- see "[Alerting behavior](alerting.md)".
A target can also be a host -- a database, a mail server or a router, named
by DNS name or IP address, with an optional port -- and the `network`
plugin checks it with `port` (does the port accept a TCP connection?) and
`ping` (does the host answer ICMP echo, how fast, and how many are lost?),
with no extra privilege in the shipped container -- see "[Hosts and network
checks](network.md)".
A host target can also name the Prometheus exporter it runs
(node_exporter or windows_exporter, auto-detected on `:9100` / `:9182`), and
the `host` plugin reads its CPU, memory, disk space with a fill forecast, disk
busy time and named services from it, and HTTP error rates from an app's own
metrics URL, with no agent of BEACON's own. When `[evidence.proxmox]` is
configured, any host or website target carrying a Proxmox `guest` or `node`
scope also gets zero-agent CPU, memory and disk space telemetry straight from
Proxmox -- see "[Host resources (exporters & Proxmox)](host.md)".
A target can also be a heartbeat -- a nightly backup or a cron job that
BEACON cannot reach, which calls a secret `/ping/<token>` URL each time it
runs -- and the `heartbeat` plugin's `checkin` metric reports it Down when
the calls stop arriving or the job reports a failure -- see "[Heartbeats
(cron jobs and backups)](heartbeats.md)".
An analyst watches each target and flags what looks unusual, purely
advisory: `baseline`, a rolling percentile over latency -- see
"[Intelligence (advisory)](intelligence.md)". A dashboard
and JSON API (served by the same container, on the same port) show each
target's state, uptime and trends at a glance, and let you add, edit and
remove targets and change alerting defaults without hand-editing the config
file or restarting the container -- see "[Web interface](web-interface.md)". Probe
history, recorded state changes, signals and analyst checkpoints older than
`[store] retention` (default 90 days) are pruned automatically once an hour
-- see "[Configuration](configuration.md)". The SQLite store has one writer connection and a
pool of four readers, so a dashboard read never waits on a probe being
recorded or a prune in progress, and the hourly prune deletes old probe
history in batches of 5,000 rows, letting probes record between batches
instead of queueing behind one long delete.
