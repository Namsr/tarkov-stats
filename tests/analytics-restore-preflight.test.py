"""Synthetic CLI proof. Command: NODE=node python3 tests/analytics-restore-preflight.test.py."""

from contextlib import closing
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
CHECK = ROOT / "scripts/check-analytics-restore.py"
FIXTURE = """
import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { createAnalyticsStore } from "./lib/admin/analytics-db.ts";

const [source, restored, legacy] = process.argv.slice(1);
const db = new DatabaseSync(source);
if (legacy === "legacy") {
  db.exec(`CREATE TABLE auth_activity_daily (
    day TEXT NOT NULL, subject_hash TEXT NOT NULL,
    sign_ins INTEGER NOT NULL, activities INTEGER NOT NULL, last_at INTEGER NOT NULL,
    PRIMARY KEY (day, subject_hash)
  ); INSERT INTO auth_activity_daily VALUES ('2026-11-01', 'synthetic-user', 1, 0, 0);`);
}
const store = createAnalyticsStore(db);
const earlier = Date.UTC(2026, 9, 1);
const later = earlier + 86400000;
store.recordAuth("synthetic-user", "activity", later);
store.recordAuth("synthetic-user", "sign_in", earlier);
assert.equal(db.prepare("SELECT first_day FROM auth_users").get().first_day, "2026-10-01");

const page = db.prepare("INSERT INTO page_views (occurred_at, path, visitor_id) VALUES (?, '/', ?)");
page.run(later, "synthetic-visitor");
page.run(earlier + 5, "synthetic-visitor");
page.run(earlier, "synthetic-visitor");
assert.equal(db.prepare("SELECT first_at FROM audience_visitors").get().first_at, earlier);
db.exec("UPDATE audience_visitors SET first_at=NULL");
page.run(earlier + 1, "synthetic-visitor");
assert.equal(db.prepare("SELECT first_at FROM audience_visitors").get().first_at, null);

db.prepare("VACUUM INTO ?").run(restored);
db.close();
"""


