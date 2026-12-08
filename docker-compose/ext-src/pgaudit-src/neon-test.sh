#!/bin/bash
# [pigeon] pgaudit's suite reconnects as the roles it creates. Upstream runs
# it with trust authentication; the compute asks for a password, and
# PGPASSWORD holds only cloud_admin's. So give libpq a password file for
# all three roles, and give regress_user1 an MD5 hash of a known password
# ('password') in place of the suite's hash of an unknown one, in both the
# script and the expected output (the suite checks that it is redacted).
set -ex
cd "$(dirname "${0}")"
OLD_HASH=md565cb1da342495ea6bb0418a6e5718c38
NEW_HASH=md5$(printf '%s' passwordregress_user1 | md5sum | cut -d' ' -f1)
PGPASSFILE=$(mktemp)
export PGPASSFILE
trap 'rm -f "${PGPASSFILE}"; sed -i "s/${NEW_HASH}/${OLD_HASH}/" sql/pgaudit.sql expected/pgaudit.out' EXIT
sed -i "s/${OLD_HASH}/${NEW_HASH}/" sql/pgaudit.sql expected/pgaudit.out
cat >"${PGPASSFILE}" <<PASS
*:*:*:${PGUSER:-cloud_admin}:${PGPASSWORD:-cloud_admin}
*:*:*:regress_user1:password
*:*:*:regress_user2:password
PASS
chmod 600 "${PGPASSFILE}"
unset PGPASSWORD
if make installcheck; then
  exit 0
fi
# PostgreSQL 19 warns on each login with an MD5 password, which the suite's
# reconnections as regress_user1 now do. Accept a diff that adds only that
# warning; any other difference still fails.
[ -f regression.diffs ] || exit 1
if grep -E '^[-+]' regression.diffs \
  | grep -vE '^(---|\+\+\+) /' \
  | grep -vE '^\+(WARNING:  authenticated with an MD5-encrypted password|DETAIL:  MD5 password support is deprecated and will be removed in a future release of PostgreSQL\.)$' \
  | grep -q .; then
  exit 1
fi
echo "pgaudit: only PostgreSQL 19 MD5 login warnings differ"
