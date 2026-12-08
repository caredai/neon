from __future__ import annotations

import json
from typing import TYPE_CHECKING

import pytest
from fixtures.pg_version import PgVersion

if TYPE_CHECKING:
    from fixtures.neon_fixtures import NeonEnv


def _prefetch_hits(plan) -> int:
    """Sum the "Prefetch Hits" of every node in a JSON EXPLAIN plan."""
    hits = 0

    def walk(node):
        nonlocal hits
        if isinstance(node, dict):
            hits += node.get("Prefetch Hits", 0)
            for v in node.values():
                walk(v)
        elif isinstance(node, list):
            for v in node:
                walk(v)

    walk(plan)
    return hits


@pytest.mark.parametrize("io_method", ["sync", "worker"])
def test_prefetch_io_method(neon_simple_env: NeonEnv, io_method: str):
    """
    Read streams prefetch from the pageserver under every io_method.

    The neon smgr reads in the issuing backend, so the buffer manager treats it
    as under io_method=sync (smgr_reads_synchronously): read streams issue
    smgrprefetch() advice ahead of the reads. Without that, io_method=worker
    read each block on demand and a bitmap heap scan had no prefetch hits.
    """
    env = neon_simple_env
    if env.pg_version == PgVersion.V17:
        pytest.skip("io_method exists since PostgreSQL 18")

    ep = env.endpoints.create_start(
        "main",
        config_lines=[
            "shared_buffers=16MB",
            "neon.max_file_cache_size=0",
            "neon.file_cache_size_limit=0",
            "autovacuum=off",
            "effective_io_concurrency=32",
            f"io_method={io_method}",
        ],
    )
    cur = ep.connect().cursor()
    cur.execute("select setseed(0.5)")
    cur.execute(
        "create table t as select g as pk, (random()*100000)::int as sk, repeat('x', 200) as filler "
        "from generate_series(1, 100000) g"
    )
    cur.execute("create index on t(sk)")
    cur.execute("vacuum (freeze, analyze) t")
    cur.execute("checkpoint")
    ep.stop()
    ep.start()

    cur = ep.connect().cursor()
    cur.execute("show io_method")
    assert cur.fetchone()[0] == io_method
    cur.execute("set enable_indexscan = off")
    cur.execute("set enable_seqscan = off")
    cur.execute(
        "explain (analyze, prefetch, format json) select sum(pk) from t where sk between 10000 and 40000"
    )
    plan = cur.fetchone()[0]
    assert "Bitmap Heap Scan" in json.dumps(plan)
    assert _prefetch_hits(plan) > 1000, plan
