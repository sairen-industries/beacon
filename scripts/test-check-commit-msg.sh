#!/usr/bin/env bash
# Cases for scripts/check-commit-msg.sh. Run by the gate's `tooling` step.
#
# Rationale: two commits in the plugin slice ended up with the co-author
# trailer glued onto the subject line (roadmap row 8.6). The check that
# stops that must itself be pinned, or a later edit can quietly loosen it.
set -uo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail=0

# expect pass <name> <message>
# expect fail <name> <message> <rule>
# A rejection counts only when the check exits 1 and names <rule> on stderr,
# so a missing or crashing check (exit 127, 126, ...) never passes a `fail`
# case by accident.
expect() {
  local want="$1" name="$2" rule="${4:-}" got code
  if [ "$want" = fail ] && [ -z "$rule" ]; then
    echo "FAIL $name (test bug: a fail case must name the rule it breaks)"
    fail=1
    return
  fi
  printf '%s' "$3" >"$tmp/msg"
  "$HERE/check-commit-msg.sh" "$tmp/msg" >/dev/null 2>"$tmp/err"
  code=$?
  case "$code" in
    0) got=pass ;;
    1) got=fail ;;
    *) got="error (exit $code)" ;;
  esac
  if [ "$got" = "$want" ] && { [ -z "$rule" ] || grep -qF -- "$rule" "$tmp/err"; }; then
    echo "ok   $name"
  else
    echo "FAIL $name (wanted $want${rule:+ naming \"$rule\"}, got $got: $(head -n 1 "$tmp/err"))"
    fail=1
  fi
}

# What git writes to the message file for `git commit -v` (or
# commit.verbose=true): the diff sits below the scissors line, uncommented.
verbose_tail=$'# Please enter the commit message for your changes. Lines starting\n# with \'#\' will be ignored, and an empty message aborts the commit.\n#\n# ------------------------ >8 ------------------------\n# Do not modify or remove the line above.\n# Everything below it will be ignored.\ndiff --git a/f b/f\nindex 7898192..422c2b7 100644\n--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n a\n+b\n'

expect pass "subject only" $'feat: add a thing\n'
expect pass "subject, blank, body, trailer" $'feat: add a thing\n\nWhy it exists.\n\nCo-Authored-By: A <a@example.com>\n'
expect pass "git editor comments are ignored" $'feat: add a thing\n# Please enter the commit message\n'
expect pass "verbose commit: diff below the scissors line is ignored" "feat: add a thing"$'\n'"$verbose_tail"
expect fail "trailer glued to the subject" $'feat: add a thing Co-Authored-By: A <a@example.com>\n' \
  "a trailer is glued to the subject line"
expect fail "signed-off-by in the subject, any case" $'fix: x signed-off-by: A <a@example.com>\n' \
  "a trailer is glued to the subject line"
expect fail "body with no blank line after the subject" $'feat: add a thing\nWhy it exists.\n' \
  "line 2 must be blank"
expect fail "empty message" $'' \
  "the subject line is empty"

exit $fail
