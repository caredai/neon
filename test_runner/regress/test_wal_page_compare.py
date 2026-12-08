"""
WAL page comparison (Pigeon pg19-dev-plan task Q2).

Run a workload on a Neon compute. Replay the same WAL on a plain PostgreSQL
instance of the same build, which keeps every relation on local disk (md smgr)
and loads only neon_rmgr. Then compare every relation page that the pageserver
reconstructs at the end LSN with the page that plain replay produced.

Both sides start from the pageserver's fullbackup at a start LSN L0 and apply
the same WAL, L0..E, so any difference is a bug in the pageserver's WAL
decoding, ingest or redo (or in neon_rmgr), not in the workload.
"""

from __future__ import annotations

import io
import json
import os
import re
import tarfile
import time
from typing import TYPE_CHECKING, Any

import pytest
from fixtures.common_types import Lsn
from fixtures.log_helper import log
from fixtures.neon_fixtures import NeonEnvBuilder, PgBin, VanillaPostgres
from fixtures.pageserver.utils import wait_for_last_record_lsn
from fixtures.utils import query_scalar

if TYPE_CHECKING:
    from pathlib import Path

    from fixtures.neon_fixtures import Endpoint
    from fixtures.pg_version import PgVersion
    from fixtures.port_distributor import PortDistributor

BLCKSZ = 8192

# Relation file names: <relfilenode>[_fork][.segno]
REL_FILE_RE = re.compile(r"^(\d+)(?:_(fsm|vm|init))?(?:\.(\d+))?$")


