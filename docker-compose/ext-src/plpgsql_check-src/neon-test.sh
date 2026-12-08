#!/bin/sh
# [pigeon] The compute preloads pg_stat_statements, which turns on query
# identifiers (compute_query_id=auto). plpgsql_check_profiler_queryid
# expects none without its fake hook ("without a provider of the
# identifiers no statement has one"), so switch them off for the suite.
set -ex
cd "$(dirname "${0}")"
PGOPTIONS="${PGOPTIONS:-} -c compute_query_id=off" make installcheck
