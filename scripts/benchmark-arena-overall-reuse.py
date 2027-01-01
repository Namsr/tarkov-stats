"""Local synthetic comparison of existing and prepared Arena Overall worker paths.

Usage: python scripts/benchmark-arena-overall-reuse.py /path/to/before /path/to/after
No production data, credentials, or network access required.
"""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import random
import sqlite3
import statistics
import subprocess
import tempfile
import time

SCHEMA = """
CREATE TABLE arena_mode_stats(
  aid INTEGER, arena_mode TEXT, hours REAL, games_count INTEGER,
  kd_ratio REAL, win_rate REAL, headshot_rate REAL, kills_per_match REAL,
  damage_per_match REAL, parser_version INTEGER, PRIMARY KEY(aid,arena_mode)
);
CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
CREATE INDEX idx_arena_mode_stats_comparison ON arena_mode_stats(
 arena_mode,parser_version,games_count,hours,aid,kd_ratio,win_rate,
 headshot_rate,kills_per_match,damage_per_match
);
CREATE TABLE unrelated(n INTEGER);
INSERT INTO unrelated VALUES(0);
"""


def seed(db, count):
    rng = random.Random(989)
    db.executescript("PRAGMA journal_mode=WAL;" + SCHEMA)
    db.executemany(
        "INSERT INTO arena_mode_stats VALUES (?,'overall',?,?,?,?,?,?,?,?)",
        ((aid, rng.randrange(1, 2000), rng.randrange(5, 2000),
          None if aid % 7 == 0 else rng.random() * 5,
          rng.random() * 100, rng.random() * 100,
          rng.random() * 25, rng.random() * 500, 5)
         for aid in range(1, count + 1)),
    )
    db.executemany("INSERT INTO excluded_players VALUES(?)",
                   ((aid,) for aid in range(101, count + 1, 101)))
    db.commit()


def run(binary, db, writer, queries, churn_every=0):
    env = {**os.environ, "SQLITE_PATH": str(db)}
    process = subprocess.Popen([str(binary)], env=env, stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE, text=True, encoding="utf-8")
    outputs, durations = [], []
    try:
        for index, (aid, statistic) in enumerate(queries):
            if churn_every and index % churn_every == 0:
                writer.execute("UPDATE unrelated SET n=n+1")
                writer.commit()
            request = {"version": 1, "id": index + 1, "args": [
                {"kind": "arena", "args": [aid, "overall", statistic]}
            ]}
            start = time.perf_counter()
            process.stdin.write(json.dumps(request) + "\n")
            process.stdin.flush()
            result = json.loads(process.stdout.readline())
            durations.append((time.perf_counter() - start) * 1000)
            if result.get("id") != index + 1 or "result" not in result:
                raise RuntimeError(result)
            outputs.append(result["result"])
        process.stdin.close()
        if process.wait(timeout=10) != 0:
            raise RuntimeError(f"Worker exited with {process.returncode}")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
    return durations, outputs


def report(samples):
    ordered = sorted(samples)
    return {"n": len(ordered), "p50_ms": round(statistics.median(ordered), 2),
            "p95_ms": round(ordered[int(0.95 * len(ordered))], 2)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--rows", type=int, default=60000)
    parser.add_argument("--statistic", choices=["mixed","median","trimmed_mean"], default="mixed")
    parser.add_argument("--scenario", choices=["stable","writer-churn","pair-churn","triple-churn","quad-churn"], action="append")
    args = parser.parse_args()
    binaries = {"before": args.before.resolve(strict=True),
                "after": args.after.resolve(strict=True)}
    if args.rows < 100:
        parser.error("--rows must be at least 100")
    with tempfile.TemporaryDirectory(prefix="arena-overall-bench-") as temp:
        path = Path(temp) / "players.db"
        with closing(sqlite3.connect(path)) as writer:
            seed(writer, args.rows)
            queries = [(2 + (i * 13) % (args.rows - 3),
                        ("median" if i % 2 else "trimmed_mean") if args.statistic == "mixed" else args.statistic)
                       for i in range(40)]
            for scenario in args.scenario or ("stable", "writer-churn", "pair-churn", "triple-churn", "quad-churn"):
                measurements = {"before": [], "after": []}
                expected = None
                for role in ("before", "after", "after", "before"):
                    elapsed, results = run(binaries[role], path, writer, queries,
                                           churn_every={"stable":0,"writer-churn":1,"pair-churn":2,"triple-churn":3,"quad-churn":4}[scenario])
                    if expected is None:
                        expected = results
                    if results != expected:
                        raise AssertionError(f"Exact JSON parity failed: {scenario}, {role}")
                    measurements[role].append(elapsed)
                for role, samples in measurements.items():
                    print(json.dumps({"scenario": scenario, "role": role,
                                      "rows": args.rows, "exact_json": True,
                                      "first_four": report([x for s in samples for x in s[:4]]),
                                      "remaining": report([x for s in samples for x in s[4:]])}))


if __name__ == "__main__":
    main()
