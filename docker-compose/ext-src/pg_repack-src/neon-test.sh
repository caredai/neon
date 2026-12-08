#!/bin/bash
# [pigeon] pg_repack master's nosuper test (PG 19 build, pg19-dev-plan X3) runs
# the pg_repack client as roles it creates without a password. Upstream tests
# with trust authentication; the compute asks for one. Give those roles a known
# password in the script and its expected output, and give libpq a password
# file for them. The ver_1.5.2 suite (v17) has none of these roles, so the
# edits do nothing there.
set -ex
cd "$(dirname "${0}")"
FILES="regress/sql/nosuper.sql regress/expected/nosuper.out"
ROLES="rls_owner tbl_other tbl_member"
PGPASSFILE=$(mktemp)
export PGPASSFILE
restore() {
  rm -f "${PGPASSFILE}"
  for r in ${ROLES}; do
    sed -i "s/^CREATE ROLE ${r} WITH LOGIN PASSWORD 'repack';$/CREATE ROLE ${r} WITH LOGIN;/" ${FILES}
  done
}
trap restore EXIT
{
  echo "*:*:*:${PGUSER:-cloud_admin}:${PGPASSWORD:-cloud_admin}"
  for r in ${ROLES}; do
    sed -i "s/^CREATE ROLE ${r} WITH LOGIN;$/CREATE ROLE ${r} WITH LOGIN PASSWORD 'repack';/" ${FILES}
    echo "*:*:*:${r}:repack"
  done
} >"${PGPASSFILE}"
chmod 600 "${PGPASSFILE}"
unset PGPASSWORD
make installcheck
