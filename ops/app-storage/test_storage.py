"""Synthetic, disposable databases only. Run with python -I -B."""
import importlib.util
import json
from pathlib import Path
import sqlite3
import tempfile
import time
import unittest
import zlib
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("storage", Path(__file__).with_name("storage.py"))
ops = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ops)


class StorageTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name).resolve()
        self.work, self.vault, self.live = [base / d for d in ("work","vault","live")]
        for d in (self.work,self.vault,self.live):
            d.mkdir(mode=0o700)
        self.file = self.live/"app.db"
        schema = (Path(__file__).resolve().parents[2]/"rust/backend/src/app_telemetry.rs").read_text(
            encoding="utf8").split('const SCHEMA: &str = "',1)[1].split('";',1)[0]
        self.db = sqlite3.connect(self.file)
        self.addCleanup(self.db.close)
        self.db.executescript(schema)
        self.db.executescript(f"""PRAGMA application_id={ops.APP_ID};
          PRAGMA user_version=1; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
          INSERT INTO installations VALUES(zeroblob(16),zeroblob(32),1);
          INSERT INTO raids VALUES(zeroblob(16),zeroblob(32),1,1,1,1,'',1,1,0,2,1,zeroblob(32),X'00');
          INSERT INTO counts VALUES(zeroblob(16),1,1,1,'',1,1,1,0,2,1);
          INSERT INTO daily_facts VALUES(1,1,1,zeroblob(16),zeroblob(32),'',1,0,1,100,2,40,2,3,2,0,0,X'');""")

        stats=[2,3,2,40,None,None,100]+[None]*9+[[],[],2]
        data=[1,86400000,None,None,0,0,1,1,None,None,stats,False]
        self.db.execute("UPDATE raids SET data=?",[zlib.compress(json.dumps(data).encode())])
        self.db.commit()

    def test_bad_projection(self):
        self.db.execute("UPDATE daily_facts SET xp=0")
        self.db.commit()
        with self.assertRaisesRegex(ops.Invalid,"daily_facts_mismatch"):
            self.snapshot()
        self.assertFalse(list(self.vault.iterdir()))

    def snapshot(self):
        return ops.backup(self.file,self.work,self.vault)

    def test_wal_restore_and_no_overwrite(self):
        self.assertGreater(Path(str(self.file)+"-wal").stat().st_size,0)
        self.db.execute("INSERT INTO installations VALUES(randomblob(16),randomblob(32),0)")
        folder = self.snapshot()
        self.db.rollback()
        target = self.work/"new.db"
        self.assertEqual(ops.restore(folder,target)["installations"],1)
        with ops.database(target) as copy:
            self.assertEqual(copy.execute("SELECT revoked FROM installations").fetchone()[0],1)
        for file in (target,self.file):
            with self.assertRaisesRegex(ops.Invalid,"target_exists"):
                ops.restore(folder,file)
        fresh = self.work/"next.db"
        Path(str(fresh)+"-wal").touch()
        with self.assertRaisesRegex(ops.Invalid,"target_exists"):
            ops.restore(folder,fresh)

    def test_damaged_archive_never_published(self):
        folder = self.snapshot()
        archive = folder/"snapshot.db.gz"
        archive.write_bytes(b"X"+archive.read_bytes()[1:])
        target = self.work/"bad.db"
        with self.assertRaisesRegex(ops.Invalid,"checksum"):
            ops.restore(folder,target)
        self.assertFalse(target.exists())

    def test_bad_rollup_and_space_preserve_previous(self):
        good=self.snapshot()
        with patch.object(ops,"enough",side_effect=ops.Invalid("insufficient_space")):
            with self.assertRaisesRegex(ops.Invalid,"insufficient_space"):
                self.snapshot()
        self.db.execute("UPDATE global_daily SET survived=3")
        self.db.commit()
        with self.assertRaisesRegex(ops.Invalid,"global_daily_mismatch"):
            self.snapshot()
        self.assertEqual(list(self.vault.iterdir()),[good])

    def test_unknown_database_and_missing_database(self):
        for path in (self.work/"missing", self.file):
            if path==self.file:
                self.db.execute("PRAGMA application_id=123")
            with self.assertRaises(ops.Invalid):
                ops.verify(path)
        self.assertFalse((self.work/"missing").exists())

    def test_pc_receipt(self):
        with patch.dict(ops.os.environ,APP_TELEMETRY_SHARED_DISK="1"):
            folder=self.snapshot()
            self.assertIn("backup_unavailable",ops.health(self.file,self.vault,self.work,False)[1])
            (self.live/"pc-verified").write_bytes((folder/"manifest.json").read_bytes())
            m,alerts=ops.health(self.file,self.vault,self.work,False)
            self.assertEqual(alerts,[])
            self.assertEqual(m["pending_uploads"],1)
            self.assertEqual(m["db_limit_bytes"],512*ops.MIB)

    def test_monitoring(self):
        def read():
            return ops.health(self.file,self.vault,self.work)
        self.assertIn("backup_unavailable",read()[1])
        folder=self.snapshot()
        self.assertIn("runtime_unavailable",read()[1])
        runtime=self.live/"app-runtime.json"
        sample=dict(at=int(time.time()),requests=10,errors_4xx=0,errors_5xx=0,limited=0,
                    slow=0,peak_inflight=3,total_ms=100)
        runtime.write_text(json.dumps(sample))
        self.assertEqual(read()[1],[])
        sample.update(errors_5xx=1,slow=2,at=0)
        runtime.write_text(json.dumps(sample))
        meta=ops.manifest(folder)
        meta["started"]-=31*3600
        (folder/"manifest.json").write_text(json.dumps(meta))
        with patch.dict(ops.os.environ,APP_TELEMETRY_RESERVE_BYTES=str(2**60)):
            self.assertEqual(set(read()[1]),{"runtime_stale","backup_stale","http_5xx",
                                             "latency_or_queue","reserve_reached"})


if __name__=="__main__":
    unittest.main()
