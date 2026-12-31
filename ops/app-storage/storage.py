"""Private, separately scheduled APP storage. No network client or live restore."""
import argparse
import contextlib
import gzip
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import sys
import tempfile
import time
import uuid
import zlib

APP_ID = 0x54415032
DRILL_ID = 0x54415044
MIB = 1024**2
GIB = 1024**3
RESERVE = 5 * GIB
BACKUP_RESERVE = GIB
MAX_AGE = 30 * 3600
TABLES = {"store_identity", "installations", "raids", "daily_facts", "counts", "global_daily",
          "scope_counts", "received_daily", "received_global", "registration_daily"}


class Invalid(Exception):
    pass


def require(ok, code):
    if not ok:
        raise Invalid(code)


def private(folder):
    require(folder.is_absolute() and folder.resolve(strict=True) == folder and folder.is_dir(),
            "private_directory_required")
    if os.name == "posix":
        require(not folder.stat().st_mode & 0o077 and folder.stat().st_uid == os.geteuid(),
                "directory_permissions")


def enough(folder, size):
    require(shutil.disk_usage(folder).free >= size, "insufficient_space")


def sync_dir(folder):
    if os.name == "posix":
        fd = os.open(folder, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def atomic(path, text):
    fd, tmp = tempfile.mkstemp(dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf8", newline="\n") as out:
            out.write(text)
            out.flush()
            os.fsync(out.fileno())
        os.replace(tmp, path)
        sync_dir(path.parent)
    finally:
        Path(tmp).unlink(missing_ok=True)


@contextlib.contextmanager
def database(path):
    require(path.is_file() and not path.is_symlink(), "database_missing")
    with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=5)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        require(db.execute("PRAGMA application_id").fetchone()[0] == APP_ID and
                db.execute("PRAGMA user_version").fetchone()[0] == 2, "wrong_database")
        require(TABLES <= {r[0] for r in db.execute("SELECT name FROM sqlite_schema WHERE type='table'")},
                "wrong_schema")
        identity(db)
        yield db


def identity(db):
    row = db.execute("SELECT id FROM store_identity WHERE slot=1").fetchone()
    require(row is not None and isinstance(row[0],bytes) and len(row[0])==16,"store_identity")
    return row[0].hex()


def store_id(path):
    with database(path) as db:
        return identity(db)


def check_facts(db):
    # Archive 1 ordinals are append-only. Check individual facts as well as rollups.
    actual = 0
    for row in db.execute("""SELECT r.data,r.day,r.known_outcome,r.survived,r.killed,r.kills,
             r.known_kills,f.role,f.party,f.outcome,f.xp,f.level,f.damage,f.kills,f.shots,
             f.hits,f.heads,f.zones,f.weapons
             FROM raids r LEFT JOIN daily_facts f USING(install,id,day,mode,map,cycle)"""):
        decoder = zlib.decompressobj()
        raw = decoder.decompress(row[0], 512*1024+1)
        require(len(raw)<=512*1024 and decoder.eof and not decoder.unused_data, "bad_archive")
        data = json.loads(raw)
        require(data[0]==1 and len(data) in (11,12,13) and data[7] in (None,1,2), "archive_version")
        st = data[10]
        if st is None:
            st = [None]*17 + [[]]
        require(len(st) in (18,19,20,23), "stats_version")
        role = data[7]
        outcome = None if data[6] in (None,6) else data[6]
        expect = (data[1]//86400000, outcome is not None, outcome==1, outcome==2,
                  st[0] or 0, st[0] is not None)
        require(row[1:7]==expect and row[7]==role, "raid_mismatch")
        if role is None:
            continue
        actual += 1
        hits = [d[3] for d in st[17] if d[3] is not None]
        heads = sum(h in (1,3,6,9,10,11,12,13,14) for h in hits)
        weapons = b"".join(d[1].to_bytes(2,"little") for d in st[17] if d[1] is not None)
        require(row[8:]==(data[11] if len(data)>11 else None, outcome, st[6],
                           st[18] if len(st)>18 else None, st[3],st[0],st[1],st[2],
                           heads,len(hits),weapons), "daily_facts_mismatch")
    require(db.execute("SELECT count(*) FROM daily_facts").fetchone()[0]==actual, "orphan_fact")


def verify(path):
    with database(path) as db:
        db.execute("BEGIN")
        require(db.execute("PRAGMA quick_check").fetchall() == [("ok",)], "integrity")
        require(db.execute("PRAGMA foreign_key_check").fetchone() is None, "foreign_keys")
        # Compare both directions, including zeros and groups missed by a trigger.
        for table, keys, source, count in [
            ("counts", "install,day,map,mode,cycle", "raids", "count(*)"),
            ("scope_counts", "install,mode,map,cycle", "counts", "sum(raids)"),
            ("global_daily", "day,mode,map,cycle", "counts", "sum(raids)"),
        ]:
            fields = "known_outcome,survived,killed,kills,known_kills"
            sums = ",".join("sum(" + f + ")" for f in fields.split(","))
            expected = f"SELECT {keys},{count},{sums} FROM {source} GROUP BY {keys}"
            actual = f"SELECT {keys},raids,{fields} FROM {table}"
            for a, b in ((expected, actual), (actual, expected)):
                require(db.execute(f"{a} EXCEPT {b} LIMIT 1").fetchone() is None, table + "_mismatch")
        check_facts(db)
        # Explicitly withdrawn contributions must never be present in a
        # published archive. Status 1 is only a credential block (retains facts).
        require(db.execute("SELECT 1 FROM installations WHERE revoked NOT IN (0,1,2) LIMIT 1").fetchone() is None,
                "withdrawal_status")
        for table in ("raids", "counts", "scope_counts", "received_daily", "daily_facts"):
            require(db.execute(f"SELECT 1 FROM {table} AS t JOIN installations AS i ON i.id=t.install WHERE i.revoked=2 LIMIT 1").fetchone() is None,
                    "withdrawn_contribution")
        return {name: db.execute(f"SELECT count(*) FROM {name}").fetchone()[0]
                for name in ("installations", "raids", "daily_facts")}


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(MIB), b""):
            h.update(chunk)
    return h.hexdigest()


