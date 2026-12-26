# SAIREN BEACON

BEACON is a single-container Rust monitor for websites, servers and scheduled jobs that doesn't stop at "it's down". When an availability check fails it reads Proxmox, systemd and Docker to verify the cause deterministically, reads zero-agent Prometheus host metrics with disk fill forecasting, and reports BEACON's own failures as "not measured" instead of false outages.

![BEACON Overview](docs/assets/overview-dark.png)

![BEACON Always-On Wall Display (Active Faults)](docs/assets/display-fault-dark.png)

![BEACON Host Target](docs/assets/target-host-dark.png)

<details>
<summary>All-nominal wall display, light theme &amp; mobile</summary>

![BEACON Always-On Wall Display (All Nominal)](docs/assets/display-healthy-dark.png)

![BEACON Overview (light)](docs/assets/overview-light.png)

![BEACON Overview (mobile)](docs/assets/overview-mobile.png)

</details>

## Why BEACON

- **Deterministic cause verification.** For a confirmed outage BEACON reads Proxmox task history, systemd unit state and Docker facts to classify it as `crash`, `clean_stop`, `planned` or `unknown`, with the evidence and any correlated targets. No LLM guesswork, no Docker socket.
- **Host metrics without dashboard setup.** Reads CPU, memory, disk space (with fill forecasting), disk I/O, named services and app traffic from `node_exporter` / `windows_exporter` (auto-detected on `:9100` / `:9182`) — or zero-agent CPU, memory and disk straight from Proxmox using your read-only `PVEAuditor` token.
- **Always-on wall display, zero setup.** Switch to [`#/display`](docs/web-interface.md#always-on-display-display) (with an optional read-only `BEACON_DISPLAY_TOKEN`) for a full-screen Pitwall HUD — no Grafana JSON or dashboard building.
- **BEACON's own failures never trigger false Down alerts.** A probe BEACON could not take is "not measured": it never counts toward an outage and a run of them is reported as BEACON's own fault.
- **One non-root container, SQLite and zero runtime frontend dependencies.** No agent, no external database, no Grafana stack to maintain.
- **Honest fault isolation.** Only positive evidence makes an incident sound less serious; missing evidence stays `unknown`.

## What it checks

A target is a website, a host or a heartbeat, and a plugin checks each kind:

- **Websites** (`web-vitals`, [settings](docs/configuration.md#web-vitalsuptime)):
  whether the site answers and how fast (`uptime`), when its TLS
  certificate expires (`tls`), page speed by phase (`perf`), security
  headers and cookie flags (`headers`), DNS resolution (`dns`), a phrase
  the page must contain (`content`, opt-in) and when the domain's
  registration expires (`domain_expiry`).
- **Hosts** (`network`, [Hosts and network checks](docs/network.md)): a
  database, a mail server or a router, named by DNS name or IP address.
  `port` asks whether a TCP port accepts a connection, and `ping` whether
  the host answers, how fast, and how many replies are lost.
- **Host resources** (`host`, [Host resources (exporters & Proxmox)](docs/host.md)):
  read from `node_exporter` or `windows_exporter` (auto-detected on `:9100` / `:9182`), or zero-agent from Proxmox for any target carrying a Proxmox `guest` or `node` scope: the
  scrape itself (`exporter`), `cpu`, `memory`, `disk_space` with a
  forecast of when the disk fills, `disk_io`, the services you name
  (`service`), and request and error rates from an app's own metrics URL
  (`traffic`).
- **Scheduled jobs** (`heartbeat`, [Heartbeats (cron jobs and backups)](docs/heartbeats.md)):
  a backup or a cron job calls a secret URL each time it runs, and
  `checkin` reports it Down when the calls stop arriving or the job
  reports a failure.

What it does with the results:

- **[Alerts](docs/alerting.md)** go to a webhook, by email, or both, and
  only on sustained change: three failed probes in a row by default, never
  one. A silence holds alerts during planned work. When BEACON itself
  cannot take a measurement, the probe is "not measured": it never counts
  toward an outage, and a run of them is reported as BEACON's own fault.
  With `remind_every` set, a Down alert is [repeated while the target
  stays down](docs/alerting.md#reminders-while-still-down).
- **[Why it went down](docs/cause-verifier.md)**: for a confirmed outage,
  BEACON reads what Proxmox, systemd and Docker know about the target and
  files it as a crash, a clean stop, planned or unknown. What stands
  behind a target is set from its edit form or in `beacon.toml`.
- **[Analysts](docs/intelligence.md)** flag response times that look
  unusual for that target. They are advisory: a signal never changes a
  target's state and never sends an alert.
- **[The dashboard](docs/web-interface.md)** shows every target's state,
  uptime, trends and monthly reports, and adds, edits
  and removes targets without a restart. The same port serves a
  **[JSON API](docs/api.md)**. Wrong tokens are backed off per client
  address.
- **[`/metrics` and a readiness endpoint](docs/monitoring-beacon.md)** let
  Prometheus and the container's health check watch BEACON itself.
- **[`beacon backup` and `beacon restore`](docs/backup.md)** copy the
  database while BEACON runs, and put it back while BEACON is stopped.

## Quick start

Pull the published image with Docker Compose. Download the Compose file and
persist a generated API token in `.env`:

```bash
curl -LO https://raw.githubusercontent.com/sairen-industries/beacon/main/docker-compose.example.yml
cp docker-compose.example.yml docker-compose.yml
echo "BEACON_API_TOKEN=$(openssl rand -hex 32)" > .env
chmod 600 .env
cat .env   # copy the hex value after BEACON_API_TOKEN= for the dashboard login
docker compose up -d
```

To monitor a Linux Docker host itself immediately, start the optional `node-exporter` sidecar with `docker compose --profile host-metrics up -d`, then add a **Host** target pointing at `node-exporter` with exporter URL `http://node-exporter:9100/metrics` to light up `01 HOST INSTRUMENTS` on `#/display`.

Open `http://<host>:8080/`, enter the same token when the dashboard asks for it, and add targets in the UI. BEACON creates a minimal config on first start and stores it in the named `beacon-config` volume, so no manual file setup is needed.

To hand-edit `beacon.toml` from the start instead, download `beacon.example.toml`, bind-mount `./config:/etc/beacon` in `docker-compose.yml`, and make it writable by the container's non-root user (uid 65532):

```bash
mkdir -p ./config
curl -fsSL https://raw.githubusercontent.com/sairen-industries/beacon/main/beacon.example.toml -o ./config/beacon.toml
sudo chown -R 65532:65532 ./config   # omit sudo if already root
```

### Migrating from the `beacon-config` volume to `./config`

If you started with the named `beacon-config` volume and later need to edit `beacon.toml` directly or place files like `pve-root-ca.pem` in `/etc/beacon`, copy your existing config out first so you keep the targets you already added:

```bash
mkdir -p ./config
docker compose cp beacon:/etc/beacon/beacon.toml ./config/beacon.toml
sudo chown -R 65532:65532 ./config   # omit sudo if already root
# In docker-compose.yml, replace `beacon-config:/etc/beacon` with `./config:/etc/beacon`
docker compose up -d
```

**The whole `./config` directory is mounted read-write, not just the file.**
Adding or editing a target through the GUI does a temp-file-then-rename write
next to `beacon.toml`, which needs the *directory* to be writable inside the
container -- not only the file. Docker cannot make a single bind-mounted
file's parent directory writable by mounting just that file, so mounting only
`beacon.toml` would let the GUI read settings but fail every write with a
permission error.

BEACON runs as a non-root user (uid 65532) inside the container, and both
`./config` and its database volume need to be writable by that user:

- **`./config`** (bind-mounted): `sudo chown -R 65532:65532 ./config` (omit `sudo` if already root), as above. Skipping this makes every GUI write fail with a permission error (the read endpoints still work, since reading `beacon.toml` only needs it to be world-readable).
- **`/var/lib/beacon`** (the database): a named volume works with no extra setup because the image pre-creates it owned by uid 65532. If you bind-mount a host directory instead, make it writable by uid 65532 first, for example:
  `mkdir -p ./beacon-data && sudo chown 65532:65532 ./beacon-data`

To build from source instead, see [Development](docs/development.md).

## Documentation

`beacon.example.toml` shows every option, with a comment on each. The
pages below are the manual, one per subject.

| Page | What is on it |
|---|---|
| [Overview](docs/overview.md) | The plugin architecture in one paragraph, and the plugins, the analysts, the dashboard and the store in another. |
| [Alerting behavior](docs/alerting.md) | When an alert fires and when it does not, then "What an alert says", "Email", "Test alerts", "Silences" and "Reminders while still down". |
| [Intelligence (advisory)](docs/intelligence.md) | "Built-in analysts", "Episodes", "Learning status", "Checkpoints" and `beacon replay`. |
| [The cause verifier](docs/cause-verifier.md) | The categories and their rules, `[target.scope]`, the Proxmox token, the Docker facts script and follow-ups. |
| [Web interface](docs/web-interface.md) | The API token, `BEACON_DISPLAY_TOKEN`, the always-on Pitwall display (`#/display`), and the Dashboard (overview, target page, reports and target form). |
| [API](docs/api.md) | Every route and what it returns, example responses, request bodies, security headers and caching. |
| [Monitoring BEACON](docs/monitoring-beacon.md) | `/api/ready` and `/api/health`, `/metrics`, "Which build is running" and "Logs". |
| [Backup and restore](docs/backup.md) | "Back up", "Restore", "Deleting files on the volume" and "The lock file". |
| [Configuration](docs/configuration.md) | "The target-wide `interval` has no effect", retention, what a save from the dashboard rewrites, the settings of every `web-vitals` metric ("Redirects" is under `web-vitals.uptime`) and the environment variables. |
| [Hosts and network checks](docs/network.md) | "Host targets", `network.port`, `network.ping` and "ICMP without privileges". |
| [Host resources (exporters & Proxmox)](docs/host.md) | "Zero-agent Proxmox hosts & guests", "Installing an exporter" (including auto-detection & Compose sidecar), "The opt-in", "The scrape", "Settings", "Verdicts", "The fill forecast", "Skipped and Unmeasured", "Credentials" and `traffic`. |
| [Heartbeats (cron jobs and backups)](docs/heartbeats.md) | "Creating one", "The two URLs", `period` and `grace`, and "The token is the secret". |
| [Development](docs/development.md) | The gate, the UI build, the generated files and the commit-message hook. |
| [Adding a plugin](docs/plugin-template/README.md) | A compiling skeleton to copy, with its checklist. |

## Development

BEACON is a Rust workspace under `crates/`, with a TypeScript dashboard
under `ui/` whose build output, `ui/dist`, is committed. `scripts/gate.sh`
is the single definition of "passing", and `scripts/gate.sh --quick` runs
the fast subset. Enable the commit-message hook once per clone:

```bash
git config core.hooksPath .githooks
```

[Development](docs/development.md) has the gate's steps, the UI build and
the commands that regenerate the three files under `ui/src/generated/`.

## License

Apache License 2.0. Copyright 2026 SAIREN LTD. See [LICENSE](LICENSE) and
[NOTICE](NOTICE).
