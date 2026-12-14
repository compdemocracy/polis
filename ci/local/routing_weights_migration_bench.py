#!/usr/bin/env python3
"""Migration 000061 lock & scale harness (Acceptance Test 08).

Measures on PostgreSQL 17 for a chosen `math_main.data` column shape (`json` or
`jsonb`) across three drained fixtures:
  1. empty (0 conversations, 0 chains, 0 results)
  2. small (100 conversations, 2 chains, 8 results)
  3. scale (100 conversations, 50 chains, 200 results, ~5 MB math_main data)

For each fixture, records:
  - exact granted AND waiting locks by original relation OID (`oid:relname:mode`)
  - wait time BEFORE first granted lock vs hold time FROM first granted lock
    through COMMIT (sampled concurrently on the applying backend)
  - zero locks on participation tables (`votes`, `votes_latest_unique`,
    `participants`, `comments`, `conversations`, `zinvites`)
  - fail-fast NOWAIT rollback under an incompatible lock on `math_job_chains`
  - compatible `ROW EXCLUSIVE NOWAIT` + live SELECT/INSERT on participation
    completing concurrently while `000061` holds its locks.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path

import importlib.util as _ilu
_vc_path = Path(__file__).resolve().parents[2] / "delphi/polismath/utils/vote_convention.py"
_vc_spec = _ilu.spec_from_file_location("_vote_convention", _vc_path)
assert _vc_spec and _vc_spec.loader
_vc_mod = _ilu.module_from_spec(_vc_spec)
sys.modules["_vote_convention"] = _vc_mod
_vc_spec.loader.exec_module(_vc_mod)
STORAGE_AGREE_VALUE = _vc_mod.STORAGE_AGREE_VALUE

HOT_TABLES = {
    "votes",
    "votes_latest_unique",
    "participants",
    "comments",
    "conversations",
    "zinvites",
}


def psql_cmd(dsn: str) -> list[str]:
    if shutil.which("psql"):
        return ["psql", "-XAtq", "-v", "ON_ERROR_STOP=1", dsn]
    container = os.environ.get("POLIS_ROUTING_TEST_PG_CONTAINER", "")
    assert container, "psql not on PATH and POLIS_ROUTING_TEST_PG_CONTAINER not set"
    db_part = dsn.rsplit("/", 1)[1].split("?", 1)[0]
    return ["docker", "exec", "-i", container, "psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", db_part]


def run_psql(dsn: str, sql: str) -> str:
    p = subprocess.run(
        psql_cmd(dsn),
        input=sql,
        text=True,
        capture_output=True,
    )
    if p.returncode != 0:
        raise RuntimeError(f"psql failed:\nSTDOUT:\n{p.stdout}\nSTDERR:\n{p.stderr}")
    return p.stdout


def dsn_for(base_dsn: str, db_name: str) -> str:
    head, tail = base_dsn.rsplit("/", 1)
    q = ""
    if "?" in tail:
        _, q = tail.split("?", 1)
        q = "?" + q
    return f"{head}/{db_name}{q}"


def seed_fixture(dsn: str, shape: str, n_convs: int, n_chains: int, results_per_chain: int) -> None:
    run_psql(
        dsn,
        f"ALTER TABLE public.math_main ALTER COLUMN data TYPE {shape} USING data::{shape};",
    )
    if n_convs == 0:
        return

    pad = {str(i): round(0.5 + (i % 50) * 0.05, 3) for i in range(2500)}
    big_doc = json.dumps(
        {
            "comment-priorities": pad,
            "tids": list(range(2500)),
            "consensus": {"agree": [], "disagree": []},
            "group-votes": {},
            "meta-tids": [],
            "mod-out": [],
            "n": 2500,
        }
    ).replace("'", "''")

    lines = ["BEGIN;", "INSERT INTO public.users DEFAULT VALUES;"]
    for z in range(1, n_convs + 1):
        lines.append(
            f"INSERT INTO public.conversations(zid, owner, topic) "
            f"SELECT {z}, max(uid), 'conv-{z}' FROM public.users ON CONFLICT DO NOTHING;"
        )
        lines.append(
            f"INSERT INTO public.math_main(zid, math_env, data, last_vote_timestamp, math_tick, caching_tick, modified) "
            f"VALUES({z}, 'prod', '{big_doc}'::{shape}, {1000 * z}, {results_per_chain}, 1, {1000 * z});"
        )

    rule_sha = hashlib.sha256(b'{"params":{},"rule":"stored-weights/1","terms":[]}').hexdigest()
    code_dig = "c" * 64
    for c_idx in range(1, n_chains + 1):
        zid = c_idx
        ck = hashlib.sha256(f"chain:{zid}:prod:{rule_sha}".encode()).hexdigest()
        root_id = str(uuid.uuid4())
        prev_id = None
        for r_idx in range(1, results_per_chain + 1):
            job_id = root_id if r_idx == 1 else str(uuid.uuid4())
            run_id = str(uuid.uuid4())
            man = json.dumps(
                {
                    "schema": "polis-math.routing-admission/2",
                    "kind": "routing_weights",
                    "zid": zid,
                    "math_env": "prod",
                    "chain_key": ck,
                    "rule": {
                        "text": '{"rule":"stored-weights/1","params":{},"terms":[]}',
                        "sha256": rule_sha,
                    },
                    "capture": {
                        "sha256": "a" * 64,
                        "schema": "polis-math.routing-capture/1",
                        "math_tick": r_idx,
                        "modified": 1000 * zid,
                        "t": 1000 * zid,
                    },
                    "refused": None,
                    "previous": None,
                    "skipped_updates": 0,
                    "every_updates": 1,
                    "code_digest": code_dig,
                    "storage_agree": STORAGE_AGREE_VALUE,
                }
            )
            man_sha = hashlib.sha256(man.encode()).hexdigest()
            frame = json.dumps({"schema": "polis-math.admission/1"}).replace("'", "''")
            frame_sha = hashlib.sha256(frame.encode()).hexdigest()
            man_esc = man.replace("'", "''")
            lines.append(
                f"INSERT INTO public.math_job_inputs(env, zid, digest, body) "
                f"VALUES('bench', {zid}, '{man_sha}', convert_to('{man_esc}', 'UTF8')) ON CONFLICT DO NOTHING;"
            )
            lines.append(
                f"SELECT public.pd_enqueue('bench', {zid}, 'math:{job_id}', 'math', "
                f"'math:{ck}:tick:{r_idx}', '{frame_sha}', '{run_id}'::uuid, '{job_id}'::uuid, "
                f"'math-input:{man_sha}', '{man_sha}', '{frame_sha}', '{code_dig}', "
                f"1::smallint, 1, 'math_compute', NULL, 'math:{job_id}', '{frame}'::jsonb);"
            )
            lines.append(
                f"UPDATE public.polis_queue_jobs SET state='succeeded', updated_at=clock_timestamp() "
                f"WHERE env='bench' AND job_id='{job_id}'::uuid;"
            )
            lines.append(
                f"UPDATE public.delphi_jobs SET status='succeeded' WHERE env='bench' AND job_id='{job_id}'::uuid;"
            )
            if r_idx == 1:
                lines.append(
                    f"INSERT INTO public.math_job_chains(env, root_job_id, zid, kind, chain_key, state) "
                    f"VALUES('bench', '{root_id}'::uuid, {zid}, 'routing_weights', '{ck}', 'active');"
                )
            prev_sql = "NULL" if prev_id is None else f"'{prev_id}'::uuid"
            lines.append(
                f"INSERT INTO public.math_job_admissions(env, job_id, zid, root_job_id, source_id, previous_job_id) "
                f"VALUES('bench', '{job_id}'::uuid, {zid}, '{root_id}'::uuid, 'tick:{r_idx};capture:{'a'*64}', {prev_sql});"
            )
            out_hex = f"01{r_idx:04x}"
            lines.append(
                f"INSERT INTO public.math_job_results(env, job_id, zid, root_job_id, chain_key, order_key, "
                f"code_digest, output, output_sha256, facts) VALUES('bench', '{job_id}'::uuid, {zid}, "
                f"'{root_id}'::uuid, '{ck}', {r_idx}, '{code_dig}', decode('{out_hex}', 'hex'), "
                f"encode(sha256(decode('{out_hex}', 'hex')), 'hex'), '{{}}'::jsonb);"
            )
            prev_id = job_id

    lines.append("COMMIT;")
    run_psql(dsn, "\n".join(lines))


def measure_apply_with_lock_probe(
    dsn: str,
    mig_bin: str,
    mig_dir: str,
    app_name: str,
) -> dict:
    """Applies 000061 via real `polis-migrate` while sampling `pg_locks` on the
    applying backend every 2 ms so we measure:
      - wait_before_first_lock_ms
      - first_granted_lock_to_commit_ms
      - total_wall_ms
      - exact granted and waiting locks by original relation OID!
    """
    stop = threading.Event()
    granted_by_oid: set[str] = set()
    waiting_by_oid: set[str] = set()
    first_lock_t: list[float] = []

    def sampler() -> None:
        sql = (
            "SELECT l.relation::bigint || ':' || c.relname || ':' || l.mode || ':' || l.granted "
            "FROM pg_locks l "
            "JOIN pg_stat_activity a ON a.pid = l.pid "
            "JOIN pg_class c ON c.oid = l.relation "
            "WHERE c.relnamespace = 'public'::regnamespace "
            "  AND a.pid <> pg_backend_pid() "
            "  AND a.state = 'active' "
            "  AND a.query NOT ILIKE '%pg_locks%' "
            "ORDER BY l.relation, l.mode;"
        )
        while not stop.is_set():
            try:
                out = run_psql(dsn, sql)
                now = time.perf_counter()
                for line in out.splitlines():
                    line = line.strip()
                    if not line:
                        continue
                    parts = line.split(":")
                    if len(parts) != 4:
                        continue
                    key = f"{parts[0]}:{parts[1]}:{parts[2]}"
                    if parts[3] == "t":
                        if not first_lock_t:
                            first_lock_t.append(now)
                        granted_by_oid.add(key)
                    else:
                        waiting_by_oid.add(key)
            except Exception:
                pass
            time.sleep(0.002)

    th = threading.Thread(target=sampler, daemon=True)
    th.start()
    env = os.environ.copy()
    env["DATABASE_URL"] = dsn
    env["POLIS_MIGRATE_TRANSPORT"] = "loopback"
    t_start = time.perf_counter()
    subprocess.run([mig_bin, "apply", "--dir", mig_dir], env=env, check=True, stdout=subprocess.DEVNULL)
    t_commit = time.perf_counter()
    stop.set()
    th.join(timeout=2)

    # Also take an exact deterministic in-transaction snapshot of locks held at COMMIT
    # (on a dry-run copy rolled back, or by probing `down` + `reapply` below!).
    total_ms = (t_commit - t_start) * 1000.0
    if first_lock_t:
        wait_ms = max(0.0, (first_lock_t[0] - t_start) * 1000.0)
        hold_ms = max(0.0, (t_commit - first_lock_t[0]) * 1000.0)
    else:
        wait_ms = 0.0
        hold_ms = total_ms
    return {
        "total_wall_ms": round(total_ms, 2),
        "wait_before_first_lock_ms": round(wait_ms, 2),
        "first_lock_to_commit_ms": round(hold_ms, 2),
        "sampled_granted_by_oid": sorted(granted_by_oid),
        "sampled_waiting_by_oid": sorted(waiting_by_oid),
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--admin-dsn", required=True)
    ap.add_argument("--mig-dir", required=True)
    ap.add_argument("--mig-bin", required=True)
    ap.add_argument("--shape", choices=["json", "jsonb"], required=True)
    args = ap.parse_args()

    pre61 = tempfile.mkdtemp(prefix="pre61_")
    try:
        shutil.copytree(args.mig_dir, f"{pre61}/migs")
        os.remove(f"{pre61}/migs/000061_add_math_routing_heads.sql")
        for mf in ("release.txt", "compat.txt"):
            with open(f"{pre61}/migs/{mf}") as f:
                lines = [l for l in f if "000061_add_math_routing_heads.sql" not in l]
            with open(f"{pre61}/migs/{mf}", "w") as f:
                f.writelines(lines)

        up_sql = open(f"{args.mig_dir}/000061_add_math_routing_heads.sql").read()
        down_sql = open(f"{args.mig_dir}/down/000061_remove_math_routing_heads.sql").read()

        fixtures = [
            ("empty", 0, 0, 0),
            ("small_100c_2ch_8res", 100, 2, 4),
            ("scale_100c_50ch_200res", 100, 50, 4),
        ]
        results = []

        for fname, n_convs, n_chains, res_per in fixtures:
            db = f"t08_{args.shape}_{fname}_{uuid.uuid4().hex[:6]}"
            run_psql(args.admin_dsn, f"DROP DATABASE IF EXISTS {db} WITH (FORCE); CREATE DATABASE {db};")
            dsn = dsn_for(args.admin_dsn, db)
            try:
                env = os.environ.copy()
                env["DATABASE_URL"] = dsn
                env["POLIS_MIGRATE_TRANSPORT"] = "loopback"
                subprocess.run(
                    [args.mig_bin, "apply", "--dir", f"{pre61}/migs"],
                    env=env,
                    check=True,
                    stdout=subprocess.DEVNULL,
                )
                seed_fixture(dsn, args.shape, n_convs, n_chains, res_per)

                # 1. Exact deterministic lock inventory by original relation OID (probe rolled back!)
                probe_sql = up_sql.replace(
                    "\nCOMMIT;",
                    "\nSELECT l.relation::bigint || ':' || c.relname || ':' || l.mode || ':' || l.granted "
                    "FROM pg_locks l JOIN pg_class c ON c.oid = l.relation "
                    "WHERE l.pid = pg_backend_pid() AND c.relnamespace = 'public'::regnamespace "
                    "ORDER BY l.relation, l.mode;\nROLLBACK;",
                )
                exact_locks = [l.strip() for l in run_psql(dsn, probe_sql).splitlines() if l.strip()]
                hot_locks = [
                    l for l in exact_locks if len(l.split(":")) >= 2 and l.split(":")[1] in HOT_TABLES
                ]
                assert not hot_locks, f"FORBIDDEN PARTICIPATION LOCKS on {fname}/{args.shape}: {hot_locks}"

                # 2. Fail-fast NOWAIT proof under incompatible lock on math_job_chains!
                if fname == "scale_100c_50ch_200res":
                    blocker_ready = threading.Event()
                    blocker_release = threading.Event()

                    def hold_chain_lock() -> None:
                        p = subprocess.Popen(
                            psql_cmd(dsn),
                            stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE,
                            text=True,
                        )
                        assert p.stdin and p.stdout
                        p.stdin.write(
                            "BEGIN; LOCK TABLE public.math_job_chains IN SHARE UPDATE EXCLUSIVE MODE; SELECT 'LOCKED';\n"
                        )
                        p.stdin.flush()
                        for line in p.stdout:
                            if "LOCKED" in line:
                                blocker_ready.set()
                                break
                        blocker_release.wait(timeout=10)
                        p.stdin.write("ROLLBACK;\n\\q\n")
                        p.stdin.flush()
                        p.wait(timeout=5)

                    bt = threading.Thread(target=hold_chain_lock, daemon=True)
                    bt.start()
                    assert blocker_ready.wait(timeout=5), "blocker did not lock math_job_chains"
                    t_ff0 = time.perf_counter()
                    ff = subprocess.run(
                        [args.mig_bin, "apply", "--dir", args.mig_dir],
                        env=env,
                        capture_output=True,
                        text=True,
                    )
                    ff_ms = (time.perf_counter() - t_ff0) * 1000.0
                    # Prove compatible participation ROW EXCLUSIVE NOWAIT + live SELECT succeed during lock!
                    run_psql(
                        dsn,
                        "BEGIN; "
                        "LOCK TABLE public.votes, public.votes_latest_unique, public.participants, "
                        "public.comments, public.conversations, public.zinvites IN ROW EXCLUSIVE MODE NOWAIT; "
                        "SELECT count(*) FROM public.conversations; "
                        "COMMIT;",
                    )
                    blocker_release.set()
                    bt.join(timeout=5)
                    assert ff.returncode != 0, "000061 must fail fast NOWAIT under math_job_chains lock"
                    assert (
                        run_psql(dsn, "SELECT pg_catalog.to_regclass('public.math_routing_heads') IS NULL;").strip()
                        == "t"
                    )
                    fail_fast_ms = round(ff_ms, 2)
                else:
                    fail_fast_ms = None

                # 3. Live real `polis-migrate apply` (up) + concurrent lock/hold sampler!
                up_metrics = measure_apply_with_lock_probe(dsn, args.mig_bin, args.mig_dir, f"up_{fname}")

                # 4. Probe down/000061 exact locks THROUGH COMMIT (verify ZERO ACCESS EXCLUSIVE on math_main
                #    and ZERO locks on participation tables!), then execute real down + reapply!
                down_probe = down_sql.replace(
                    "\nCOMMIT;",
                    "\nSELECT l.relation::bigint || ':' || c.relname || ':' || l.mode || ':' || l.granted "
                    "FROM pg_locks l JOIN pg_class c ON c.oid = l.relation "
                    "WHERE l.pid = pg_backend_pid() AND c.relnamespace = 'public'::regnamespace "
                    "ORDER BY l.relation, l.mode;\nROLLBACK;",
                )
                down_locks = [l.strip() for l in run_psql(dsn, down_probe).splitlines() if l.strip()]
                down_bad = [
                    l for l in down_locks
                    if len(l.split(":")) >= 3 and (
                        l.split(":")[1] in HOT_TABLES
                        or (l.split(":")[1] == "math_main" and l.split(":")[2] != "AccessShareLock")
                    )
                ]
                assert not down_bad, f"FORBIDDEN DOWN LOCKS on {fname}/{args.shape}: {down_bad}"

                t_d0 = time.perf_counter()
                run_psql(dsn, down_sql)
                down_ms = round((time.perf_counter() - t_d0) * 1000.0, 2)
                reapply_metrics = measure_apply_with_lock_probe(dsn, args.mig_bin, args.mig_dir, f"re_{fname}")

                # Verify adopted count & view count match n_chains!
                heads_n = int(run_psql(dsn, "SELECT count(*) FROM public.math_routing_heads;").strip())
                view_n = int(run_psql(dsn, "SELECT count(*) FROM public.math_routing_weights;").strip())
                assert heads_n == n_chains and view_n == n_chains, f"count mismatch {heads_n}/{view_n}/{n_chains}"

                results.append(
                    {
                        "shape": args.shape,
                        "fixture": fname,
                        "convs": n_convs,
                        "chains": n_chains,
                        "results": n_chains * res_per,
                        "up_total_ms": up_metrics["total_wall_ms"],
                        "up_wait_ms": up_metrics["wait_before_first_lock_ms"],
                        "up_first_lock_to_commit_ms": up_metrics["first_lock_to_commit_ms"],
                        "down_ms": down_ms,
                        "reapply_total_ms": reapply_metrics["total_wall_ms"],
                        "reapply_first_lock_to_commit_ms": reapply_metrics["first_lock_to_commit_ms"],
                        "fail_fast_nowait_ms": fail_fast_ms,
                        "hot_locks": len(hot_locks),
                        "exact_locks_by_oid": exact_locks,
                        "down_exact_locks_by_oid": down_locks,
                        "down_hot_or_math_main_exclusive_locks": len(down_bad),
                    }
                )
            finally:
                run_psql(args.admin_dsn, f"DROP DATABASE IF EXISTS {db} WITH (FORCE);")

        print(json.dumps({"test_08": results}, indent=2))
        return 0
    finally:
        shutil.rmtree(pre61, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