def mixed_workload(endpoint: Endpoint, pg_bin: PgBin):
    """
    A workload that touches the record types the pageserver handles itself
    (heap and neon heap records with VM clears, multixacts, relation and
    database create/drop, truncation) and the main index AMs, plus pgbench.
    """
    connstr = endpoint.connstr()
    pg_bin.run_capture(["pgbench", "-i", "-s", "4", connstr])

    steps = [
        # heap, VM and freeze
        "CREATE TABLE h (id int PRIMARY KEY, n int, v text)",
        "INSERT INTO h SELECT g, g, repeat('x', g % 200) FROM generate_series(1, 40000) g",
        "VACUUM (FREEZE) h",
        "UPDATE h SET n = n + 1 WHERE id % 7 = 0",  # HOT
        "UPDATE h SET id = id + 1000000 WHERE id % 11 = 0",  # non-HOT, cross page
        "DELETE FROM h WHERE id % 13 = 0",
        "SELECT count(*) FROM h",  # on-access pruning (sets VM bits on v19)
        "VACUUM h",
        "INSERT INTO h SELECT g, g, 'y' FROM generate_series(2000000, 2005000) g",
        "VACUUM (FREEZE) h",
        "UPDATE h SET n = -n WHERE id BETWEEN 100 AND 300",
        # indexes of each AM
        "CREATE INDEX h_n_hash ON h USING hash (n)",
        "CREATE INDEX h_id_brin ON h USING brin (id)",
        "CREATE INDEX h_v_btree ON h (v, n)",
        "CREATE TABLE g (id int, p point, b box, a int[], t tsvector)",
        """INSERT INTO g SELECT g, point(g % 300, g / 300), box(point(g % 100, g % 50), point(g % 100 + 1, g % 50 + 1)),
              ARRAY[g % 10, g % 100, g % 1000], to_tsvector('simple', 'w' || (g % 500) || ' z' || (g % 37))
           FROM generate_series(1, 30000) g""",
        "CREATE INDEX g_gist ON g USING gist (b)",
        "CREATE INDEX g_spgist ON g USING spgist (p)",
        "CREATE INDEX g_gin ON g USING gin (a)",
        "CREATE INDEX g_gin_t ON g USING gin (t) WITH (fastupdate = on)",
        "INSERT INTO g SELECT g, point(g, g), box(point(g, g), point(g + 1, g + 1)), ARRAY[g], to_tsvector('simple', 'q' || g) FROM generate_series(30001, 35000) g",
        "DELETE FROM g WHERE id % 5 = 0",
        "VACUUM g",
        # TOAST
        "CREATE TABLE big (id int, d text)",
        "ALTER TABLE big ALTER COLUMN d SET STORAGE EXTERNAL",
        "INSERT INTO big SELECT g, string_agg(md5(g::text || i::text), '') FROM generate_series(1, 200) g, generate_series(1, 300) i GROUP BY g",
        "UPDATE big SET d = d || 'z' WHERE id % 3 = 0",
        "DELETE FROM big WHERE id % 4 = 0",
        # sequences and subtransactions (more than 64, so the subxid cache overflows)
        "CREATE SEQUENCE s",
        "SELECT count(nextval('s')) FROM generate_series(1, 1000)",
        """DO $$ BEGIN FOR i IN 1..200 LOOP BEGIN INSERT INTO h VALUES (3000000 + i, i, 's');
              IF i % 3 = 0 THEN RAISE EXCEPTION 'x'; END IF; EXCEPTION WHEN others THEN NULL; END; END LOOP; END $$""",
        # two-phase commit
        "BEGIN; INSERT INTO h VALUES (4000001, 1, '2pc'); PREPARE TRANSACTION 'p1'",
        "COMMIT PREPARED 'p1'",
        "BEGIN; DELETE FROM h WHERE id = 4000001; PREPARE TRANSACTION 'p2'",
        "ROLLBACK PREPARED 'p2'",
        # rewrites, truncation, drops
        "CREATE TABLE r AS SELECT g AS id, md5(g::text) AS m FROM generate_series(1, 20000) g",
        "CREATE INDEX ON r (m)",
        "CLUSTER r USING r_m_idx",
        "ALTER TABLE r ADD COLUMN c int DEFAULT 7",
        "ALTER TABLE r ALTER COLUMN id TYPE bigint",
        "VACUUM FULL h",
        "DELETE FROM r WHERE id > 10000",
        "VACUUM r",  # truncates the heap
        "CREATE TABLE tr AS SELECT * FROM r",
        "TRUNCATE tr",
        "INSERT INTO tr SELECT * FROM r LIMIT 100",
        "DROP TABLE big",
        # unlogged
        "CREATE UNLOGGED TABLE u (id int PRIMARY KEY, v text)",
        "INSERT INTO u SELECT g, 'u' FROM generate_series(1, 5000) g",
        # databases
        "CREATE DATABASE db_wal STRATEGY wal_log",
        "CREATE DATABASE db_copy STRATEGY file_copy",
        "DROP DATABASE db_copy",
        "CHECKPOINT",
        "UPDATE pgbench_accounts SET filler = 'f' WHERE aid % 50 = 0",
    ]
    with endpoint.cursor() as cur:
        cur.execute("SET statement_timeout = '600s'")
        for step in steps:
            log.info(f"workload: {step[:80]}")
            cur.execute(step)

    # COPY FREEZE into a table created in the same transaction
    conn = endpoint.connect()
    conn.autocommit = False
    with conn.cursor() as cur:
        cur.execute("CREATE TABLE cf (a int, b text)")
        rows = "".join(f"{i}\tc{i}\n" for i in range(20000))
        cur.copy_expert("COPY cf FROM STDIN WITH (FREEZE)", io.StringIO(rows))
    conn.commit()
    with conn.cursor() as cur:
        cur.execute("INSERT INTO cf VALUES (-1, 'after freeze')")
        cur.execute("UPDATE cf SET b = 'u' WHERE a % 1000 = 0")
    conn.commit()

    # multixacts: two sessions share-lock the same rows
    c1 = endpoint.connect()
    c2 = endpoint.connect()
    c1.autocommit = False
    c2.autocommit = False
    with c1.cursor() as k1, c2.cursor() as k2:
        k1.execute("SELECT * FROM h WHERE id < 2000 FOR SHARE")
        k2.execute("SELECT * FROM h WHERE id < 2000 FOR KEY SHARE")
        c1.commit()
        k2.execute("UPDATE h SET n = n + 1 WHERE id < 500")
        c2.commit()
    for c in (conn, c1, c2):
        c.close()

    pg_bin.run_capture(["pgbench", "-c", "4", "-j", "2", "-T", "15", connstr])

    with endpoint.cursor() as cur:
        cur.execute("SELECT count(*) FROM pgbench_accounts")
        cur.execute("VACUUM (FREEZE)")


