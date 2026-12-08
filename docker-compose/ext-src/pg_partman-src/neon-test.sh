#!/bin/bash
# [pigeon] pg_partman has no pg_regress suite: its tests are pgTAP files run
# with pg_prove (test/README_test.md). They expect pg_partman in schema
# partman, pgtap in public, a superuser, and max_locks_per_transaction above
# 64 (compute.sh sets it). Only the top-level files and test_pg17plus run in
# one rolled-back transaction each; the other subfolders need manual steps.
# test-time-monthly-source-generated.sql hard-codes a row count that holds
# only for some days of the month (see the TODO at its top), so it is left out.
set -ex
# v17 ran nothing here before (no REGRESS in the Makefile); keep it so.
if [[ ${PG_VERSION:-v19} != v19 ]]; then exit 0; fi
cd "$(dirname "${0}")"
dropdb --if-exists contrib_regression
createdb contrib_regression
export PGDATABASE=contrib_regression
psql -Xq -v ON_ERROR_STOP=1 -c 'CREATE SCHEMA partman; CREATE EXTENSION pg_partman SCHEMA partman; CREATE EXTENSION pgtap;'
TESTS=$(ls test/*.sql test/test_pg17plus/*.sql | grep -v '/test-time-monthly-source-generated\.sql$')
pg_prove -of ${TESTS}
dropdb contrib_regression
