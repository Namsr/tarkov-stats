"""Bounded shared-disk pilot. Run as the app service user only."""
import argparse
import fcntl
import importlib.util
import json
import os
from pathlib import Path
import time

spec = importlib.util.spec_from_file_location("storage", Path(__file__).with_name("storage.py"))
ops = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ops)
ROOT = Path("/srv/tarkov-app")
MAX = 512 * ops.MIB


def run(action, ack=None, root=ROOT):
    live, work, vault = (root / name for name in ("live", "stage", "pending"))
    for d in (live, work, vault):
        ops.private(d)
    receipt = live / "pc-verified"
    with (work / "pilot.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        copies = list(vault.glob("app-*"))
        ops.require(len(copies) <= 1, "unexpected_copies")
        lineage=ops.store_id(live/"raids.db")
        if action == "backup":
            if copies:
                ops.require(ops.manifest(copies[0])["store_id"]==lineage,"store_lineage")
                return copies[0].name
            # Reserve for SQLite sorts, uncompressed snapshot and staged gzip.
            reserve=max(ops.RESERVE,int(os.environ.get("APP_TELEMETRY_RESERVE_BYTES",ops.RESERVE)))
            ops.enough(root, reserve + 4 * MAX)
            ops.BACKUP_RESERVE = reserve
            return ops.backup(live / "raids.db", work, vault).name
        ops.require(len(copies) == 1, "no_pending_snapshot")
        folder = copies[0]
        meta = ops.manifest(folder)
        ops.require(meta["store_id"]==lineage,"store_lineage")
        if action == "manifest":
            return json.dumps({"name": folder.name, "manifest": meta})
        ops.require(action == "ack" and ack == ops.digest(folder / "manifest.json"),
                    "wrong_receipt")
        ops.require(ops.digest(folder / "snapshot.db.gz") == meta["archive_sha256"], "bad_transfer")
        # Date the receipt by snapshot time, never extend the window with an old copy.
        stamp = meta["started"]
        ops.require(0 <= time.time()-stamp, "future_snapshot")
        tmp = work / "receipt.tmp"
        ops.atomic(tmp, json.dumps(meta,sort_keys=True))
        os.utime(tmp, (stamp, stamp))
        os.replace(tmp, receipt)
        ops.sync_dir(live)
        # Release only this verified transit copy, never the live DB or PC history.
        (folder / "snapshot.db.gz").unlink()
        (folder / "manifest.json").unlink()
        folder.rmdir()
        ops.sync_dir(vault)
        return "verified " + ack


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["backup","ack","manifest"])
    parser.add_argument("--digest")
    args = parser.parse_args()
    try:
        print(run(args.action, args.digest))
    except Exception as error:
        print(str(error) if isinstance(error,ops.Invalid) else type(error).__name__)
        raise SystemExit(1)
