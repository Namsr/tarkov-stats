"""Synthetic size of app telemetry storage format 1. No local journals or VPS."""
import argparse
import json
from pathlib import Path
import random
import sqlite3
import zlib

def measure(raids, installs, details, seed):
    source = (Path(__file__).resolve().parents[1] / "rust/backend/src/app_telemetry.rs").read_text(encoding="utf-8")
    schema = source.split('const SCHEMA: &str = "', 1)[1].split('";', 1)[0]
    db = sqlite3.connect(":memory:")
    db.executescript(schema)
    rng = random.Random(seed)
    db.executemany("INSERT INTO installations(id,hash) VALUES(?,?)",
                   ((i.to_bytes(16, "little"), rng.randbytes(32)) for i in range(installs)))
    for i in range(raids):
        install = (i % installs).to_bytes(16, "little")
        raid_id = rng.randbytes(32)
        day = 20_700 + i // (10 * installs)
        mode = rng.randrange(1, 4)
        map_code = rng.randrange(1, 14)
        cycle = "example-season" if mode == 3 else ""
        killed = int(i % 2 == 0)
        started = day * 86_400_000 + i % (10 * installs) * 500
        # Matches Rust compact() layout, including nullable numeric/ordinal codes.
        stats = [details, 200, 15, 450, 3200, 1800, 1500, 2, 33, 1, None,
                 None, 2, 3, 4, 15 if killed else None, [[2, details]],
                 [[j+1, rng.randrange(1, 134), rng.randrange(1800),
                   rng.randrange(1, 31), rng.randrange(2000)] for j in range(details)]]
        raw = json.dumps([1, started, started+1_800_000, None, 0, 0,
                          2 if killed else 1, 1, 1800, 60, stats],
                         separators=(",", ":")).encode()
        db.execute("INSERT INTO raids VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                   (install, raid_id, 1, day, map_code, mode, cycle, 1,
                    1-killed, killed, details, 1, rng.randbytes(32),
                    zlib.compress(raw, 1)))
        db.execute("""INSERT INTO counts VALUES(?,?,?,?,?,?,?,?,?,?,?)
                   ON CONFLICT(install,day,map,mode,cycle) DO UPDATE SET
                   raids=raids+1,known_outcome=known_outcome+1,
                   survived=survived+excluded.survived,killed=killed+excluded.killed,
                   kills=kills+excluded.kills,known_kills=known_kills+1""",
                   (install, day, map_code, mode, cycle, 1, 1, 1-killed, killed, details, 1))
    db.execute("INSERT INTO received_daily SELECT install,day,sum(raids) FROM counts GROUP BY install,day")
    db.execute("INSERT INTO received_global SELECT day,sum(accepted) FROM received_daily GROUP BY day")
    db.execute("INSERT INTO registration_daily VALUES(?,?)",(20700,installs))
    db.commit()
    allocated = db.execute("PRAGMA page_count").fetchone()[0] * db.execute("PRAGMA page_size").fetchone()[0]
    return allocated, allocated / raids

if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--raids", type=int, default=150_000)
    p.add_argument("--installs", type=int, default=5_000)
    p.add_argument("--detail-counts", type=int, nargs="+", default=[0,5,20])
    p.add_argument("--seed", type=int, default=301)
    args = p.parse_args()
    if args.raids < 1 or args.installs < 1 or any(n<0 or n>100 for n in args.detail_counts):
        p.error("positive raid/installation counts and 0..100 details required")
    for n in args.detail_counts:
        size, per = measure(args.raids, args.installs, n, args.seed)
        print(f"{n} details: {size:,} bytes allocated (including all counters, indexes, installations), {per:.1f} B/raid; at 50k/day {per*50_000*365/2**30:.2f} GiB/year; excludes WAL and backups", flush=True)
