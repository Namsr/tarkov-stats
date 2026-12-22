#!/usr/bin/env python3
"""Archive expired HTTP events and page views by Moscow calendar month."""
import argparse
from contextlib import closing
import os
from pathlib import Path
import sqlite3
import time

DAY = 86400000
TABLES = ("request_events", "page_views")
SCHEMA = """CREATE TABLE IF NOT EXISTS analytics_monthly (
    month TEXT NOT NULL, kind TEXT NOT NULL, host TEXT NOT NULL,
    operation TEXT NOT NULL, mode TEXT NOT NULL,
    events INTEGER NOT NULL, successes INTEGER NOT NULL, server_errors INTEGER NOT NULL,
    not_found INTEGER NOT NULL, rate_limited INTEGER NOT NULL, cache_hits INTEGER NOT NULL,
    latency_sum_ms INTEGER NOT NULL, first_ms INTEGER NOT NULL, last_ms INTEGER NOT NULL,
    PRIMARY KEY(month,kind,host,operation,mode)
) WITHOUT ROWID"""


def rollup(db, table, source, where, args):
    fields = ("coalesce(operation,''),coalesce(mode,'')" if table == "request_events" else "'',''")
    stats = ("""sum(outcome='success'),sum(status>=500),sum(outcome='not_found' OR status=404),
        sum(outcome='rate_limited' OR status=429),sum(coalesce(cache='hit',0)),sum(latency_ms)"""
             if table == "request_events" else "0,0,0,0,0,0")
    db.execute(f"""INSERT INTO analytics_monthly
        SELECT strftime('%Y-%m',occurred_at/1000,'unixepoch','+3 hours'),'{table}',
        coalesce(host,''),{fields},count(*),{stats},min(occurred_at),max(occurred_at)
        FROM {source}.{table} WHERE {where} GROUP BY 1,2,3,4,5
        ON CONFLICT(month,kind,host,operation,mode) DO UPDATE SET
          events=events+excluded.events, successes=successes+excluded.successes,
          server_errors=server_errors+excluded.server_errors, not_found=not_found+excluded.not_found,
          rate_limited=rate_limited+excluded.rate_limited,cache_hits=cache_hits+excluded.cache_hits,
          latency_sum_ms=latency_sum_ms+excluded.latency_sum_ms,
          first_ms=min(first_ms,excluded.first_ms),last_ms=max(last_ms,excluded.last_ms)""", args)


def total(db, table):
    return db.execute("SELECT coalesce(sum(events),0) FROM analytics_monthly WHERE kind=?", (table,)).fetchone()[0]


def archive(path, cutoff):
    with closing(sqlite3.connect(path.as_uri() + "?mode=rw", uri=True, timeout=1)) as db:
        db.execute(SCHEMA)
        db.execute("CREATE TEMP TABLE expired(id INTEGER PRIMARY KEY)")
        for table in TABLES:
            removed = 0
            while True:
                with db:
                    db.execute("BEGIN IMMEDIATE")
                    db.execute("DELETE FROM expired")
                    n = db.execute(f"""INSERT INTO expired SELECT id FROM {table}
                        WHERE occurred_at < ? ORDER BY occurred_at LIMIT 500""", (cutoff,)).rowcount
                    if not n:
                        break
                    before = total(db, table)
                    where = "id IN (SELECT id FROM expired)"
                    rollup(db, table, "main", where, ())
                    if total(db, table) - before != n or db.execute(
                            f"DELETE FROM {table} WHERE {where}").rowcount != n:
                        raise RuntimeError("archive count mismatch")
                removed += n
                time.sleep(.08)
            print(table, "archived", removed, "total", total(db, table))


def compact(path, output, cutoff):
    """Build a new file from a quiescent database. Never replace the source."""
    if output.exists() or path == output:
        raise FileExistsError(output)
    with closing(sqlite3.connect(output, uri=True)) as db:
        db.execute("ATTACH DATABASE ? AS src", (path.as_uri() + "?mode=ro",))
        db.execute("BEGIN")
        schema = db.execute("""SELECT type,name,sql FROM src.sqlite_schema
            WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'
            ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 ELSE 2 END,rowid""").fetchall()
        names = {name for kind,name,_ in schema if kind == "table"}
        if not set(TABLES) <= names or "analytics_monthly" in names:
            raise RuntimeError("expected original analytics database")
        for kind,name,sql in schema:
            db.execute(sql)
            if kind != "table":
                continue
            q = '"' + name.replace('"','""') + '"'
            condition = " WHERE occurred_at >= ?" if name in TABLES else ""
            args = (cutoff,) if condition else ()
            count = db.execute(f"INSERT INTO main.{q} SELECT * FROM src.{q}" + condition, args).rowcount
            expected = db.execute(f"SELECT count(*) FROM src.{q}" + condition, args).fetchone()[0]
            if count != expected:
                raise RuntimeError(name)
        if db.execute("SELECT 1 FROM src.sqlite_schema WHERE name='sqlite_sequence'").fetchone():
            db.execute("DELETE FROM main.sqlite_sequence")
            db.execute("INSERT INTO main.sqlite_sequence SELECT * FROM src.sqlite_sequence")
        for key in ("application_id","user_version"):
            db.execute(f"PRAGMA main.{key}=" + str(db.execute(f"PRAGMA src.{key}").fetchone()[0]))
        db.execute(SCHEMA)
        for table in TABLES:
            rollup(db, table, "src", "occurred_at < ?", (cutoff,))
            original = db.execute(f"SELECT count(*) FROM src.{table}").fetchone()[0]
            retained = db.execute(f"SELECT count(*) FROM main.{table}").fetchone()[0]
            if original != retained + total(db, table):
                raise RuntimeError(table)
            print(table, original, retained, total(db, table), flush=True)
        db.commit()
        if db.execute("PRAGMA main.quick_check").fetchall() != [('ok',)]:
            raise RuntimeError("quick_check failed")
        if db.execute("PRAGMA main.foreign_key_check").fetchone():
            raise RuntimeError("foreign key check failed")
        print(len(names), "tables verified", flush=True)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database", type=Path)
    parser.add_argument("--compact-to", type=Path)
    options = parser.parse_args()
    source = options.database.resolve(strict=True)
    threshold = int(time.time()*1000) - 14*DAY
    if options.compact_to:
        compact(source, options.compact_to.resolve(), threshold)
    else:
        archive(source, threshold)
