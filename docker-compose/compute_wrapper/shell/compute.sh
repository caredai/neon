#!/usr/bin/env bash
set -eux

# Generate a random tenant or timeline ID
#
# Takes a variable name as argument. The result is stored in that variable.
generate_id() {
    local -n resvar=${1}
    printf -v resvar '%08x%08x%08x%08x' ${SRANDOM} ${SRANDOM} ${SRANDOM} ${SRANDOM}
}

PG_VERSION=${PG_VERSION:-14}

readonly CONFIG_FILE_ORG=/var/db/postgres/configs/config.json
readonly CONFIG_FILE=/tmp/config.json

# Test that the first library path that the dynamic loader looks in is the path
# that we use for custom compiled software
first_path="$(ldconfig --verbose 2>/dev/null \
    | grep --invert-match ^$'\t' \
    | cut --delimiter=: --fields=1 \
    | head --lines=1)"
test "${first_path}" = '/usr/local/lib'

echo "Waiting pageserver become ready."
while ! nc -z pageserver 6400; do
     sleep 1
done
echo "Page server is ready."

cp "${CONFIG_FILE_ORG}" "${CONFIG_FILE}"

 if [[ -n "${TENANT_ID:-}" && -n "${TIMELINE_ID:-}" ]]; then
   tenant_id=${TENANT_ID}
   timeline_id=${TIMELINE_ID}
else
  echo "Check if a tenant present"
  PARAMS=(
       -X GET
       -H "Content-Type: application/json"
       "http://pageserver:9898/v1/tenant"
  )
  tenant_id=$(curl "${PARAMS[@]}" | jq -r .[0].id)
  if [[ -z "${tenant_id}" || "${tenant_id}" = null ]]; then
    echo "Create a tenant"
    generate_id tenant_id
    PARAMS=(
         -X PUT
         -H "Content-Type: application/json"
         -d "{\"mode\": \"AttachedSingle\", \"generation\": 1, \"tenant_conf\": {}}"
        "http://pageserver:9898/v1/tenant/${tenant_id}/location_config"
    )
    result=$(curl "${PARAMS[@]}")
    printf '%s\n' "${result}" | jq .
  fi

  if [[ "${RUN_PARALLEL:-false}" != "true" ]]; then
    echo "Check if a timeline present"
    PARAMS=(
         -X GET
         -H "Content-Type: application/json"
        "http://pageserver:9898/v1/tenant/${tenant_id}/timeline"
    )
    timeline_id=$(curl "${PARAMS[@]}" | jq -r .[0].timeline_id)
  fi
  if [[ -z "${timeline_id:-}" || "${timeline_id:-}" = null ]]; then
    generate_id timeline_id
    PARAMS=(
        -sbf
        -X POST
        -H "Content-Type: application/json"
        -d "{\"new_timeline_id\": \"${timeline_id}\", \"pg_version\": ${PG_VERSION}}"
        "http://pageserver:9898/v1/tenant/${tenant_id}/timeline/"
    )
    result=$(curl "${PARAMS[@]}")
    printf '%s\n' "${result}" | jq .
  fi
fi

if [[ ${PG_VERSION} -ge 19 ]]; then
  # [pigeon] pgx_ulid is not built for v19 yet.
  ulid_extension=
elif [[ ${PG_VERSION} -ge 17 ]]; then
  ulid_extension=pgx_ulid
else
  ulid_extension=ulid
fi
if [[ ${PG_VERSION} -ge 19 ]]; then
  # [pigeon] timescaledb waits for a release that supports PG 19 (X6).
  sed -i "s|,timescaledb||" ${CONFIG_FILE}
  # [pigeon] pgaudit's own tests run on v19 and need it preloaded.
  sed -i "s|,pg_stat_statements|,pg_stat_statements,pgaudit|" ${CONFIG_FILE}
  # [pigeon] PostgreSQL 19 lets logical decoding load only the output
  # plugins named in output_plugin_libraries (default "pgoutput,
  # test_decoding"); wal2json is one the compute ships.
  # [pigeon] pg_partman's pgTAP suite takes more locks per transaction
  # than the default 64 allows.
  jq '.spec.cluster.settings += [{"name": "output_plugin_libraries", "value": "pgoutput, test_decoding, wal2json", "vartype": "string"}, {"name": "max_locks_per_transaction", "value": "256", "vartype": "integer"}]' \
    "${CONFIG_FILE}" >"${CONFIG_FILE}.new" && mv "${CONFIG_FILE}.new" "${CONFIG_FILE}"
fi
if [[ -n ${ulid_extension} ]]; then
  echo "Adding ${ulid_extension}"
  shared_libraries=$(jq -r '.spec.cluster.settings[] | select(.name=="shared_preload_libraries").value' ${CONFIG_FILE})
  sed -i "s|${shared_libraries}|${shared_libraries},${ulid_extension}|" ${CONFIG_FILE}
fi
echo "Overwrite tenant id and timeline id in spec file"
sed -i "s|TENANT_ID|${tenant_id}|" ${CONFIG_FILE}
sed -i "s|TIMELINE_ID|${timeline_id}|" ${CONFIG_FILE}

cat ${CONFIG_FILE}

echo "Start compute node"
/usr/local/bin/compute_ctl --pgdata /var/db/postgres/compute \
     -C "postgresql://cloud_admin@localhost:55433/postgres"  \
     -b /usr/local/bin/postgres                              \
     --compute-id "compute-${RANDOM}"                          \
     --config "${CONFIG_FILE}"
     --dev
