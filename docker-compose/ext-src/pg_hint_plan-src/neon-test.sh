#!/bin/bash
# [pigeon] pg_hint_plan sets client_min_messages to DEBUG1 for part of its
# suite. With the harness's shared_buffers=1MB a few catalog pages are read
# from the pageserver there, and neon's smgr reports each read at DEBUG1
# ("[NEON_SMGR] neon_get_request_lsns ...", with the statement's error
# position). Accept a failure whose diff adds only those lines and their
# position context; any other difference still fails.
set -ex
cd "$(dirname "${0}")"
if make installcheck; then
  exit 0
fi
[ -f regression.diffs ] || exit 1
if grep -E '^[-+]' regression.diffs \
  | grep -vE '^(---|\+\+\+) /' \
  | grep -vE '^\+(DEBUG:  \[NEON_SMGR\] neon_get_request_lsns |LINE [0-9]+: |[[:space:]]+\^$)' \
  | grep -q .; then
  exit 1
fi
echo "pg_hint_plan: only neon smgr DEBUG1 messages differ"
