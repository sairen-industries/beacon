#!/usr/bin/env bash
# The build pipeline's gate: every check, re-run in every environment it
# applies to, in one command.
#
# Why one script: in the plugin slice `docker build` was verified at task 1
# and broken for the next eight tasks while tests and clippy stayed green,
# because the failure only existed inside the build context. A check that is
# not re-run is not a check. The same script backs the per-task gate
# (--quick), the whole-branch gate (default) and, from slice 1, CI.
#
# Usage:
#   scripts/gate.sh            full gate: clean tree, commits, tooling, fmt,
#                              clippy, tests, ignored (network) tests, UI
#                              build + ui/dist drift, docker build, real-site
#                              run
#   scripts/gate.sh --quick    clean tree, commits, tooling, fmt, clippy,
#                              tests (per-task gate)
#   scripts/gate.sh --quick --skip fmt   skip named steps. A skip is shown as
#                              SKIP and the result as "PASSED WITH SKIPS",
#                              never plain PASSED; a full run with any skip
#                              fails, since a skipped check was not re-run.
#
# Every step checks the working tree, and `docker build` copies untracked
# files in, so the clean step fails first on anything uncommitted or
# untracked: the gate measures what a commit would ship, not what happens to
# be on disk. Commit, then gate.
#
# Run it from any checkout: `cd <worktree> && /path/to/main/scripts/gate.sh`
# gates the worktree with main's copy of the gate, which is how a branch is
# kept from grading itself with a gate it edited.
#
# Steps `commits` and `tooling` run in both modes: `commits` checks every
# commit message since ${GATE_BASE:-main} with scripts/check-commit-msg.sh,
# and `tooling` runs the pipeline's own tests.
#
# Environment:
#   GATE_BASE         the ref the `commits` step measures the branch from
#                     (default: main; CI sets origin/main)
#   GATE_REAL_SITES   space-separated URLs the real-site step monitors
#                     (default: https://example.com). Every metric of every
#                     target must be probed, and its latest outcome must be
#                     up or degraded. The same run also requires, inside the
#                     real container: `beacon --health-check` (readiness)
#                     passes, /metrics answers the metrics token with a
#                     beacon_target_state series and names the commit
#                     the image was built from, /api/status carries the
#                     security headers, and `beacon backup` succeeds.
#   GATE_SMOKE_WAIT   seconds to wait for every metric's first probe
#                     (default: 90)
#   GATE_PORT         host port for the container (default: 18080; 8080 is
#                     often held by an ssh tunnel on the dev machine)
#
# Output: one PASS/FAIL/SKIP line per step, a summary, and full logs under
# target/gate/. Exits 1 if any step failed.
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
MODE=full
SKIP=","
while [ $# -gt 0 ]; do
  case "$1" in
    --quick) MODE=quick ;;
    --skip) [ -n "${2:-}" ] || { echo "--skip needs a comma-separated list of steps" >&2; exit 2; }
            SKIP="$SKIP$2,"; shift ;;  # repeatable: skips accumulate
    -h|--help) sed -n '2,/^set -uo/p' "$0" | sed '$d'; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT" || exit 1
