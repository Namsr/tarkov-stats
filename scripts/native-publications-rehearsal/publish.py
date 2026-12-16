"""One-shot Rust publisher for a separately restored rehearsal copy only."""
import fcntl
import os
from pathlib import Path
import runpy
import stat
import sys
import time

RELEASE_BASE = Path("/opt/tarkovstats-native-daemons")
REHEARSAL = Path("/var/lib/tarkovstats-native-publications-rehearsal")
DATABASES = ("players.db", "progression.db", "average-publications.db")
REHEARSAL_BUDGET_MS = 14 * 60_000


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def protect_dir(path):
    info = path.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == 0 and not info.st_mode & 0o7022,
            "rehearsal control directory must be root-owned")


def fixed_file(info, owner):
    return (stat.S_ISREG(info.st_mode) and info.st_uid == owner
            and info.st_nlink == 1 and not info.st_mode & 0o7022)


def control_file(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        require(fixed_file(os.fstat(fd), 0), "unsafe rehearsal control file")
    except ValueError:
        os.close(fd)
        raise
    return fd


def verify_copy_mounts():
    # The unit itself makes one read/write exception at the exact copy path.
    # Refuse renamed/bind-mounted inputs or nested file mounts, including
    # ones on the same device that would pass a stat() device-number check.
    data = str(REHEARSAL / "copy")
    ancestors = {str(p) for p in REHEARSAL.parents if p != Path("/")}
    for line in Path("/proc/self/mountinfo").read_text().splitlines():
        fields = line.split()
        source, target = fields[3:5]
        if target == data:
            require(source == data, "aliased rehearsal copy mount")
        else:
            require(target not in ancestors and target != str(REHEARSAL)
                    and not target.startswith(str(REHEARSAL) + "/"),
                    "unexpected rehearsal control or copy mount")


def data_paths():
    data = REHEARSAL / "copy"
    uid = os.getuid()
    info = data.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == uid
            and stat.S_IMODE(info.st_mode) == 0o700
            and info.st_dev == REHEARSAL.stat().st_dev, "unsafe rehearsal copy directory")
    names = set(DATABASES)
    allowed = names | {f"{db}{suffix}" for db in names for suffix in ("-wal", "-shm", "-journal")}
    available = set()
    for item in data.iterdir():
        entry = item.lstat()
        require(item.name in allowed and fixed_file(entry, uid)
                and entry.st_dev == info.st_dev, "unexpected file in rehearsal copy")
        available.add(item.name)
    require(names <= available, "missing restored publication database")
    return [str(data / db) for db in DATABASES]


def run(args):
    require(len(args) == 1 and os.getuid() == os.geteuid() != 0,
            "expected one pinned release and a non-root execution identity")
    for directory in (RELEASE_BASE, *RELEASE_BASE.parents, REHEARSAL, *REHEARSAL.parents):
        protect_dir(directory)
    verify_copy_mounts()
    helper = RELEASE_BASE / "launch.py"
    require(fixed_file(helper.lstat(), 0), "unsafe staging release verifier")
    verifier = runpy.run_path(str(helper))
    instance = args[0]
    identity = verifier["IDENTITY"].fullmatch(instance)
    require(identity is not None, "expected REVISION.SHA256")

    # One stable root-created inode, shared by all staging release instances.
    # Keep the descriptor in the Rust process, not a supervising Python shell.
    lock = control_file(REHEARSAL / "writer.lock")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        os.close(lock)
        sys.exit(75)
    with os.fdopen(control_file(REHEARSAL / "COPY.RECEIPT"), "rb") as receipt:
        require(receipt.read(256) == f"REHEARSAL-ONLY\n{instance}\n".encode("ascii"),
                "copy is not attested for this staging release")
    root = verifier["staged_release"](instance, identity.group(1))
    paths = data_paths()
    binary = str(root / verifier["BIN"])
    worker = str(root / verifier["WORKER"])
    deadline = time.time_ns() // 1_000_000 + REHEARSAL_BUDGET_MS
    env = {"PATH": "/usr/bin", "HOME": "/nonexistent", "TMPDIR": "/tmp", "LANG": "C.UTF-8",
           "PUBLICATION_DEADLINE_MS": str(deadline)}
    os.chdir(root)
    os.set_inheritable(lock, True)
    os.execve(binary, [binary, "run-native-publications", "--without-tempo", *paths, worker], env)


if __name__ == "__main__":
    try:
        run(sys.argv[1:])
    except (UnicodeError, ValueError) as error:
        # Aligned with the staging verifier: no paths or arbitrary data in logs.
        if isinstance(error, UnicodeError):
            sys.exit("native publications rehearsal: invalid receipt encoding")
        sys.exit(f"native publications rehearsal: {error}")
    except (OSError, KeyError):
        sys.exit("native publications rehearsal: required control input unavailable")