def valid_manifest(meta):
    keys={"format","store_id","started","verified","bytes","sha256","archive_bytes","archive_sha256","totals"}
    require(type(meta) is dict and set(meta)==keys,"invalid_manifest")
    for key in ("started","verified","bytes","archive_bytes"):
        require(type(meta[key]) is int and meta[key]>0,"invalid_manifest")
    for key,size in (("store_id",32),("sha256",64),("archive_sha256",64)):
        value=meta[key]
        require(isinstance(value,str) and len(value)==size and all(c in "0123456789abcdef" for c in value),"invalid_manifest")
    counts=meta["totals"]
    require(type(counts) is dict and set(counts)=={"installations","raids","daily_facts"} and
            all(type(v) is int and v>=0 for v in counts.values()) and counts["daily_facts"]<=counts["raids"] and
            (not counts["raids"] or counts["installations"]>0),"invalid_manifest")
    require(meta["format"]==2 and meta["started"]<=meta["verified"]<=int(time.time()),"invalid_manifest")
    return meta


def manifest(folder):
    p = folder / "manifest.json"
    data = folder / "snapshot.db.gz"
    require(folder.is_dir() and not folder.is_symlink() and p.is_file() and not p.is_symlink()
            and p.stat().st_size <= 4096 and data.is_file() and not data.is_symlink(), "incomplete")
    meta = valid_manifest(json.loads(p.read_bytes()))
    require(meta["archive_bytes"] == data.stat().st_size, "invalid_manifest")
    return meta


def unpack(folder, path, meta):
    data = folder / "snapshot.db.gz"
    require(digest(data) == meta["archive_sha256"], "archive_checksum")
    enough(path.parent, meta["bytes"] + BACKUP_RESERVE)
    size = 0
    with gzip.open(data, "rb") as src, path.open("xb") as out:
        for chunk in iter(lambda: src.read(MIB), b""):
            size += len(chunk)
            require(size <= meta["bytes"], "oversize")
            out.write(chunk)
        out.flush()
        os.fsync(out.fileno())
    require(size == meta["bytes"] and digest(path) == meta["sha256"], "snapshot_checksum")
    totals = verify(path)
    require(store_id(path)==meta["store_id"],"store_lineage")
    require(totals == meta["totals"], "count_mismatch")
    return totals