class RestorePreflight(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory(prefix="analytics-restore-check-")
        cls.addClassCleanup(cls.tmp.cleanup)
        cls.root = Path(cls.tmp.name)
        for layout in ("current", "legacy"):
            subprocess.run(
                [os.environ.get("NODE", "node"), "--experimental-strip-types", "--experimental-sqlite",
                 "--input-type=module", "-e", FIXTURE, str(cls.root / f"{layout}-source.db"),
                 str(cls.root / f"{layout}-restore.db"), layout],
                cwd=ROOT, check=True, timeout=15,
            )

    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir=self.root)
        self.addCleanup(tmp.cleanup)
        self.stage = Path(tmp.name)
        self.file = self.stage / "private fixture #?.db"
        shutil.copyfile(self.root / "current-restore.db", self.file)

    def snapshot(self):
        return {
            p.name: os.readlink(p) if p.is_symlink() else p.read_bytes()
            for p in self.stage.iterdir() if p.is_symlink() or p.is_file()
        }

    def check(self, status, reason, path=None):
        before = self.snapshot()
        result = subprocess.run(
            [sys.executable, str(CHECK), str(self.file if path is None else path)],
            cwd=self.stage, capture_output=True, text=True, timeout=5,
        )
        self.assertEqual(result.returncode, status, (result.stdout, result.stderr))
        self.assertIn(reason, result.stdout if status == 0 else result.stderr)
        if status != 0:
            self.assertEqual(result.stdout, "")
        self.assertNotIn("private fixture", result.stdout + result.stderr)
        self.assertNotIn("synthetic-", result.stdout + result.stderr)
        self.assertEqual(self.snapshot(), before)

    def test_current_and_legacy_restored_copies(self):
        self.check(0, "metadata: ready", self.file.name)
        shutil.copyfile(self.root / "legacy-restore.db", self.file)
        self.check(0, "metadata: ready")

    def test_incomplete_or_malformed_schema(self):
        for sql, reason in (
            ("DROP TRIGGER track_first_auth_day", "trigger definitions"),
            ("DROP TRIGGER track_first_visit_day; CREATE TRIGGER track_first_visit_day "
             "AFTER INSERT ON page_views BEGIN SELECT 1; END", "trigger definitions"),
            ("CREATE TRIGGER unexpected AFTER INSERT ON PaGe_ViEwS BEGIN SELECT 1; END", "trigger definitions"),
            ("DELETE FROM analytics_meta WHERE key='audience_first_time_v1'", "schema marker"),
            ("UPDATE analytics_meta SET value='01' WHERE key='audience_first_seen_v1'", "schema marker"),
            ("UPDATE analytics_meta SET value=x'31' WHERE key='audience_first_seen_v1'", "schema marker"),
            ("ALTER TABLE auth_activity_daily ADD COLUMN last_at INTEGER", "auth_activity_daily"),
            ("DROP TRIGGER track_first_visit_day; ALTER TABLE audience_visitors DROP COLUMN first_at", "audience_visitors"),
            ("ALTER TABLE page_views RENAME TO archived_page_views;"
             "CREATE TABLE page_views (id INTEGER, occurred_at INTEGER NOT NULL, host TEXT,"
             " path TEXT NOT NULL, visitor_id TEXT NOT NULL, referrer_host TEXT)", "page_views"),
            ("CREATE UNIQUE INDEX wrong_uniqueness ON page_views(visitor_id) WHERE path='/compare'", "unique index"),
        ):
            with self.subTest(sql=sql):
                shutil.copyfile(self.root / "current-restore.db", self.file)
                with closing(sqlite3.connect(self.file)) as db:
                    db.executescript(sql)
                self.check(1, reason)
        self.file.unlink()
        self.check(1, "read failed")
        with closing(sqlite3.connect(self.file)) as db:
            db.execute("CREATE TABLE request_events(id INTEGER PRIMARY KEY)")
        self.check(1, "analytics_meta")

    def test_bare_and_detached_wal_preserve_all_bytes(self):
        with closing(sqlite3.connect(self.file)) as db:
            self.assertEqual(db.execute("PRAGMA journal_mode=WAL").fetchone(), ("wal",))
        self.assertFalse(Path(str(self.file) + "-shm").exists())
        self.check(1, "rollback-journal SQLite header")
        source = self.stage / "wal-source.db"
        shutil.copyfile(self.file, source)
        with closing(sqlite3.connect(source)) as db:
            db.executescript("PRAGMA wal_autocheckpoint=0; CREATE TABLE write_only_in_wal(id INTEGER);")
            shutil.copyfile(source, self.file)
            shutil.copyfile(Path(str(source) + "-wal"), Path(str(self.file) + "-wal"))
        self.check(1, "sidecar present")

    def test_aliases_and_sidecar_paths_are_not_opened(self):
        hard = self.stage / "hard.db"
        os.link(self.file, hard)
        self.check(1, "single-link", hard)
        self.check(1, "single-link")
        hard.unlink()
        link = self.stage / "link.db"
        link.symlink_to(self.file)
        self.check(1, "not a symlink", link)
        parent = self.stage / "symlink-dir"
        parent.symlink_to(self.stage, target_is_directory=True)
        self.check(1, "not a symlink", parent / self.file.name)
        for suffix in ("-wal", "-shm", "-journal"):
            with self.subTest(suffix=suffix):
                sidecar = Path(str(self.file) + suffix)
                sidecar.symlink_to(self.stage / "missing")
                self.check(1, "sidecar present")
                sidecar.unlink()
                named = self.stage / ("named.db" + suffix.upper())
                shutil.copyfile(self.file, named)
                self.check(1, "not a symlink or sidecar", named)


if __name__ == "__main__":
    unittest.main(verbosity=2)
