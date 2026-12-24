#!/usr/bin/env bash
# Reject a malformed commit message. Used by .githooks/commit-msg and by the
# gate's `commits` step, so a commit made with the hook bypassed still fails.
#
# Rules: a non-empty subject; no trailer (Co-Authored-By:, Signed-off-by:,
# Reviewed-by:, Acked-by:) on the subject line; line 2 blank when a body
# follows. Lines starting with '#' are git editor comments and are ignored,
# and so is everything from git's scissors line down: `git commit -v` (or
# commit.verbose=true) puts the staged diff there, uncommented.
#
# Usage: scripts/check-commit-msg.sh <message-file>
set -euo pipefail

file="${1:?usage: check-commit-msg.sh <message-file>}"
msg="$(sed '/^# -\{24\} >8 -\{24\}$/,$d' "$file" | grep -v '^#' || true)"
subject="$(printf '%s\n' "$msg" | sed -n '1p')"
second="$(printf '%s\n' "$msg" | sed -n '2p')"

if [ -z "${subject// /}" ]; then
  echo "commit message: the subject line is empty" >&2
  exit 1
fi
if printf '%s' "$subject" | grep -qiE '(co-authored-by|signed-off-by|reviewed-by|acked-by):'; then
  echo "commit message: a trailer is glued to the subject line:" >&2
  echo "  $subject" >&2
  echo "put trailers at the end of the message, after a blank line" >&2
  exit 1
fi
if [ -n "$second" ]; then
  echo "commit message: line 2 must be blank (subject, blank line, body)" >&2
  exit 1
fi