def list_rel_files(root: Path) -> dict[str, Path]:
    """Relation files under global/ and base/<db>/, keyed by relative path."""
    out: dict[str, Path] = {}
    for top in [root / "global", *sorted((root / "base").iterdir())]:
        if not top.is_dir():
            continue
        for f in top.iterdir():
            if REL_FILE_RE.match(f.name):
                out[str(f.relative_to(root))] = f
    return out


def unlogged_relfilenodes(files: dict[str, Path]) -> set[str]:
    """'<dir>/<relfilenode>' of relations that have an init fork."""
    res = set()
    for rel in files:
        d, name = os.path.split(rel)
        m = REL_FILE_RE.match(name)
        assert m
        if m.group(2) == "init":
            res.add(f"{d}/{m.group(1)}")
    return res


def compare_pages(a: bytes, b: bytes) -> int | None:
    """First differing byte offset, ignoring pd_checksum (bytes 8-9)."""
    if a == b:
        return None
    for i in range(BLCKSZ):
        if 8 <= i < 10:
            continue
        if a[i] != b[i]:
            return i
    return None


def compare_datadirs(pageserver_dir: Path, replay_dir: Path) -> tuple[list[dict[str, Any]], int]:
    ps_files = list_rel_files(pageserver_dir)
    rp_files = list_rel_files(replay_dir)
    unlogged = unlogged_relfilenodes(ps_files) | unlogged_relfilenodes(rp_files)

    diffs: list[dict[str, Any]] = []
    pages = 0
    for rel in sorted(set(ps_files) | set(rp_files)):
        d, name = os.path.split(rel)
        m = REL_FILE_RE.match(name)
        assert m
        fork = m.group(2) or "main"
        # FSM is not WAL-logged exactly: replay updates it as a hint.
        if fork == "fsm":
            continue
        # Unlogged relations have no WAL for their main/vm forks.
        if fork != "init" and f"{d}/{m.group(1)}" in unlogged:
            continue

        a = ps_files[rel].read_bytes() if rel in ps_files else b""
        b = rp_files[rel].read_bytes() if rel in rp_files else b""
        nblocks = max(len(a), len(b)) // BLCKSZ
        for blk in range(nblocks):
            pa = a[blk * BLCKSZ : (blk + 1) * BLCKSZ]
            pb = b[blk * BLCKSZ : (blk + 1) * BLCKSZ]
            pages += 1
            # A block missing on one side counts as all-zero there.
            pa = pa or bytes(BLCKSZ)
            pb = pb or bytes(BLCKSZ)
            off = compare_pages(pa, pb)
            if off is not None:
                diffs.append(
                    {
                        "file": rel,
                        "block": blk,
                        "offset": off,
                        "pageserver_lsn": pa[:8].hex(),
                        "replay_lsn": pb[:8].hex(),
                        "pageserver_len": len(a) // BLCKSZ,
                        "replay_len": len(b) // BLCKSZ,
                    }
                )
    return diffs, pages


def take_fullbackup_dir(pg_bin: PgBin, env, lsn: Lsn, out_dir: Path, tar_path: Path) -> None:
    pg_bin.take_fullbackup(env.pageserver, env.initial_tenant, env.initial_timeline, lsn, tar_path)
    out_dir.mkdir(mode=0o700)
    with tarfile.open(tar_path) as tar:
        tar.extractall(out_dir)


