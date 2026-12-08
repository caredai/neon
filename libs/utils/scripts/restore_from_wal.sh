#!/usr/bin/env bash

set -euxo pipefail

PG_BIN=$1
WAL_PATH=$2
DATA_DIR=$3
PORT=$4
PG_VERSION=$5
SYSID=$(od -A n -j 24 -N 8 -t d8 "$WAL_PATH"/000000010000000000000002* | cut -c 3-)

# The way that initdb is invoked must match how the pageserver runs initdb.
function initdb_with_args {
    local cmd=(
        "$PG_BIN"/initdb
        -E utf8
        -U cloud_admin
        -D "$DATA_DIR"
        --locale 'C.UTF-8'
        --lc-collate 'C.UTF-8'
        --lc-ctype 'C.UTF-8'
        --lc-messages 'C.UTF-8'
        --lc-monetary 'C.UTF-8'
        --lc-numeric 'C.UTF-8'
        --lc-time 'C.UTF-8'
        --sysid="$SYSID"
    )

    case "$PG_VERSION" in
        14)
            # Postgres 14 and below didn't support --locale-provider
            ;;
        15 | 16)
            cmd+=(--locale-provider 'libc')
            ;;
        *)
            # Postgres 17 added the builtin provider
            cmd+=(--locale-provider 'builtin')
            ;;
    esac

    eval env -i LD_LIBRARY_PATH="$PG_BIN"/../lib ASAN_OPTIONS="${ASAN_OPTIONS-}" UBSAN_OPTIONS="${UBSAN_OPTIONS-}" "${cmd[*]}"
}

rm -fr "$DATA_DIR"
initdb_with_args
echo "port=$PORT" >> "$DATA_DIR"/postgresql.conf
echo "shared_preload_libraries='\$libdir/neon_rmgr.so'" >> "$DATA_DIR"/postgresql.conf
# Keep the local WAL up to the end of the checkpoint record at the REDO
# point. Parse the LSN rather than cutting columns: PostgreSQL 19 prints it
# zero-padded (0/014FC6C0), and its checkpoint record is longer.
REDO_LSN=$("$PG_BIN"/pg_controldata -D "$DATA_DIR" | sed -n "s/^Latest checkpoint's REDO location: *//p")
SEG_SIZE=$("$PG_BIN"/pg_controldata -D "$DATA_DIR" | sed -n "s/^Bytes per WAL segment: *//p")
REC_LEN=$("$PG_BIN"/pg_waldump -p "$DATA_DIR"/pg_wal -s "$REDO_LSN" -n 1 | sed -nE 's|.*len \(rec/tot\): *[0-9]+/ *([0-9]+).*|\1|p')
declare -i WAL_SIZE=$((0x${REDO_LSN#*/} % SEG_SIZE + REC_LEN))
"$PG_BIN"/pg_ctl -D "$DATA_DIR" -l "$DATA_DIR/logfile.log" start
"$PG_BIN"/pg_ctl -D "$DATA_DIR" -l "$DATA_DIR/logfile.log" stop -m immediate
cp "$DATA_DIR"/pg_wal/000000010000000000000001 "$DATA_DIR"
cp "$WAL_PATH"/* "$DATA_DIR"/pg_wal/
for partial in "$DATA_DIR"/pg_wal/*.partial ; do mv "$partial" "${partial%.partial}" ; done
dd if="$DATA_DIR"/000000010000000000000001 of="$DATA_DIR"/pg_wal/000000010000000000000001 bs=$WAL_SIZE count=1 conv=notrunc
rm -f "$DATA_DIR"/000000010000000000000001
