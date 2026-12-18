"""Synthetic owner boundary; reads only a dedicated disposable fixture directory."""
import json
import os
from pathlib import Path
import stat
import sys
import tempfile

READY = b"synthetic-grant-v1"
ROLE = "grant"
OWNER = "owner"
WEB = "ready"
class Hold(ValueError):
    pass

def need(ok):
    if not ok:
        raise Hold("synthetic authority mismatch")

def read_at(fd, key):
    try:
        f = os.open(key, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
    except FileNotFoundError:
        return None
    with os.fdopen(f, 'rb') as src:
        s = os.fstat(src.fileno())
        need(stat.S_ISREG(s.st_mode) and s.st_uid == os.geteuid() and s.st_nlink == 1)
        return src.read(8193)

def check_same(fd, key, expected):
    value = read_at(fd, key)
    need(value is None or value == expected)
    return value is not None

def put_once(fd, key, value):
    f = os.open(key, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=fd)
    with os.fdopen(f, "wb") as out:
        out.write(value)
        out.flush()
        os.fsync(out.fileno())
    os.fsync(fd)

def verify(view, p):
    view.probe_resources(p)
    rows = view.containers(*p["old_ids"].values(), *p["roles"].values(), p["edge_id"])
    view.old_and_units(p, rows)
    view.edge(rows[p["edge_id"]])
    for role, identity in p["roles"].items():
        view.role_shape(role, rows[identity])
    view.writer_inventory(p)
    return rows

def admit(view, fd, p):
    verify(view, p)
    need(read_at(fd, WEB) == b"")
    if not check_same(fd, ROLE, READY):
        put_once(fd, ROLE, READY)

def revoke(fd, owner):
    belongs = check_same(fd, OWNER, owner)
    if read_at(fd, WEB) is not None:
        need(belongs and check_same(fd, WEB, b""))
        os.unlink(WEB, dir_fd=fd)
        os.fsync(fd)
    if belongs:
        os.unlink(OWNER, dir_fd=fd)
        os.fsync(fd)
        # Shared authority is already closed; do not touch an unknown role grant.
        try:
            if check_same(fd, ROLE, READY):
                os.unlink(ROLE, dir_fd=fd)
                os.fsync(fd)
        except Hold:
            return

P = {"old_ids": {"old": "o"}, "roles": {"web": "w"}, "edge_id": "e"}
GOOD = {"o": "stopped", "w": "healthy", "e": "ready", "foreign_writers": 0}
class SyntheticView:
    def __init__(self, rows):
        self.rows = rows
    def probe_resources(self, p):
        need(p == P)
    def containers(self, *ids):
        return {k: self.rows[k] for k in ids}
    def old_and_units(self, p, rows):
        need(rows[p["old_ids"]["old"]] == "stopped")
    def edge(self, row):
        need(row == "ready")
    def role_shape(self, role, row):
        need(role == "web" and row == "healthy")
    def writer_inventory(self, p):
        need(self.rows["foreign_writers"] == 0)

def open_fixture(path):
    f = os.open(path, os.O_DIRECTORY | os.O_NOFOLLOW)
    s = os.fstat(f)
    if s.st_uid != os.geteuid() or stat.S_IMODE(s.st_mode) != 0o700:
        os.close(f)
        raise Hold("not a private synthetic fixture")
    return f

def test():
    with tempfile.TemporaryDirectory() as d:
        fd = open_fixture(d)
        try:
            put_once(fd, WEB, b"")
            put_once(fd, OWNER, b"own")
            for key, wrong in [('o', 'running'), ('w', 'down'), ('e', 'down'), ('foreign_writers', 1)]:
                try:
                    admit(SyntheticView({**GOOD, key: wrong}), fd, P)
                except Hold:
                    need(read_at(fd, ROLE) is None)
                else:
                    raise AssertionError(key)
            admit(SyntheticView(GOOD), fd, P)
            admit(SyntheticView(GOOD), fd, P)
            try:
                revoke(fd, b"foreign")
            except Hold:
                need(read_at(fd, WEB) == b"" and read_at(fd, ROLE) == READY)
            else:
                raise AssertionError("foreign owner accepted")
            revoke(fd, b"own")
            need(read_at(fd, ROLE) is None and read_at(fd, WEB) is None)
            put_once(fd, OWNER, b"own")
            put_once(fd, WEB, b"")
            put_once(fd, ROLE, b"unknown")
            revoke(fd, b"own")
            need(read_at(fd, WEB) is None and read_at(fd, ROLE) == b"unknown")
        finally:
            os.close(fd)
    print("PASS: verified role, four bad preimages, repeat, foreign owner, unknown grant preserved")

if __name__ == "__main__":
    if sys.argv[1:] == ["--test"]:
        test()
    else:
        _, path = sys.argv
        fd = open_fixture(path)
        try:
            admit(SyntheticView(json.loads(read_at(fd, "roles.json"))), fd, P)
        finally:
            os.close(fd)