@pytest.mark.timeout(1200)
def test_wal_page_compare(
    neon_env_builder: NeonEnvBuilder,
    pg_bin: PgBin,
    pg_version: PgVersion,
    port_distributor: PortDistributor,
    test_output_dir: Path,
):
    env = neon_env_builder.init_start()
    tenant, timeline = env.initial_tenant, env.initial_timeline
    endpoint = env.endpoints.create_start(
        "main", config_lines=["max_prepared_transactions = 10", "autovacuum = off"]
    )
    ps_http = env.pageserver.http_client()

    # Start replay on a segment the compute wrote from its first byte, so the
    # safekeepers have a complete copy of it.
    with endpoint.cursor() as cur:
        cur.execute("SELECT pg_switch_wal()")
        cur.execute("CREATE TABLE warmup AS SELECT 1 AS x")
        cur.execute("CHECKPOINT")
        start_lsn = Lsn(query_scalar(cur, "SELECT pg_current_wal_insert_lsn()"))
    wait_for_last_record_lsn(ps_http, tenant, timeline, start_lsn)
    log.info(f"start_lsn = {start_lsn}")

    replay_dir = test_output_dir / "replay_pgdata"
    take_fullbackup_dir(pg_bin, env, start_lsn, replay_dir, test_output_dir / "start.tar")

    mixed_workload(endpoint, pg_bin)
    endpoint.stop()

    # The end of WAL: wait until the pageserver has ingested everything the
    # safekeepers have.
    sk_status = env.safekeepers[0].http_client().timeline_status(tenant, timeline)
    end_lsn = sk_status.commit_lsn
    wait_for_last_record_lsn(ps_http, tenant, timeline, end_lsn)
    detail = ps_http.timeline_detail(tenant, timeline)
    assert Lsn(detail["last_record_lsn"]) == end_lsn
    last_rec_start = Lsn(detail["prev_record_lsn"])
    log.info(f"end_lsn = {end_lsn}, last record at {last_rec_start}")

    # Plain replay: a standby that streams from a safekeeper, stops after the
    # last record and promotes. No hot standby and no autovacuum, so nothing
    # but replay touches the pages. Promotion rather than shutdown, because
    # the end-of-recovery checkpoint flushes every buffer, while
    # REL_17_STABLE_neon's shutdown restartpoint skips CheckPointBuffers()
    # (fixed on v19 by neon-postgres a13bc51142d).
    port = port_distributor.get_port()
    sk = env.safekeepers[0]
    vanilla = VanillaPostgres(replay_dir, pg_bin, port, init=False)
    vanilla.configure(
        [
            "shared_preload_libraries = 'neon_rmgr'",
            "hot_standby = off",
            "autovacuum = off",
            "max_prepared_transactions = 10",
            f"primary_conninfo = 'host=localhost port={sk.port.pg} "
            f"options=''-c timeline_id={timeline} tenant_id={tenant}'' application_name=q2_replay'",
            f"recovery_target_lsn = '{last_rec_start}'",
            "recovery_target_inclusive = on",
            "recovery_target_action = 'promote'",
            "recovery_prefetch = off",
        ]
    )
    (replay_dir / "standby.signal").touch()
    replay_log = test_output_dir / "replay.log"
    vanilla.start(log_path=str(replay_log))
    deadline = time.time() + 600
    while "database system is ready to accept connections" not in replay_log.read_text():
        assert time.time() < deadline, "replay did not reach the end LSN"
        time.sleep(1)
    vanilla.stop()
    replay_log_text = replay_log.read_text()
    assert "recovery stopping after WAL location" in replay_log_text, replay_log_text[-4000:]

    ps_dir = test_output_dir / "pageserver_pgdata"
    take_fullbackup_dir(pg_bin, env, end_lsn, ps_dir, test_output_dir / "end.tar")

    diffs, pages = compare_datadirs(ps_dir, replay_dir)
    (test_output_dir / "page_diffs.json").write_text(json.dumps(diffs, indent=1))
    log.info(f"compared {pages} pages, {len(diffs)} differ")
    for d in diffs[:50]:
        log.info(f"diff: {d}")
    assert pages > 1000
    assert diffs == [], f"{len(diffs)} pages differ, see page_diffs.json"
