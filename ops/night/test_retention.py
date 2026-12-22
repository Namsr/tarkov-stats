import importlib.util
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("retention", Path(__file__).with_name("archive-admin-analytics.py"))
retention = importlib.util.module_from_spec(spec)
spec.loader.exec_module(retention)


class Retention(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / "analytics.db"
        self.db = sqlite3.connect(self.path)
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE request_events(id INTEGER PRIMARY KEY, occurred_at, host, operation, mode,
                outcome, status, cache, latency_ms);
            CREATE TABLE page_views(id INTEGER PRIMARY KEY, occurred_at, host);
            INSERT INTO request_events VALUES(1,0,'example','profile','pve','success',200,'hit',45);
            INSERT INTO request_events VALUES(2,1,'example','profile','pve','error',500,NULL,80);
            INSERT INTO request_events VALUES(3,2,'example','profile','pve','success',200,NULL,10);
            INSERT INTO page_views VALUES(1,0,'example'),(2,2,'example');
        """)

    def test_repeat_and_exact_cutoff(self):
        for _ in range(2):
            retention.archive(self.path, 2)
        self.assertEqual(self.db.execute("SELECT id FROM request_events").fetchall(), [(3,)])
        self.assertEqual(self.db.execute("SELECT id FROM page_views").fetchall(), [(2,)])
        self.assertEqual(retention.total(self.db, "page_views"), 1)
        self.assertEqual(self.db.execute(
            "SELECT events,successes,server_errors,cache_hits,latency_sum_ms "
            "FROM analytics_monthly WHERE kind='request_events'").fetchall(), [(2, 1, 1, 1, 125)])

    def test_failed_rollup_cannot_delete_details(self):
        with patch.object(retention, "rollup"), self.assertRaises(RuntimeError):
            retention.archive(self.path, 2)
        self.assertEqual(self.db.execute("SELECT count(*) FROM request_events").fetchone(), (3,))
        self.assertEqual(retention.total(self.db, "request_events"), 0)