def backup(dbfile, work, vault):
    private(dbfile.parent)
    private(work)
    private(vault)
    dirs = (work, vault, dbfile.parent)
    require(len(set(dirs)) == 3 and not any(a in b.parents for a in dirs for b in dirs),
            "directories_overlap")
    started = int(time.time())
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        snapshot = Path(tmp) / "snapshot.db"
        with database(dbfile) as src:
            page = src.execute("PRAGMA page_size").fetchone()[0]
            need = page * src.execute("PRAGMA page_count").fetchone()[0]
            enough(work, 3*need + BACKUP_RESERVE)
            enough(vault, need + need // 50 + BACKUP_RESERVE)
            def progress(status, left, total):
                enough(work, left * page + BACKUP_RESERVE)
                if time.time() - started > 7200:
                    raise Invalid("snapshot_timeout")
            with contextlib.closing(sqlite3.connect(snapshot)) as dst:
                src.backup(dst, pages=1024, progress=progress, sleep=0.1)
                require(dst.execute("PRAGMA journal_mode=DELETE").fetchone()[0]=="delete", "wal")
                # Online backup copies free pages. Rebuild only the private
                # staged copy so new archives don't carry previously freed pages.
                enough(work, 2*snapshot.stat().st_size + BACKUP_RESERVE)
                dst.execute("PRAGMA secure_delete=ON")
                dst.execute("VACUUM")
        totals = verify(snapshot)
        lineage = store_id(snapshot)
        name = time.strftime("app-%Y%m%dT%H%M%SZ-", time.gmtime(started)) + uuid.uuid4().hex
        final = vault / name
        stage = vault / ("." + name)
        stage.mkdir(mode=0o700)
        try:
            data = stage / "snapshot.db.gz"
            with snapshot.open("rb") as src, data.open("xb") as out:
                with gzip.GzipFile(fileobj=out, mode="wb", compresslevel=1) as gz:
                    for chunk in iter(lambda: src.read(MIB), b""):
                        if src.tell() % (64*MIB) == 0:
                            enough(vault, BACKUP_RESERVE+64*MIB)
                        gz.write(chunk)
                out.flush()
                os.fsync(out.fileno())
            meta = dict(format=2, store_id=lineage, started=started, bytes=snapshot.stat().st_size, sha256=digest(snapshot),
                        archive_bytes=data.stat().st_size, archive_sha256=digest(data), totals=totals)
            snapshot.unlink()
            unpack(stage, snapshot, meta)
            meta["verified"] = int(time.time())
            atomic(stage / "manifest.json", json.dumps(meta, sort_keys=True))
            require(not final.exists(), "collision")
            stage.rename(final)
            sync_dir(vault)
            return final
        finally:
            if stage.is_dir():
                shutil.rmtree(stage)


def reconcile_withdrawals(path, authority):
    # Operator supplies a verified, quiescent authoritative database covering ALL
    # confirmed withdrawals and blocks after the selected snapshot. The restored
    # target is temporary and inaccessible to the server until this succeeds.
    require(path.resolve(strict=True) != authority.resolve(strict=True), "same_database")
    private(authority.parent)
    verify(authority)
    with database(authority) as source, contextlib.closing(sqlite3.connect(path)) as target:
        source.execute("BEGIN")
        require(identity(source)==identity(target),"store_lineage")
        target.execute("PRAGMA foreign_keys=ON")
        target.execute("PRAGMA secure_delete=ON")
        with target:
            for ident, hashed, status in source.execute(
                    "SELECT id,hash,revoked FROM installations WHERE revoked IN (1,2)"):
                require(isinstance(ident,bytes) and len(ident)==16 and isinstance(hashed,bytes) and len(hashed)==32,
                        "withdrawal_identity")
                current = target.execute("SELECT hash,revoked FROM installations WHERE id=?",(ident,)).fetchone()
                if current is None:
                    target.execute("INSERT INTO installations VALUES(?,?,?)",(ident,hashed,status))
                else:
                    require(current[0]==hashed, "withdrawal_identity_conflict")
                    status=max(status,current[1])
                    if status==2:
                        target.execute("DELETE FROM daily_facts WHERE (day,mode,map,install,id) IN (SELECT day,mode,map,install,id FROM raids WHERE install=?)",(ident,))
                        target.execute("DELETE FROM counts WHERE install=?",(ident,))
                        target.execute("DELETE FROM raids WHERE install=?",(ident,))
                        target.execute("DELETE FROM received_daily WHERE install=?",(ident,))
                    target.execute("UPDATE installations SET revoked=? WHERE id=?",(status,ident))
        enough(path.parent,2*path.stat().st_size+BACKUP_RESERVE)
        target.execute("VACUUM")
    return verify(path)


def restore(folder, target, *, drill=False, withdrawals_from=None):
    # No ambiguous default: verify a copy that cannot be served, OR recover with
    # the explicit authoritative withdrawal source. Do not mix the two modes.
    require(drill != (withdrawals_from is not None), "choose_drill_or_recovery")
    private(target.parent)
    meta = manifest(folder)
    for suffix in ("", "-wal", "-shm", "-journal"):
        require(not os.path.lexists(str(target)+suffix), "target_exists")
    with tempfile.TemporaryDirectory(dir=target.parent) as tmp:
        path = Path(tmp) / "restore.db"
        totals = unpack(folder, path, meta)
        if drill:
            # Exact archive SHA and totals were already verified by unpack.
            # Mark this copy deliberately incompatible with any live receiver.
            with contextlib.closing(sqlite3.connect(path)) as copy:
                copy.execute(f"PRAGMA application_id={DRILL_ID}")
                copy.commit()
            with contextlib.closing(sqlite3.connect(path.as_uri()+"?mode=ro",uri=True)) as copy:
                require(copy.execute("PRAGMA application_id").fetchone()[0]==DRILL_ID and
                        copy.execute("PRAGMA quick_check").fetchall()==[("ok",)], "drill_marker")
        else:
            totals = reconcile_withdrawals(path, withdrawals_from)
        with path.open("r+b") as f:
            os.fsync(f.fileno())
        # Windows rename rejects an existing target. POSIX rename would replace it.
        if os.name == "nt":
            os.rename(path, target)
        else:
            os.link(path, target)
        sync_dir(target.parent)
        return totals


def health(path, vault, work, runtime=True):
    now = int(time.time())
    alerts = []
    m = {"checked_at": now}
    lineage=None
    shared=os.environ.get("APP_TELEMETRY_SHARED_DISK")=="1"
    backup_reserve=BACKUP_RESERVE
    try:
        private(path.parent)
        with database(path) as db:
            lineage=identity(db)
            day = now // 86400
            m["revisions_today"] = db.execute(
                "SELECT coalesce((SELECT accepted FROM received_global WHERE day=?),0)", (day,)).fetchone()[0]
            m["raids_today"] = db.execute(
                "SELECT coalesce(sum(raids),0) FROM global_daily WHERE day=?", (day,)).fetchone()[0]
            m["page_bytes"] = db.execute("PRAGMA page_size").fetchone()[0] * db.execute(
                "PRAGMA page_count").fetchone()[0]
        m["db_bytes"] = path.stat().st_size
        wal = Path(str(path)+"-wal")
        try:
            m["wal_bytes"] = wal.stat().st_size
        except FileNotFoundError:
            m["wal_bytes"] = 0
        m["free_bytes"] = shutil.disk_usage(path.parent).free
        reserve = max(RESERVE,int(os.environ.get("APP_TELEMETRY_RESERVE_BYTES", RESERVE)))
        if shared:
            backup_reserve=reserve
        m["ingest_headroom_bytes"] = m["free_bytes"]-reserve-32*MIB
        if m["ingest_headroom_bytes"] < 2*GIB:
            alerts.append("reserve_reached" if m["ingest_headroom_bytes"] < 0 else "low_space")
        if m["wal_bytes"] >= GIB:
            alerts.append("large_wal")
    except (OSError, sqlite3.Error, Invalid, ValueError):
        alerts.append("storage_failed")
    try:
        private(work)
        private(vault)
        m["work_free_bytes"] = shutil.disk_usage(work).free
        m["backup_free_bytes"] = shutil.disk_usage(vault).free
        if "page_bytes" in m:
            if m["work_free_bytes"] < 3*m["page_bytes"] + backup_reserve:
                alerts.append("scratch_full")
            if m["backup_free_bytes"] < m["page_bytes"]*1.02 + backup_reserve:
                alerts.append("backup_full")
        sets = sorted((p for p in vault.glob("app-*") if p.is_dir()), reverse=True)
        if shared:
            m["pending_uploads"] = len(sets)
            if sets:
                require(manifest(sets[0])["store_id"]==lineage,"store_lineage")
            m["db_limit_bytes"] = 512*MIB
            if m.get("page_bytes", 0) >= 400*MIB:
                alerts.append("expand_app_disk")
            if m.get("wal_bytes", 0) >= 64*MIB:
                alerts.append("pilot_wal")
            receipt = path.with_name("pc-verified")
            require(receipt.is_file() and not receipt.is_symlink() and 0<receipt.stat().st_size<=4096, "no_pc_backup")
            meta = valid_manifest(json.loads(receipt.read_bytes()))
            require(meta["store_id"]==lineage and meta["bytes"]<=512*MIB and meta["archive_bytes"]<=520*MIB,"bad_receipt")
        else:
            require(sets, "missing")
            meta = manifest(sets[0])
            require(meta["store_id"]==lineage,"store_lineage")
        m["backup_age_seconds"] = now - meta["started"]
        m["backup_bytes"] = meta["archive_bytes"]
        if m["backup_age_seconds"] > MAX_AGE:
            alerts.append("backup_stale")
    except (OSError, Invalid, ValueError, TypeError, KeyError):
        alerts.append("backup_unavailable")
    if runtime:
        try:
            data = json.loads(path.with_name("app-runtime.json").read_bytes())
            for key in ("at", "requests", "errors_4xx", "errors_5xx", "limited", "slow",
                        "peak_inflight", "total_ms"):
                require(type(data[key]) is int and data[key] >= 0, "counter")
                m["window_"+key] = data[key]
            if not 0 <= now-data["at"] <= 180:
                alerts.append("runtime_stale")
            if data["errors_5xx"]:
                alerts.append("http_5xx")
            if data["errors_4xx"] >= 20:
                alerts.append("http_4xx")
            if data["slow"] or data["peak_inflight"] >= 28:
                alerts.append("latency_or_queue")
        except (OSError, Invalid, ValueError, TypeError, KeyError):
            alerts.append("runtime_unavailable")
    m["ok"] = int(not alerts)
    return m, alerts


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["backup", "check", "verify", "restore"])
    parser.add_argument("--db", type=Path)
    parser.add_argument("--vault", type=Path)
    parser.add_argument("--work", type=Path)
    parser.add_argument("--set", dest="archive", type=Path)
    parser.add_argument("--target", type=Path)
    recovery = parser.add_mutually_exclusive_group()
    recovery.add_argument("--drill", action="store_true", help="verify the copy and write an intentionally non-serving database")
    recovery.add_argument("--withdrawals-from", type=Path,
                          help="authoritative quiescent APP database for recovery, not an ordinary backup drill")
    parser.add_argument("--metrics", type=Path)
    parser.add_argument("--offline", action="store_true", help="skip web heartbeat in staging")
    args = parser.parse_args()
    os.umask(0o077)
    if args.action == "restore":
        require(args.archive and args.target, "need_set_and_fresh_target")
        print(json.dumps(restore(args.archive, args.target, drill=args.drill, withdrawals_from=args.withdrawals_from)))
    elif args.action == "verify":
        require(args.db, "need_db")
        print(json.dumps(verify(args.db)))
    else:
        require(args.db and args.vault and args.work, "need_db_vault_work")
        if args.action == "backup":
            result = backup(args.db, args.work, args.vault)
            print(json.dumps({"set": result.name, "totals": manifest(result)["totals"]}))
        else:
            metrics, alerts = health(args.db, args.vault, args.work, not args.offline)
            if args.metrics:
                require(args.metrics.name == "app-storage.prom", "metrics_filename")
                private(args.metrics.parent)
                atomic(args.metrics, "".join(f"tarkov_app_{k} {v}\n" for k,v in sorted(metrics.items())))
            print(json.dumps({"metrics": metrics, "alerts": alerts}))
            return int(bool(alerts))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as error:
        # Never put file names, raw SQL, request data or credentials in the journal.
        print("APP_STORAGE_FAILED", str(error) if isinstance(error, Invalid) else type(error).__name__,
              file=sys.stderr)
        sys.exit(2)
