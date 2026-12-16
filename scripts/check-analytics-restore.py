#!/usr/bin/env python3
"""Check private, checkpointed admin analytics restore metadata without changes."""

from contextlib import closing
import os
from pathlib import Path
import re
import sqlite3
import stat
import sys


# Current lib/admin/analytics-db.ts contract, including the auth table rebuilt
# by removeExactAuthTimestamps and the final visitor trigger/nullable first_at.
TABLE_DDL = {
    "analytics_meta": "CREATE TABLE analytics_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
    "auth_activity_daily": """
        CREATE TABLE auth_activity_daily (
          day TEXT NOT NULL, subject_hash TEXT NOT NULL,
          sign_ins INTEGER NOT NULL DEFAULT 0, activities INTEGER NOT NULL DEFAULT 0,
          PRIMARY KEY (day, subject_hash))
    """,
    "page_views": """
        CREATE TABLE page_views (
          id INTEGER PRIMARY KEY, occurred_at INTEGER NOT NULL, host TEXT,
          path TEXT NOT NULL, visitor_id TEXT NOT NULL, referrer_host TEXT)
    """,
    "auth_users": "CREATE TABLE auth_users (subject_hash TEXT PRIMARY KEY, first_day TEXT NOT NULL)",
    "audience_visitors": """
        CREATE TABLE audience_visitors (
          visitor_id TEXT NOT NULL, host TEXT NOT NULL, first_day TEXT NOT NULL,
          first_at INTEGER, PRIMARY KEY (visitor_id, host))
    """,
}
TRIGGER_DDL = {
    "track_first_auth_day": ("auth_activity_daily", """
        CREATE TRIGGER track_first_auth_day AFTER INSERT ON auth_activity_daily BEGIN
          INSERT INTO auth_users (subject_hash, first_day) VALUES (NEW.subject_hash, NEW.day)
          ON CONFLICT(subject_hash) DO UPDATE SET first_day = MIN(first_day, excluded.first_day);
        END
    """),
    "track_first_visit_day": ("page_views", """
        CREATE TRIGGER track_first_visit_day AFTER INSERT ON page_views BEGIN
          INSERT INTO audience_visitors (visitor_id, host, first_day, first_at)
          VALUES (NEW.visitor_id, COALESCE(NEW.host, ''),
            strftime('%Y-%m-%d', NEW.occurred_at / 1000.0, 'unixepoch'), NEW.occurred_at)
          ON CONFLICT(visitor_id, host) DO UPDATE SET
            first_at = CASE
              WHEN excluded.first_day < first_day THEN excluded.first_at
              WHEN excluded.first_day = first_day AND first_at IS NOT NULL THEN MIN(first_at, excluded.first_at)
              ELSE first_at END,
            first_day = MIN(first_day, excluded.first_day);
        END
    """),
}
MARKERS = ("audience_first_seen_v1", "audience_first_time_v1")
SIDECARS = ("-wal", "-shm", "-journal")
TOKEN = re.compile(r"""'(?:[^']|'')*'|"(?:[^"]|"")*"|[A-Za-z_][A-Za-z_0-9]*|[0-9]+(?:\.[0-9]+)?|\S""")


class Refused(Exception):
    pass


def ddl_tokens(sql, renamed_table=None):
    # Ignore whitespace and unquoted keyword/name case, never literal contents.
    if not isinstance(sql, str):
        return []
    tokens = [word if word.startswith(("'", '"')) else word.lower() for word in TOKEN.findall(sql)]
    if tokens[-1:] == [";"]:
        tokens.pop()
    if renamed_table and tokens[:3] == ["create", "table", f'"{renamed_table}"']:
        tokens[2] = renamed_table  # SQLite quotes the renamed legacy auth table.
    return tokens


def missing_sidecars(path):
    for suffix in SIDECARS:
        try:
            Path(str(path) + suffix).lstat()
        except FileNotFoundError:
            continue
        raise Refused("SQLite sidecar present")


def guarded_path(raw):
    if not hasattr(os, "O_NOFOLLOW") or os.name != "posix":
        raise Refused("POSIX file guards required")
    path = Path(raw).absolute()
    if ".." in path.parts or path.name.lower().endswith(SIDECARS) or path.resolve(strict=True) != path:
        raise Refused("expected a direct database path, not a symlink or sidecar")
    missing_sidecars(path)
    # mode=ro can still create coordination files for a WAL database. Read the
    # format's read/write versions before opening SQLite, including bare WAL mode.
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb", buffering=0) as raw_file:
        info = os.fstat(raw_file.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise Refused("expected a single-link regular file")
        header = raw_file.read(20)
        if header[:16] != b"SQLite format 3\x00" or header[18:20] != b"\x01\x01":
            raise Refused("expected a rollback-journal SQLite header")
    return path


def check(path):
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=0.1)) as db:
        db.execute("PRAGMA query_only=ON")
        db.execute("PRAGMA trusted_schema=OFF")
        if db.execute("PRAGMA main.journal_mode").fetchone() != ("delete",):
            raise Refused("expected DELETE journal mode")
        for name, definition in TABLE_DDL.items():
            row = db.execute("SELECT sql FROM main.sqlite_schema WHERE type='table' AND name=?", (name,)).fetchone()
            if not row or ddl_tokens(row[0], name) != ddl_tokens(definition):
                raise Refused("unexpected table definition: " + name)
            # Legacy secondary indexes aren't needed for this structural check,
            # but additional uniqueness could reject the expected writes.
            if any(row[2] and row[3] != "pk" for row in db.execute(f"PRAGMA main.index_list({name})")):
                raise Refused("unexpected unique index: " + name)
        names = ",".join("?" for _ in TABLE_DDL)
        triggers = {
            name: (table, ddl_tokens(sql))
            for name, table, sql in db.execute(
                f"SELECT name, tbl_name, sql FROM main.sqlite_schema "
                f"WHERE type='trigger' AND tbl_name COLLATE NOCASE IN ({names})", tuple(TABLE_DDL)
            )
        }
        if triggers != {name: (table, ddl_tokens(sql)) for name, (table, sql) in TRIGGER_DDL.items()}:
            raise Refused("unexpected audience trigger definitions")
        for marker in MARKERS:
            if db.execute(
                "SELECT EXISTS(SELECT 1 FROM main.analytics_meta WHERE key=? AND typeof(value)='text' AND value='1')",
                (marker,),
            ).fetchone() != (1,):
                raise Refused("missing or incompatible schema marker: " + marker)
    missing_sidecars(path)


def main():
    if len(sys.argv) != 2 or sys.argv[1].startswith("-"):
        print("usage: python3 scripts/check-analytics-restore.py /path/to/private-restored-admin-analytics.db", file=sys.stderr)
        return 2
    try:
        check(guarded_path(sys.argv[1]))
    except Refused as error:
        print(f"analytics restore metadata: refused ({error})", file=sys.stderr)
        return 1
    except (OSError, RuntimeError, ValueError, sqlite3.Error):
        # No filenames, SQL text, identities, values, or raw exception output.
        print("analytics restore metadata: refused (file or SQLite read failed)", file=sys.stderr)
        return 1
    print("analytics restore metadata: ready")
    return 0


if __name__ == "__main__":
    sys.exit(main())