LOG_DIR="$ROOT/target/gate"
mkdir -p "$LOG_DIR"
rm -f "$LOG_DIR"/*.log "$LOG_DIR"/*.note "$LOG_DIR/summary.txt"

REAL_SITES="${GATE_REAL_SITES:-https://example.com}"
SMOKE_WAIT="${GATE_SMOKE_WAIT:-90}"
PORT="${GATE_PORT:-18080}"
SHA="$(git rev-parse --short HEAD)"
# The stamp the image must report: build.rs uses the same 12-character form.
COMMIT="$(git rev-parse --short=12 HEAD)"
IMAGE="beacon-gate:$SHA"
CONTAINER="beacon-gate-$$"
FAILED=0
SKIPPED=""
DOCKER_BUILT=0
CFG_DIR=""
SUMMARY=()

cleanup() {
  docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
  [ "$DOCKER_BUILT" = 1 ] && docker rmi "$IMAGE" >/dev/null 2>&1
  [ -n "$CFG_DIR" ] && rm -rf "$CFG_DIR"
  return 0
}
trap cleanup EXIT

# run_step NAME COMMAND... : run COMMAND with output to target/gate/NAME.log.
run_step() {
  local name="$1"; shift
  local log="$LOG_DIR/$name.log"
  if [[ "$SKIP" == *",$name,"* ]]; then
    SKIPPED="$SKIPPED $name"
    SUMMARY+=("SKIP  $name")
    echo "SKIP  $name"
    return 0
  fi
  local start=$SECONDS
  "$@" >"$log" 2>&1
  local rc=$?
  local secs=$((SECONDS - start))
  local extra=""
  [ -f "$LOG_DIR/$name.note" ] && extra="  $(cat "$LOG_DIR/$name.note")" && rm -f "$LOG_DIR/$name.note"
  if [ $rc -eq 0 ]; then
    SUMMARY+=("PASS  $name (${secs}s)$extra")
    echo "PASS  $name (${secs}s)$extra"
  else
    FAILED=1
    SUMMARY+=("FAIL  $name (${secs}s, exit $rc)$extra  log: target/gate/$name.log")
    echo "FAIL  $name (${secs}s, exit $rc)$extra"
    tail -n 30 "$log" | sed 's/^/      /'
  fi
}

# --- steps -----------------------------------------------------------------

step_clean() {
  local dirty
  dirty="$(git status --porcelain --untracked-files=all)"
  [ -z "$dirty" ] && return 0
  echo "uncommitted or untracked files; commit them (or delete them) and re-run:"
  echo "$dirty"
  return 1
}

# Every commit on this branch passes the commit-message check. GATE_BASE is
# the ref the branch is measured from (CI sets origin/main). A commit made
# with the hook bypassed is caught here.
step_commits() {
  local base="${GATE_BASE:-main}" shas sha bad=0 msgfile
  if ! git rev-parse --verify --quiet "$base" >/dev/null; then
    echo "no ref $base; nothing to check"
    return 0
  fi
  shas="$(git rev-list "$base..HEAD")"
  if [ -z "$shas" ]; then
    echo "no commits since $base"
    return 0
  fi
  msgfile="$(mktemp)"
  for sha in $shas; do
    git log -1 --format=%B "$sha" >"$msgfile"
    if ! "$HERE/check-commit-msg.sh" "$msgfile"; then
      echo "  in $(git log -1 --format='%h %s' "$sha")"
      bad=1
    fi
  done
  rm -f "$msgfile"
  return $bad
}

# The pipeline's own tooling tests, from the checkout being gated.
step_tooling() {
  if [ -f "$ROOT/.claude/workflows/beacon-slice-run.js" ]; then
    node "$ROOT/scripts/test-pipeline.mjs" || return 1
  fi
  "$ROOT/scripts/test-check-commit-msg.sh"
}

step_fmt() { cargo fmt --all --check; }

step_clippy() { cargo clippy --workspace --all-targets -- -D warnings; }

# Tests, with the workspace total computed from every binary's result line.
# --no-fail-fast so one failing binary does not hide the rest: the log and
# the total then cover every binary, and a fixer sees every failure at once.
step_test() {
  cargo test --workspace --no-fail-fast 2>&1
  local rc=$?
  "$HERE/test-total.sh" "$LOG_DIR/test.log" >"$LOG_DIR/test.note" 2>&1 || true
  return $rc
}

step_test_ignored() {
  cargo test --workspace --no-fail-fast -- --ignored 2>&1
  local rc=$?
  "$HERE/test-total.sh" "$LOG_DIR/test_ignored.log" >"$LOG_DIR/test_ignored.note" 2>&1 || true
  return $rc
}

# ui/dist is committed, so a UI change that was not rebuilt ships stale
# assets. Rebuild and fail on any difference.
step_ui() {
  # Reinstall when the lockfile is newer than the last install, so a task
  # that changes dependencies is built against them.
  ( cd ui \
    && { [ package-lock.json -ot node_modules/.package-lock.json ] || npm ci --no-audit --no-fund; } \
    && npm run build ) || return 1
  local drift
  drift="$(git status --porcelain -- ui/dist)"
  if [ -n "$drift" ]; then
    echo "ui/dist differs from a fresh build; rebuild and commit it:"
    echo "$drift"
    return 1
  fi
}

step_docker() { docker build --build-arg BEACON_COMMIT="$COMMIT" -t "$IMAGE" . && DOCKER_BUILT=1; }

# Run the built image against real sites and read the result back through
# the API, the way an operator would. In the same container, check
# readiness (the HEALTHCHECK command), /metrics behind the metrics token,
# the security headers and `beacon backup`: the distroless image is the
# only place the flags, env and binary paths are what ships.
step_real_site() {
  # Only an image built by this run counts; a same-SHA image from an earlier
  # run may predate uncommitted-then-reverted changes.
  [ "$DOCKER_BUILT" = 1 ] || { echo "the docker step did not build an image in this run"; return 1; }
  CFG_DIR="$(mktemp -d)"
  local cfg="$CFG_DIR"
  mkdir -p "$cfg/beacon"
  {
    printf '[store]\npath = "/var/lib/beacon/beacon.db"\n\n'
    printf '[defaults]\ninterval = "15s"\ntimeout = "10s"\n'
    local i=0
    for url in $REAL_SITES; do
      i=$((i + 1))
      printf '\n[[target]]\nname = "gate-%d"\nurl  = "%s"\n' "$i" "$url"
    done
  } >"$cfg/beacon/beacon.toml"
  echo "--- config"; cat "$cfg/beacon/beacon.toml"

  local token="gate-$$-$SHA"
  local mtoken="gate-metrics-$$-$SHA"
  docker create --name "$CONTAINER" -p "127.0.0.1:$PORT:8080" \
    -e BEACON_API_TOKEN="$token" -e BEACON_METRICS_TOKEN="$mtoken" \
    "$IMAGE" >/dev/null || return 1
  # Docker Desktop cannot bind-mount temp dirs reliably; copy the config in.
  docker cp "$cfg/beacon" "$CONTAINER:/etc/" || return 1
  docker start "$CONTAINER" >/dev/null || return 1

  local status="" waited=0
  while [ $waited -lt "$SMOKE_WAIT" ]; do
    sleep 5; waited=$((waited + 5))
    if ! docker ps -q --filter "name=$CONTAINER" | grep -q .; then
      echo "container exited"; docker logs "$CONTAINER"; return 1
    fi
    status="$(curl -fsS -H "Authorization: Bearer $token" "http://127.0.0.1:$PORT/api/status" 2>/dev/null)" || continue
    # Done once every metric of every target has been probed at least once.
    if echo "$status" | jq -e 'length > 0 and all(.[]; (.metrics | length > 0) and all(.metrics[]; .last_probe_at != null))' >/dev/null 2>&1; then
      break
    fi
  done
  echo "--- /api/status after ${waited}s"
  echo "$status" | jq . 2>/dev/null || echo "$status"
  echo "--- container logs"; docker logs "$CONTAINER" 2>&1 | tail -n 40
  echo "--- health"; docker inspect --format '{{.State.Health.Status}}' "$CONTAINER"

  [ -n "$status" ] || { echo "API never answered on 127.0.0.1:$PORT"; return 1; }

  echo "--- readiness: beacon --health-check inside the container"
  docker exec "$CONTAINER" /usr/local/bin/beacon --health-check \
    || { echo "the container's health check failed"; return 1; }

  echo "--- /metrics with the metrics token"
  local metrics
  metrics="$(curl -fsS -H "Authorization: Bearer $mtoken" "http://127.0.0.1:$PORT/metrics")" \
    || { echo "/metrics refused the metrics token"; return 1; }
  echo "$metrics" | grep -E '^beacon_(ready|target_state)' | head -n 20
  echo "$metrics" | grep -q '^beacon_target_state{' \
    || { echo "/metrics has no beacon_target_state series"; return 1; }
  echo "$metrics" | grep -F "beacon_build_info{"
  echo "$metrics" | grep -qF ",commit=\"$COMMIT\"} 1" \
    || { echo "/metrics does not name the commit $COMMIT"; return 1; }

  echo "--- security headers on /api/status"
  local headers
  headers="$(curl -fsS -D - -o /dev/null -H "Authorization: Bearer $token" "http://127.0.0.1:$PORT/api/status")" \
    || { echo "/api/status failed"; return 1; }
  echo "$headers"
  echo "$headers" | grep -qi '^x-content-type-options: nosniff' \
    && echo "$headers" | grep -qi '^content-security-policy: ' \
    || { echo "security headers missing"; return 1; }

  echo "--- backup inside the container"
  docker exec "$CONTAINER" /usr/local/bin/beacon backup /var/lib/beacon/gate-backup.db \
    || { echo "beacon backup failed inside the container"; return 1; }

  echo "--- verdict"
  echo "$status" | jq -r '.[] | .name as $t | .metrics[] |
    "\($t)  \(.plugin)/\(.metric)  state=\(.state) outcome=\(.last_outcome // "none") probed=\(.last_probe_at // "never")"'
  # Pass only on a measured success. An allow-list, not "not down": a state
  # stays Unknown until failure_threshold probes confirm it, so an
  # unreachable site would pass a state check this early, and any future
  # outcome (e.g. one meaning "could not measure") must fail until someone
  # decides otherwise.
  local unprobed bad
  unprobed="$(echo "$status" | jq '[.[].metrics[] | select(.last_probe_at == null)] | length')"
  bad="$(echo "$status" | jq '[.[].metrics[] | select(.last_probe_at != null and (.last_outcome | IN("up", "degraded") | not))] | length')"
  echo "$(echo "$status" | jq '[.[].metrics[]] | length') metric(s), $unprobed never probed, $bad not up/degraded" >"$LOG_DIR/real_site.note"
  [ "$unprobed" = "0" ] && [ "$bad" = "0" ]
}

# --- run -------------------------------------------------------------------

echo "gate ($MODE) at $SHA in $ROOT"
run_step clean step_clean
run_step commits step_commits
run_step tooling step_tooling
run_step fmt step_fmt
run_step clippy step_clippy
run_step test step_test
if [ "$MODE" = full ]; then
  run_step test_ignored step_test_ignored
  run_step ui step_ui
  run_step docker step_docker
  run_step real_site step_real_site
fi

if [ $FAILED -ne 0 ]; then
  VERDICT="GATE FAILED"
elif [ -n "$SKIPPED" ] && [ "$MODE" = full ]; then
  FAILED=1
  VERDICT="GATE FAILED: a full gate skipped$SKIPPED"
elif [ -n "$SKIPPED" ]; then
  VERDICT="GATE PASSED WITH SKIPS:$SKIPPED"
else
  VERDICT="GATE PASSED"
fi
{
  echo "gate ($MODE) at $SHA"
  printf '%s\n' "${SUMMARY[@]}"
  echo "$VERDICT"
} >"$LOG_DIR/summary.txt"
echo
cat "$LOG_DIR/summary.txt"
exit $FAILED
