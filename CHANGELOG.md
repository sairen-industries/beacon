# Changelog

All notable changes to BEACON are documented here. This project follows
[Semantic Versioning](https://semver.org/).

## [0.1.0] - Unreleased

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
