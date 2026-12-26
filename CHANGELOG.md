# Changelog

All notable changes to BEACON are documented here. This project follows
[Semantic Versioning](https://semver.org/).

## [0.2.1] - 2026-12-26

### Fixed

- **Honest zero-agent Proxmox QEMU VM telemetry:** running QEMU VMs where
  Proxmox reports `disk == 0` now emit `Skipped` on `disk_space` instead of a
  fake `0% used`; QEMU VMs without ballooning/guest memory stats (`balloon`
  absent or `0`, or `mem >= maxmem` without `freemem`) emit `Skipped` on
  `memory` instead of a false `100%` Degraded warning. QEMU RAM is reported
  from `freemem` when available; LXC guests and nodes are unchanged.
- **Plain `http://` targets are advisory-only on security headers by default:**
  `web-vitals.headers.required` now defaults to all six checks on HTTPS and
  none on plain HTTP (`score = 100`, `Outcome::Up`), while explicit `required`
  values are enforced on both schemes.
- **Setup-time redirect discovery (`POST /api/targets/probe-url` & target form):**
  probing a Website URL on blur (or via **Check URL**) detects first-hop
  `301`/`302`/`303`/`307`/`308` redirects without following them, resolves
  relative `Location` targets, redacts credentials, and displays an inline
  approval callout letting you choose **Use `<location>`**, **Follow redirects
  instead** (`follow_redirects = 5`), or **Keep as-is** — never mutating
  silently.
- **Cleaner Compose setup and startup logs:** `docker-compose.example.yml`
  passes optional `BEACON_METRICS_TOKEN`, `BEACON_DISPLAY_TOKEN` and
  `BEACON_PROXMOX_TOKEN` through from `.env` via `${VAR:-}` and includes a
  commented unprivileged-LXC `net.ipv4.ping_group_range` hint; repetitive
  `analyst not applicable` startup lines are now `DEBUG`.
- **Docs:** clarified `sudo` is optional for root users when running
  `chown -R 65532:65532 ./config`.

## [0.2.0] - 2026-12-25

- **Obsidian Pitwall always-on display (`#/display`, alias `#/wall`):** zero-config
  16:9 wallboard with rock-steady 3-column geometry (concentric 3-ring CPU/RAM/Disk
  host radar gauges and service LED pips, Hero KPI strip, single-unit Telemetry
  Scope with dashed `100% CAPACITY LIMIT` disk-exhaustion projections, 44-slot
  24h availability matrix, `DNS / TCP / TLS / TTFB` HTTP timing waterfall, and a
  vertical Cause Verifier forensic timeline + TLS/domain/heartbeat readiness
  footer). Collapses cleanly to a 2-column layout with 2-column matrix/waterfall
  expansion when no host telemetry is configured, formats sub-millisecond LAN
  probes as `<1 ms`, falls back to domain expiry when no TLS checks exist, and
  includes 3s cursor/control auto-hide plus `f` (fullscreen) and `Escape` shortcuts.
- **Read-only `BEACON_DISPLAY_TOKEN` (`--display-token`):** unlocks strictly
  the `GET` endpoints used by `#/display` while denying `/api/settings`,
  `/api/targets/{id}/config`, `/api/targets/probe-exporter`, `/metrics`, and all
  mutations.
- **Zero-agent Proxmox node & guest host telemetry:** reuses the read-only
  `PVEAuditor` token (`[evidence.proxmox]` + `BEACON_PROXMOX_TOKEN`) to supply
  live `cpu`, `memory` and `disk_space` (including linear fill forecasting) for
  Host and Website targets carrying `[target.scope] guest` or the new
  `[target.scope] node`, sharing a 10s TTL cached read per node/guest while
  always preferring `node_exporter` / `windows_exporter` when configured.
- **Automatic host exporter detection (`POST /api/targets/probe-exporter`):**
  strictly validated, SSRF-safe read-only probe for `:9100/metrics`
  (`node_exporter`) and `:9182/metrics` (`windows_exporter`), wired into the
  Add/Edit Host Target form with one-time blur auto-detection, **Detect exporter**
  / **Re-check** controls, and an inline install hint when no exporter answers.
- **Optional self-host `node-exporter` Compose sidecar:** opt-in
  `prom/node-exporter:v1.9.1` under `profiles: ["host-metrics"]` in
  `docker-compose.example.yml` (`docker compose --profile host-metrics up -d`)
  with no published host ports and no Docker socket mount.

## [0.1.0] - 2026-12-24

Initial public release.

- Single-container Rust monitor for websites, hosts, host resources and
  scheduled jobs.
- Deterministic cause verification for confirmed outages using Proxmox,
  systemd and Docker evidence.
- Zero-agent host metrics from Prometheus exporters, including disk fill
  forecasting.
- Advisory latency baseline analyst with `beacon replay` for evaluating
  recorded history.
- Web dashboard, JSON API, `/metrics`, alerts by webhook and email, silences,
  reports.
- SQLite storage with automatic retention pruning, backup and restore.
- Multi-arch container images for `linux/amd64` and `linux/arm64`.
