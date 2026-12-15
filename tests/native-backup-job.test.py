"""Private scratch: python3 tests/native-backup-job.test.py ABS_NATIVE_BINARY."""
import fcntl
import hashlib
import os
import pathlib
import shlex
import sqlite3
import subprocess
import sys
import tempfile
import time

backend = pathlib.Path(sys.argv[1]).resolve(strict=True)
wrapper = pathlib.Path(__file__).resolve().parent.parent / "ops/backup-db-native.sh"
with tempfile.TemporaryDirectory() as tmp:
    root = pathlib.Path(tmp)
    source, backup, fence, locks = (root / n for n in ("data", "backup", "fence", "locks"))
    for d in (source, backup, fence, locks):
        d.mkdir(mode=0o700)
    receipt = fence / "ready"
    files = ("players", "bans", "progression", "community-reports", "admin-analytics",
             "leaderboards", "average-publications", "system-metrics")
    for n in files:
        with sqlite3.connect(source / (n + ".db")) as db:
            db.execute("CREATE TABLE witness (epoch INTEGER)")
            db.execute("INSERT INTO witness VALUES (42)")
    legacy = backup / "backup-legacy"
    legacy.mkdir()
    (legacy / ".complete").touch()
    st = source.stat()
    digest = hashlib.file_digest(backend.open("rb"), "sha256").hexdigest()
    def write_fence(deadline=None, *, identity=f"{st.st_dev}:{st.st_ino}", hash=digest):
        expiration = deadline if deadline is not None else int(time.time()) + 300
        receipt.write_text(f"{expiration}\ntarkovstats-writers-fenced-v1\n{source}\n{identity}\n{hash}\n")
        receipt.chmod(0o600)
    def run(*args, expected=0, wrapper_path=wrapper):
        p = subprocess.run(["sh", wrapper_path, *args], capture_output=True, text=True, timeout=30)
        assert p.returncode == expected, (p.returncode, p.stdout, p.stderr)
        return p.stdout
    args = ("--archive", backend, source, backup, receipt, locks)
    visible = lambda: sorted(backup.glob("backup-native-*"))
    assert not visible()
    run("--check-age", backup, expected=1)
    run(*args, expected=1)
    write_fence(deadline=int(time.time()) - 1)
    run(*args, expected=1)
    write_fence(identity="0:1")
    run(*args, expected=1)
    write_fence(hash="0" * 64)
    run(*args, expected=1)
    write_fence()
    receipt.chmod(0o644)
    run(*args, expected=1)
    write_fence()
    with (locks / "tarkovstats-data-sync.lock").open("w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        run(*args, expected=75)
    run(*args)
    assert len(visible()) == 1
    old = visible()[0]
    run("--check-age", backup)
    p = subprocess.run([backend, "restore-sqlite-backup-set", old, root / "restored"],
                       text=True, capture_output=True, check=True)
    assert "verified" in p.stdout
    with sqlite3.connect(root / "restored" / "system-metrics.db") as db:
        assert db.execute("SELECT epoch FROM witness").fetchone() == (42,)
    # Archive failure cannot prune the previous backup or advertise an incomplete one.
    (source / "bans.db").rename(source / "removed")
    run(*args, expected=1)
    (source / "removed").rename(source / "bans.db")
    assert visible() == [old] and not list(backup.glob(".native-backup-stage.*"))
    # Revoke the fence after native archive output, before the wrapper's publish.
    revoker = root / "change-after-real-archive"
    for action in ("rm -- ", "sed -i '1s/.*/1/' "):
        revoker.write_text("#!/bin/sh\nset -eu\n" + shlex.quote(str(backend)) +
                           ' "$@"\n' + action + shlex.quote(str(receipt)) + "\n")
        revoker.chmod(0o700)
        with revoker.open("rb") as f:
            write_fence(hash=hashlib.file_digest(f, "sha256").hexdigest())
        run("--archive", revoker, source, backup, receipt, locks, expected=1)
        assert visible() == [old] and not list(backup.glob(".native-backup-stage.*"))
    write_fence()
    unrelated = backup / "backup-native-20000101T090102Z-unknownx"
    unrelated.mkdir()
    (unrelated / "stuff").write_text("do not remove")
    run(*args)
    new = [x for x in visible() if x not in (unrelated, old)]
    assert len(new) == 1 and old.exists()
    assert unrelated.is_dir() and legacy.is_dir()
    assert "age_seconds=" in run("--check-age", backup)
    # Old known-good counts; a newer incomplete one must not.
    (new[0] / "bans.db.gz").unlink()
    run("--check-age", backup)
    age_time = int(time.time()) - 259200
    os.utime(old / ".complete-v3", (age_time, age_time))
    run("--check-age", backup, expected=1)
    print("native v3 backup wrapper smoke passed (fence, lock, restore, failure, preservation, age)")
