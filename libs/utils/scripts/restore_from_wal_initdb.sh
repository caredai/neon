#!/bin/bash

# like restore_from_wal.sh, but takes existing initdb.tar.zst

set -euxo pipefail

PG_BIN=$1
WAL_PATH=$2
DATA_DIR=$3
PORT=$4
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
