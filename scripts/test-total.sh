#!/usr/bin/env bash
# Sum every test binary's result line from `cargo test` output.
#
# `cargo test --workspace` prints one "test result:" line per test binary
# (each integration test file, each crate's unit tests, each crate's
# doc-tests). Quoting any single line as "the total" is the mistake this
# script exists to stop: it happened three times in the plugin slice.
#
# Usage:
#   cargo test --workspace 2>&1 | scripts/test-total.sh
#   scripts/test-total.sh target/gate/test.log
#
# Prints one line:
#   TOTAL passed=208 failed=0 ignored=4 binaries=31
# and exits 1 if any test failed or no result line was found at all (a
# build failure prints none, and "0 passed" must not read as success).
set -euo pipefail

awk '
  /^test result:/ {
    binaries++
    for (i = 1; i <= NF; i++) {
      n = $(i - 1)
      if ($i ~ /^passed;?$/)  passed  += n
      if ($i ~ /^failed;?$/)  failed  += n
      if ($i ~ /^ignored;?$/) ignored += n
    }
  }
  END {
    printf "TOTAL passed=%d failed=%d ignored=%d binaries=%d\n", passed, failed, ignored, binaries
    if (binaries == 0 || failed > 0) exit 1
  }
' "${1:-/dev/stdin}"
