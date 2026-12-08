from __future__ import annotations

from typing import TYPE_CHECKING

import pytest
from fixtures.pg_version import PgVersion

if TYPE_CHECKING:
    from fixtures.neon_fixtures import NeonEnv


def test_pg_plan_advice_preload(neon_simple_env: NeonEnv, pg_version: PgVersion):
    """
    PG 19 computes preload pg_plan_advice next to neon. Check that compute_ctl
    starts such a compute, that EXPLAIN (PLAN_ADVICE) works without a LOAD,
    and that pg_plan_advice.advice changes the plan.
    """
    if pg_version == PgVersion.V17:
        pytest.skip("pg_plan_advice is new in PostgreSQL 19")

    env = neon_simple_env
    endpoint = env.endpoints.create_start(
        "main", config_lines=["shared_preload_libraries='neon,pg_plan_advice'"]
    )

    assert endpoint.safe_psql("SHOW shared_preload_libraries")[0][0] == "neon,pg_plan_advice"

    endpoint.safe_psql_many(
        [
            "CREATE TABLE t (a int PRIMARY KEY, b text)",
            "INSERT INTO t SELECT g, 'x' FROM generate_series(1, 10000) g",
            "VACUUM ANALYZE t",
        ]
    )
    query = "EXPLAIN (COSTS OFF, PLAN_ADVICE) SELECT * FROM t WHERE a = 42"

    plan = "\n".join(r[0] for r in endpoint.safe_psql(query))
    assert "Index Scan using t_pkey on t" in plan, plan
    assert "Generated Plan Advice:" in plan, plan
    assert "INDEX_SCAN(t public.t_pkey)" in plan, plan

    with endpoint.cursor() as cur:
        cur.execute("SET pg_plan_advice.advice = 'SEQ_SCAN(t)'")
        cur.execute(query)
        plan = "\n".join(r[0] for r in cur.fetchall())
    assert "Seq Scan on t" in plan, plan
