# Security Policy

BEACON handles credentials for your monitoring setup: the API token that
protects `/api/*`, optional SMTP credentials for email alerts, and an optional
read-only Proxmox API token for cause verification. Treat reports about token
handling, authentication, config writes, or network exposure as high priority.

## Reporting a vulnerability

Please report security issues privately rather than opening a public issue.
Use GitHub's private vulnerability reporting on this repository
(**Security → Report a vulnerability**) or email `security@sairen.co.uk`.

Include:

- the affected version or commit,
- a short description of the issue and its impact,
- steps to reproduce or a proof of concept,
- any suggested fix or mitigation.

We aim to acknowledge reports within 3 working days and to ship a fix or
mitigation for confirmed issues as soon as practical. Please give us a chance
to release a fix before public disclosure.

## Supported versions

Security fixes are applied to the latest released version on the `main`
branch. Older releases may receive fixes at our discretion.

## Scope

In scope: BEACON's Rust crates, bundled web UI, Docker image, and release
workflow. Out of scope: vulnerabilities in third-party exporters, Proxmox,
Docker, or other systems BEACON reads from, unless BEACON's handling of their
responses is itself unsafe.
