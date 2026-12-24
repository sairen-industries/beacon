# Contributing to BEACON

Thanks for considering a contribution. BEACON is a small Rust workspace with a
vanilla TypeScript UI; keeping changes focused and well tested matters more
than size.

## Development setup

See [`docs/development.md`](docs/development.md) for the toolchain, generated
files, and local workflow. In short:

- Rust 1.97 and Node 22.
- Enable the commit-message hook once per clone:

  ```bash
  git config core.hooksPath .githooks
  ```

- `scripts/gate.sh --quick` is the fast per-change gate.
- `scripts/gate.sh` is the full gate: clean tree, commit messages, tooling,
  formatting, clippy, tests, ignored tests, UI build and `ui/dist` drift,
  Docker build, and a real-site container smoke test. Run it on a clean,
  committed tree before opening a pull request.

## Commit messages

Commits must follow `.githooks/commit-msg`: a non-empty subject line, a blank
second line when a body follows, and no trailers glued to the subject. Put any
trailers at the end of the body.

## UI changes

`ui/dist` is committed and embedded into the binary. After changing anything
under `ui/`, run:

```bash
cd ui && npm run build
```

and commit the rebuilt `ui/dist`. Do not edit `ui/src/generated/*` by hand;
regenerate those files from Rust as described in `docs/development.md`.

## Pull requests

- Keep each pull request focused on one change.
- Include tests for behaviour changes and bug fixes.
- Update documentation when behaviour or configuration changes.
- Confirm `scripts/gate.sh` passes on a clean committed tree.
- Fill in the pull request template, including how you verified the change.

By contributing, you agree that your contributions are licensed under the
Apache License 2.0 (see [`LICENSE`](LICENSE)).
